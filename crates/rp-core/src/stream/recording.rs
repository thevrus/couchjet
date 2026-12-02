//! A Recording: what a stream's media half consumed and decided, for `rp-bench` to replay.
//!
//! Taken where Link hands a message to [`MediaRx`]: after the MAC check, the decrypt and the AV
//! header parse. It holds the media settings, STREAMINFO, the connect time, each decrypted AV
//! packet, the `needs_idr` edges, the Ticks whose poll did something, the asks MediaRx raised
//! and the live run's totals. Never raw
//! datagrams, MACs, keys, the handshake, heartbeats, DATA messages, mic or controller input. It
//! does hold decrypted game video and audio, so it is the user's content: made only when asked
//! for (`Tuning::record`), only to a `.rprec` path, never committed.
//!
//! Layout, little-endian. File header: magic `RPREC\0`, `version: u16`, `flags: u32`,
//! `start_unix_ms: u64`. Then records: `len: u32, kind: u8, dir: u8, reserved: u16, t_us: u64,
//! body[len]`, `t_us` from the stream's start. A reader skips a kind it does not know, so new
//! kinds keep the version; a changed body or replay rule bumps it. Version 2: `Poll` records
//! (the replay polls only at those) and a `u16` profile count in `Info`.

use super::io::{LinkFacts, NetSample, StreamIo};
use super::media_rx::{Ask, MediaConfig, MediaRx};
use crate::Counters;
use rp_proto::av::AvHeader;
use rp_proto::stream::{AUDIO_HEADER_SIZE, Codec, StreamInfo, VideoProfile};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};

pub const VERSION: u16 = 2;
const MAGIC: &[u8; 6] = b"RPREC\0";
const FILE_HEADER: usize = 6 + 2 + 4 + 8;
const RECORD_HEADER: usize = 4 + 1 + 1 + 2 + 8;
/// The writer's ring when nothing else is asked for.
pub const RING_BYTES: usize = 8 << 20;
/// The ring is this many bytes per chunk; a record larger than one is dropped.
const CHUNK: usize = 64 << 10;
/// A reader refuses a record longer than this: the file is damaged.
const MAX_RECORD: usize = 16 << 20;
/// Av header fields in the file: flags, packet, frame, unit, total, fec, codec, word, stream, byte.
const AV_HEADER: usize = 1 + 2 + 2 + 2 + 2 + 2 + 1 + 2 + 1 + 1;
/// Bytes per video profile in `Info` before its header: width, height, header length.
const PROFILE: usize = 4 + 4 + 4;
// `Info` writes its profile count as a u16. A record that fits a chunk (the writer drops any
// other) holds fewer profiles than that, so the count can never be cut short.
const _: () = assert!(CHUNK / PROFILE <= u16::MAX as usize);
/// The file extension a recording must have: a mistyped path can never name a pairing file.
pub const EXTENSION: &str = "rprec";

const KIND_START: u8 = 1;
const KIND_INFO: u8 = 2;
const KIND_CONNECTED: u8 = 3;
const KIND_AV: u8 = 4;
const KIND_NEEDS_IDR: u8 = 5;
const KIND_ASK: u8 = 6;
const KIND_END: u8 = 7;
const KIND_POLL: u8 = 8;

const DIR_IN: u8 = 0;
const DIR_OUT: u8 = 1;
const DIR_NONE: u8 = 2;

/// The media settings a replay builds its [`MediaRx`] from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Media {
    pub codec: Codec,
    pub fps: u32,
    pub deadline_us: u64,
    /// The live run's test knob ([`crate::Tuning::drop_frame_every`]); a replay drops the same.
    pub drop_frame_every: Option<u32>,
    /// The live run waited for an IDR after a loss instead of concealing it.
    pub idr_wait_on_loss: bool,
}

impl Media {
    /// The settings a stream's MediaRx was built with.
    pub fn of(cfg: &MediaConfig) -> Self {
        Self {
            codec: cfg.codec,
            fps: cfg.fps,
            deadline_us: cfg.deadline_us,
            drop_frame_every: cfg.drop_frame_every,
            idr_wait_on_loss: cfg.idr_wait_on_loss,
        }
    }

    /// A MediaRx config that behaves as the recorded one did (quiet, times from 0).
    pub fn config(&self) -> MediaConfig {
        MediaConfig {
            codec: self.codec,
            fps: self.fps,
            deadline_us: self.deadline_us,
            start_us: 0,
            verbose: false,
            drop_frame_every: self.drop_frame_every,
            idr_wait_on_loss: self.idr_wait_on_loss,
        }
    }
}

/// The live run's counts, in the last record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub frames: u64,
    pub corrupt: u64,
    /// Records the writer could not keep (ring full, or the file failed). A replay of a
    /// recording with drops is not compared.
    pub recorder_dropped: u64,
}

/// One record. `In` kinds drive a replay; `Ask` and `End` are what it is compared with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Record<'a> {
    /// First: the stream started with these media settings.
    Start(Media),
    /// STREAMINFO: the video profiles and the audio header.
    Info(&'a StreamInfo),
    /// The stream handshake finished.
    Connected,
    /// One decrypted AV packet. `header.key_pos`, `data_offset` and `data_len` are not kept.
    Av { header: AvHeader, data: &'a [u8] },
    /// What the decoder side said, when it changed (false at the start).
    NeedsIdr(bool),
    /// A Tick's `MediaRx::poll` fired the assembly deadline or the IDR pacer. Ticks whose poll
    /// did nothing are not written: such a poll changes nothing.
    Poll,
    /// What MediaRx asked the console for (out).
    Ask(Ask),
    /// Last.
    End(Totals),
}

impl Record<'_> {
    fn kind(&self) -> (u8, u8) {
        match self {
            Record::Start(_) => (KIND_START, DIR_IN),
            Record::Info(_) => (KIND_INFO, DIR_IN),
            Record::Connected => (KIND_CONNECTED, DIR_IN),
            Record::Av { .. } => (KIND_AV, DIR_IN),
            Record::NeedsIdr(_) => (KIND_NEEDS_IDR, DIR_IN),
            Record::Poll => (KIND_POLL, DIR_IN),
            Record::Ask(_) => (KIND_ASK, DIR_OUT),
            Record::End(_) => (KIND_END, DIR_NONE),
        }
    }

    fn body_len(&self) -> usize {
        match self {
            Record::Start(_) => 1 + 4 + 8 + 4 + 1,
            Record::Info(i) => AUDIO_HEADER_SIZE + 2 + i.video_profiles.iter().map(|p| PROFILE + p.header.len()).sum::<usize>(),
            Record::Connected => 0,
            Record::Av { data, .. } => AV_HEADER + data.len(),
            Record::NeedsIdr(_) => 1,
            Record::Poll => 0,
            Record::Ask(_) => 5,
            Record::End(_) => 24,
        }
    }

    /// Appends the record to `out`, which must have room: nothing here allocates. Only for a
    /// record of at most [`CHUNK`] bytes (see the profile count).
    fn encode(&self, t_us: u64, out: &mut Vec<u8>) {
        let (kind, dir) = self.kind();
        out.extend_from_slice(&(self.body_len() as u32).to_le_bytes());
        out.extend_from_slice(&[kind, dir, 0, 0]);
        out.extend_from_slice(&t_us.to_le_bytes());
        match self {
            Record::Start(m) => {
                out.push(codec_byte(m.codec));
                out.extend_from_slice(&m.fps.to_le_bytes());
                out.extend_from_slice(&m.deadline_us.to_le_bytes());
                out.extend_from_slice(&m.drop_frame_every.unwrap_or(0).to_le_bytes());
                out.push(m.idr_wait_on_loss as u8);
            }
            Record::Info(i) => {
                out.extend_from_slice(&i.audio_header);
                // At most CHUNK / PROFILE profiles fit, which the assert above keeps under u16::MAX.
                out.extend_from_slice(&(i.video_profiles.len() as u16).to_le_bytes());
                for p in &i.video_profiles {
                    out.extend_from_slice(&p.width.to_le_bytes());
                    out.extend_from_slice(&p.height.to_le_bytes());
                    out.extend_from_slice(&(p.header.len() as u32).to_le_bytes());
                    out.extend_from_slice(&p.header);
                }
            }
            Record::Connected | Record::Poll => {}
            Record::Av { header: h, data } => {
                out.push(h.is_video as u8 | (h.uses_nalu_info_structs as u8) << 1 | (h.is_haptics as u8) << 2);
                for w in [h.packet_index, h.frame_index, h.unit_index, h.units_in_frame_total, h.units_in_frame_fec] {
                    out.extend_from_slice(&w.to_le_bytes());
                }
                out.push(h.codec);
                out.extend_from_slice(&h.word_at_0x18.to_le_bytes());
                out.extend_from_slice(&[h.adaptive_stream_index, h.byte_at_0x2c]);
                out.extend_from_slice(data);
            }
            Record::NeedsIdr(v) => out.push(*v as u8),
            Record::Ask(Ask::Corrupt { from, to }) => {
                out.push(0);
                out.extend_from_slice(&from.to_le_bytes());
                out.extend_from_slice(&to.to_le_bytes());
            }
            Record::Ask(Ask::Idr) => out.extend_from_slice(&[1, 0, 0, 0, 0]),
            Record::End(t) => {
                for n in [t.frames, t.corrupt, t.recorder_dropped] {
                    out.extend_from_slice(&n.to_le_bytes());
                }
            }
        }
    }
}

fn codec_byte(c: Codec) -> u8 {
    match c {
        Codec::H264 => 0,
        Codec::H265 => 1,
        Codec::H265Hdr => 2,
    }
}

/// Writes a recording without holding up the thread that records: [`Writer::push`] copies the
/// record into a preallocated chunk and returns; full chunks go to the `rp-record` thread,
/// which writes them to the file and hands them back. When no empty chunk is left the record
/// is dropped and counted. Nothing in `push` allocates, blocks or logs.
pub struct Writer {
    full: SyncSender<Vec<u8>>,
    empty: Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    /// Records in `chunk`, lost with it if the file thread is gone.
    in_chunk: u64,
    dropped: u64,
    thread: JoinHandle<io::Result<()>>,
}

impl Writer {
    /// Creates `path`, writes the file header and starts `rp-record` with `ring_bytes` of
    /// chunks. An existing file is never overwritten (`AlreadyExists`), so a mistyped path
    /// cannot truncate a pairing or any other file; on Unix the file is the owner's only
    /// (0600), as it holds the user's game video and audio. `start_unix_ms` is informational
    /// (the caller's wall clock: no clock is read under `stream/`). Only a `.rprec` path is
    /// taken ([`check_path`]).
    pub fn create(path: &Path, ring_bytes: usize, start_unix_ms: u64) -> io::Result<Writer> {
        check_path(path)?;
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut file = open.open(path)?;
        let mut head = Vec::with_capacity(FILE_HEADER);
        head.extend_from_slice(MAGIC);
        head.extend_from_slice(&VERSION.to_le_bytes());
        head.extend_from_slice(&0u32.to_le_bytes());
        head.extend_from_slice(&start_unix_ms.to_le_bytes());
        file.write_all(&head)?;
        let n = (ring_bytes / CHUNK).max(2);
        let (full, to_disk) = sync_channel::<Vec<u8>>(n);
        let (back, empty) = sync_channel::<Vec<u8>>(n);
        for _ in 1..n {
            let _ = back.try_send(Vec::with_capacity(CHUNK));
        }
        let thread = thread::Builder::new().name("rp-record".into()).spawn(move || {
            for mut chunk in to_disk {
                file.write_all(&chunk)?;
                chunk.clear();
                let _ = back.try_send(chunk);
            }
            file.flush()
        })?;
        Ok(Writer { full, empty, chunk: Vec::with_capacity(CHUNK), in_chunk: 0, dropped: 0, thread })
    }

    /// Appends one record at `t_us`. Never allocates, blocks or logs. A record larger than a
    /// chunk is dropped and counted, which also bounds `Info`'s profile count.
    pub fn push(&mut self, t_us: u64, r: &Record<'_>) {
        let need = RECORD_HEADER + r.body_len();
        if need > CHUNK {
            self.dropped += 1;
            return;
        }
        if self.chunk.capacity() - self.chunk.len() < need {
            let Ok(next) = self.empty.try_recv() else {
                self.dropped += 1;
                return;
            };
            let full = std::mem::replace(&mut self.chunk, next);
            self.send(full);
        }
        r.encode(t_us, &mut self.chunk);
        self.in_chunk += 1;
    }

    fn send(&mut self, chunk: Vec<u8>) {
        let n = std::mem::take(&mut self.in_chunk);
        // There are never more chunks than the channel holds, so it cannot be full; it is
        // disconnected when the file thread stopped on an error.
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = self.full.try_send(chunk) {
            self.dropped += n;
        }
    }

    /// Ends the recording with its [`Totals`] (`frames` and `corrupt` from the caller, the drop
    /// count from the writer) and waits for the file. Blocks: call it at the teardown.
    pub fn finish(mut self, t_us: u64, frames: u64, corrupt: u64) -> io::Result<Totals> {
        let chunk = std::mem::take(&mut self.chunk);
        if !chunk.is_empty() {
            self.send(chunk);
        }
        let totals = Totals { frames, corrupt, recorder_dropped: self.dropped };
        let end = Record::End(totals);
        let mut last = Vec::with_capacity(RECORD_HEADER + end.body_len());
        end.encode(t_us, &mut last);
        let sent = self.full.send(last);
        drop(self.full);
        let written = self.thread.join().map_err(|_| io::Error::other("rp-record panicked"))?;
        written?;
        sent.map_err(|_| io::Error::other("rp-record stopped"))?;
        Ok(totals)
    }
}

/// Refuses (`InvalidInput`) a recording path that does not end in `.rprec`, so neither
/// `--record` nor [`crate::Tuning::record`] can ever name a pairing file or any other file.
pub fn check_path(path: &Path) -> io::Result<()> {
    if path.extension().is_some_and(|e| e == EXTENSION) {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: a recording must end in .{EXTENSION}", path.display())))
}

/// The recorder as a stream holds it: the writer, the stream's start, the last `needs_idr`
/// it saw, and the frame and corrupt counts for the `End` record.
pub(crate) struct Tap {
    w: Writer,
    media: Media,
    origin_us: u64,
    needs_idr: bool,
    frames: u64,
    corrupt: u64,
}

impl Tap {
    pub(crate) fn new(w: Writer, media: Media) -> Self {
        Self { w, media, origin_us: 0, needs_idr: false, frames: 0, corrupt: 0 }
    }

    fn t(&self, now_us: u64) -> u64 {
        now_us.saturating_sub(self.origin_us)
    }

    /// The stream starts: times count from here.
    pub(crate) fn start(&mut self, now_us: u64) {
        self.origin_us = now_us;
        self.w.push(0, &Record::Start(self.media));
    }

    pub(crate) fn info(&mut self, now_us: u64, info: &StreamInfo) {
        self.w.push(self.t(now_us), &Record::Info(info));
    }

    pub(crate) fn connected(&mut self, now_us: u64) {
        self.w.push(self.t(now_us), &Record::Connected);
    }

    pub(crate) fn av(&mut self, now_us: u64, header: &AvHeader, data: &[u8]) {
        let header = AvHeader { key_pos: 0, data_offset: 0, data_len: 0, ..*header };
        self.w.push(self.t(now_us), &Record::Av { header, data });
    }

    /// Written only when it changed.
    pub(crate) fn needs_idr(&mut self, now_us: u64, v: bool) {
        if v != self.needs_idr {
            self.needs_idr = v;
            self.w.push(self.t(now_us), &Record::NeedsIdr(v));
        }
    }

    /// The Tick's poll fired something: the replay polls here too.
    pub(crate) fn poll(&mut self, now_us: u64) {
        self.w.push(self.t(now_us), &Record::Poll);
    }

    pub(crate) fn ask(&mut self, now_us: u64, a: Ask) {
        self.w.push(self.t(now_us), &Record::Ask(a));
    }

    /// A sample went out: its frames and corrupt frames count toward `End`.
    pub(crate) fn sampled(&mut self, s: &NetSample) {
        self.frames += s.net.frames;
        self.corrupt += s.net.corrupt;
    }

    pub(crate) fn finish(self, now_us: u64) -> io::Result<Totals> {
        let t = self.t(now_us);
        self.w.finish(t, self.frames, self.corrupt)
    }
}

/// Reads a recording record by record into one reused buffer.
pub struct Reader<R = BufReader<File>> {
    r: R,
    buf: Vec<u8>,
    info: StreamInfo,
}

impl Reader {
    /// Rejects a file that is not a recording, or one of another version.
    pub fn open(path: &Path) -> io::Result<Reader> {
        Reader::new(BufReader::new(File::open(path)?))
    }
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Little-endian fields from the front of a body.
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(bad("recording: a record is shorter than its kind"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap_or_default()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap_or_default()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap_or_default()))
    }
}

impl<R: Read> Reader<R> {
    pub fn new(mut r: R) -> io::Result<Self> {
        let mut head = [0u8; FILE_HEADER];
        r.read_exact(&mut head).map_err(|_| bad("not a recording: too short"))?;
        if &head[..6] != MAGIC {
            return Err(bad("not a recording"));
        }
        let version = u16::from_le_bytes([head[6], head[7]]);
        if version == 1 {
            return Err(bad(format!(
                "recording version 1 has no Poll records, so it cannot replay as it ran live; record it again (this build reads version {VERSION})"
            )));
        }
        if version != VERSION {
            return Err(bad(format!("recording version {version}; this build reads version {VERSION}")));
        }
        Ok(Self { r, buf: Vec::new(), info: StreamInfo { video_profiles: vec![], audio_header: [0; AUDIO_HEADER_SIZE] } })
    }

    /// The next record and its time, or None at the end of the file.
    pub fn next_record(&mut self) -> io::Result<Option<(u64, Record<'_>)>> {
        let (kind, t_us) = loop {
            let mut head = [0u8; RECORD_HEADER];
            let n = read_full(&mut self.r, &mut head)?;
            if n == 0 {
                return Ok(None);
            }
            if n < RECORD_HEADER {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "recording: cut off in a record header"));
            }
            let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
            if len > MAX_RECORD {
                return Err(bad(format!("recording: a record of {len} bytes")));
            }
            self.buf.resize(len, 0);
            self.r.read_exact(&mut self.buf)?;
            let kind = head[4];
            if (KIND_START..=KIND_POLL).contains(&kind) {
                break (kind, u64::from_le_bytes(head[8..16].try_into().unwrap_or_default()));
            }
        };
        let mut b = Body(&self.buf);
        let r = match kind {
            KIND_START => {
                let codec = match b.u8()? {
                    0 => Codec::H264,
                    1 => Codec::H265,
                    2 => Codec::H265Hdr,
                    c => return Err(bad(format!("recording: codec {c}"))),
                };
                let (fps, deadline_us) = (b.u32()?, b.u64()?);
                let drop_frame_every = Some(b.u32()?).filter(|&n| n != 0);
                Record::Start(Media { codec, fps, deadline_us, drop_frame_every, idr_wait_on_loss: b.u8()? != 0 })
            }
            KIND_INFO => {
                self.info.audio_header.copy_from_slice(b.take(AUDIO_HEADER_SIZE)?);
                let n = b.u16()?;
                self.info.video_profiles.clear();
                for _ in 0..n {
                    let (width, height, len) = (b.u32()?, b.u32()?, b.u32()?);
                    self.info.video_profiles.push(VideoProfile { width, height, header: b.take(len as usize)?.to_vec() });
                }
                Record::Info(&self.info)
            }
            KIND_CONNECTED => Record::Connected,
            KIND_AV => {
                let flags = b.u8()?;
                let header = AvHeader {
                    is_video: flags & 1 != 0,
                    uses_nalu_info_structs: flags & 2 != 0,
                    is_haptics: flags & 4 != 0,
                    packet_index: b.u16()?,
                    frame_index: b.u16()?,
                    unit_index: b.u16()?,
                    units_in_frame_total: b.u16()?,
                    units_in_frame_fec: b.u16()?,
                    codec: b.u8()?,
                    word_at_0x18: b.u16()?,
                    adaptive_stream_index: b.u8()?,
                    byte_at_0x2c: b.u8()?,
                    ..Default::default()
                };
                let data = b.0;
                Record::Av { header: AvHeader { data_len: data.len(), ..header }, data }
            }
            KIND_NEEDS_IDR => Record::NeedsIdr(b.u8()? != 0),
            KIND_POLL => Record::Poll,
            KIND_ASK => match (b.u8()?, b.u16()?, b.u16()?) {
                (0, from, to) => Record::Ask(Ask::Corrupt { from, to }),
                _ => Record::Ask(Ask::Idr),
            },
            // KIND_END: the loop above skipped every other kind.
            _ => Record::End(Totals { frames: b.u64()?, corrupt: b.u64()?, recorder_dropped: b.u64()? }),
        };
        Ok(Some((t_us, r)))
    }
}

/// Reads until `buf` is full or the input ends; the count read.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// What a replay did, and what the recording says the live run did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Replay {
    pub records: u64,
    pub av: u64,
    /// MediaRx's counters over the whole replay (`lost` and `received` stay 0: congestion
    /// control is the link's).
    pub net: Counters,
    pub asm_skipped: u64,
    pub corrupt_asks: u64,
    pub idr_asks: u64,
    pub recorded_corrupt_asks: u64,
    pub recorded_idr_asks: u64,
    /// The first corrupt ask that differs, in order: (live, replay); `None` on either side when
    /// one ran out.
    pub first_corrupt_mismatch: Option<(Option<Ask>, Option<Ask>)>,
    pub end: Option<Totals>,
}

impl Replay {
    /// Whether the replay matches its recording: corrupt asks one for one, IDR asks by count,
    /// and the live frame and corrupt totals. A recording with drops is not compared.
    pub fn check(&self) -> Result<(), String> {
        let Some(end) = self.end else {
            return Err("the recording has no End record (cut short?)".into());
        };
        if end.recorder_dropped > 0 {
            return Err(format!("the recorder dropped {} records: not comparable", end.recorder_dropped));
        }
        if let Some((live, replay)) = self.first_corrupt_mismatch {
            return Err(format!("corrupt asks differ: live {live:?}, replay {replay:?}"));
        }
        if self.idr_asks != self.recorded_idr_asks {
            return Err(format!("IDR asks: live {}, replay {}", self.recorded_idr_asks, self.idr_asks));
        }
        if (self.net.frames, self.net.corrupt) != (end.frames, end.corrupt) {
            return Err(format!("frames, corrupt: live {} {}, replay {} {}", end.frames, end.corrupt, self.net.frames, self.net.corrupt));
        }
        Ok(())
    }
}

/// Room for corrupt asks one side is ahead by. A live ask is recorded after the call that
/// raised it, so the replay is ahead by at most one call's asks.
const AHEAD: usize = 64;

/// Pairs the live corrupt asks with the replayed ones, in order, as they come.
struct Asks {
    live: VecDeque<Ask>,
    replay: VecDeque<Ask>,
}

impl Asks {
    fn pair(&mut self, out: &mut Replay) {
        while !self.live.is_empty() && !self.replay.is_empty() {
            let (l, r) = (self.live.pop_front(), self.replay.pop_front());
            if l != r && out.first_corrupt_mismatch.is_none() {
                out.first_corrupt_mismatch = Some((l, r));
            }
        }
    }
}

/// Drives a [`MediaRx`] from `rec` on the recording's own time, calling `io` as a live stream
/// did. It polls only at `Poll` records, with the last `needs_idr` edge, because live the
/// assembly deadline and the IDR pacer fire at the next Tick, not at the deadline itself: a
/// unit that arrives between the two still completes its frame. A poll the live run did not
/// record did nothing, so leaving it out changes nothing. No clock is read and `needs_idr`
/// comes from the file, so a recording replays the same on any machine.
pub fn replay<R: Read>(rec: &mut Reader<R>, io: &mut impl StreamIo) -> io::Result<Replay> {
    let mut out = Replay::default();
    let mut asks = Asks { live: VecDeque::with_capacity(AHEAD), replay: VecDeque::with_capacity(AHEAD) };
    let mut media: Option<MediaRx> = None;
    let mut needs_idr = false;
    let mut last_t = 0;
    while let Some((t, r)) = rec.next_record()? {
        out.records += 1;
        last_t = t;
        if let Record::Start(m) = r {
            if media.is_some() {
                return Err(bad("recording: a second Start"));
            }
            media = Some(MediaRx::new(m.config()));
            continue;
        }
        let m = media.as_mut().ok_or_else(|| bad("recording: no Start record first"))?;
        match r {
            Record::Start(_) => {}
            Record::Info(info) => m.configure(info, io),
            Record::Connected => m.connected(t),
            Record::Av { header, data } => {
                out.av += 1;
                m.av(t, &header, data, io);
            }
            // Live, the edge is written in the Tick that read it, before that Tick's `Poll`.
            Record::NeedsIdr(v) => needs_idr = v,
            Record::Poll => {
                m.poll(t, needs_idr, io);
            }
            Record::Ask(a) => match a {
                Ask::Corrupt { .. } => {
                    out.recorded_corrupt_asks += 1;
                    asks.live.push_back(a);
                }
                Ask::Idr => out.recorded_idr_asks += 1,
            },
            Record::End(totals) => out.end = Some(totals),
        }
        drain(m, &mut asks, &mut out);
        asks.pair(&mut out);
    }
    if let Some(m) = media.as_mut() {
        let s = m.sample(last_t, true, LinkFacts::default());
        out.net = s.net;
        out.asm_skipped = s.asm_skipped;
    }
    // Whatever is left on one side has no partner.
    if out.first_corrupt_mismatch.is_none() && (!asks.live.is_empty() || !asks.replay.is_empty()) {
        out.first_corrupt_mismatch = Some((asks.live.pop_front(), asks.replay.pop_front()));
    }
    Ok(out)
}

fn drain(m: &mut MediaRx, asks: &mut Asks, out: &mut Replay) {
    for a in m.asks() {
        match a {
            Ask::Corrupt { .. } => {
                out.corrupt_asks += 1;
                asks.replay.push_back(a);
            }
            Ask::Idr => out.idr_asks += 1,
        }
    }
}

#[cfg(test)]
mod tests;
