//! The file format through `Writer` and `Reader`, and the writer's hot path.

use super::*;
use std::path::PathBuf;

/// A fresh path under the system temp dir, removed when dropped.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("rp-core-{}-{name}.rprec", std::process::id())))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn info() -> StreamInfo {
    StreamInfo {
        video_profiles: vec![
            VideoProfile { width: 1280, height: 720, header: vec![0, 0, 0, 1, 0x67, 1] },
            VideoProfile { width: 1920, height: 1080, header: vec![0, 0, 0, 1, 0x67, 2, 3] },
        ],
        audio_header: [5; AUDIO_HEADER_SIZE],
    }
}

fn header() -> AvHeader {
    AvHeader {
        is_video: true,
        uses_nalu_info_structs: true,
        is_haptics: false,
        packet_index: 0x1234,
        frame_index: 0xfffe,
        unit_index: 3,
        units_in_frame_total: 9,
        units_in_frame_fec: 2,
        codec: 6,
        word_at_0x18: 0xbeef,
        adaptive_stream_index: 1,
        byte_at_0x2c: 0x7f,
        key_pos: 0x0102_0304_0506_0708,
        data_offset: 21,
        data_len: 4,
    }
}

#[test]
fn every_record_kind_round_trips_and_the_key_position_is_not_kept() {
    let f = TempFile::new("round-trip");
    let info = info();
    let media = Media { codec: Codec::H265Hdr, fps: 60, knobs: MediaKnobs { deadline_us: Some(33_333), drop_frame_every: Some(7), idr_wait_on_loss: true } };
    let totals = Totals { frames: 7, corrupt: 1, recorder_dropped: 0 };
    let mut w = Writer::create(&f.0, RING_BYTES, 0).unwrap();
    w.push(0, &Record::Start(media));
    w.push(10, &Record::Info(&info));
    w.push(20, &Record::Connected);
    w.push(30, &Record::Av { header: header(), data: &[9, 8, 7, 6] });
    w.push(40, &Record::NeedsIdr(true));
    w.push(45, &Record::Poll);
    w.push(50, &Record::Ask(Ask::Corrupt { from: 65535, to: 2 }));
    w.push(60, &Record::Ask(Ask::Idr));
    assert_eq!(w.finish(70, 7, 1).unwrap(), totals);

    let mut r = Reader::open(&f.0).unwrap();
    let mut got = vec![];
    while let Some((t, rec)) = r.next_record().unwrap() {
        got.push(format!("{t} {rec:?}"));
    }
    let av = AvHeader { key_pos: 0, data_offset: 0, ..header() };
    let want = [
        format!("0 {:?}", Record::Start(media)),
        format!("10 {:?}", Record::Info(&info)),
        format!("20 {:?}", Record::Connected),
        format!("30 {:?}", Record::Av { header: av, data: &[9, 8, 7, 6] }),
        format!("40 {:?}", Record::NeedsIdr(true)),
        format!("45 {:?}", Record::Poll),
        format!("50 {:?}", Record::Ask(Ask::Corrupt { from: 65535, to: 2 })),
        format!("60 {:?}", Record::Ask(Ask::Idr)),
        format!("70 {:?}", Record::End(totals)),
    ];
    assert_eq!(got, want);
}

/// The file layout of section 8.2, byte for byte, for one record.
#[test]
fn the_layout_is_the_documented_one() {
    let f = TempFile::new("layout");
    let mut w = Writer::create(&f.0, RING_BYTES, 0).unwrap();
    w.push(0x0102, &Record::NeedsIdr(true));
    w.finish(0, 0, 0).unwrap();
    let b = std::fs::read(&f.0).unwrap();
    assert_eq!(&b[..6], b"RPREC\0");
    assert_eq!(&b[6..8], &VERSION.to_le_bytes());
    assert_eq!(&b[8..12], &[0; 4], "flags");
    let rec = &b[FILE_HEADER..FILE_HEADER + RECORD_HEADER + 1];
    assert_eq!(rec, [1, 0, 0, 0, KIND_NEEDS_IDR, DIR_IN, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 1]);
}

#[test]
fn another_version_is_refused_with_both_versions_named() {
    let mut b = MAGIC.to_vec();
    b.extend_from_slice(&(VERSION + 1).to_le_bytes());
    b.extend_from_slice(&[0; 12]);
    let e = Reader::new(&b[..]).err().unwrap();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    let msg = e.to_string();
    assert!(msg.contains(&(VERSION + 1).to_string()) && msg.contains(&VERSION.to_string()), "{msg}");
    assert!(Reader::new(&b"RIFF0000000000000000"[..]).is_err(), "not a recording");
}

/// Version 1 recordings have no `Poll` records: refused with the reason, not replayed wrong.
#[test]
fn a_version_1_recording_is_refused_with_the_reason() {
    let mut b = MAGIC.to_vec();
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&[0; 12]);
    let msg = Reader::new(&b[..]).err().unwrap().to_string();
    assert!(msg.contains("version 1") && msg.contains("Poll") && msg.contains("record it again"), "{msg}");
}

/// STREAMINFO with more than 255 profiles keeps every one: the count is not cut to a byte.
#[test]
fn info_with_more_than_255_profiles_round_trips() {
    let f = TempFile::new("profiles");
    let profiles = (0..300u32).map(|i| VideoProfile { width: i, height: i + 1, header: vec![i as u8] }).collect();
    let info = StreamInfo { video_profiles: profiles, audio_header: [5; AUDIO_HEADER_SIZE] };
    let mut w = Writer::create(&f.0, RING_BYTES, 0).unwrap();
    w.push(1, &Record::Info(&info));
    assert_eq!(w.finish(2, 0, 0).unwrap().recorder_dropped, 0);
    let mut r = Reader::open(&f.0).unwrap();
    assert_eq!(r.next_record().unwrap(), Some((1, Record::Info(&info))));
}

/// Only a `.rprec` path, whoever calls: nothing else is created, and an existing file of
/// another name is left as it was.
#[test]
fn the_writer_takes_only_an_rprec_path() {
    let dir = std::env::temp_dir();
    let pairing = dir.join(format!("rp-core-{}-regist.json", std::process::id()));
    std::fs::write(&pairing, b"pairing").unwrap();
    for name in [pairing.clone(), dir.join(format!("rp-core-{}-run", std::process::id())), dir.join("run.rprec.bak")] {
        let e = Writer::create(&name, RING_BYTES, 0).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{}", name.display());
        assert!(e.to_string().contains(".rprec"), "{e}");
    }
    assert_eq!(std::fs::read(&pairing).unwrap(), b"pairing");
    let _ = std::fs::remove_file(&pairing);
    assert!(!dir.join(format!("rp-core-{}-run", std::process::id())).exists());
}

/// New kinds keep the version: an old reader skips them by their length.
#[test]
fn an_unknown_kind_is_skipped() {
    let f = TempFile::new("unknown");
    let mut w = Writer::create(&f.0, RING_BYTES, 0).unwrap();
    w.push(5, &Record::NeedsIdr(true));
    w.finish(6, 0, 0).unwrap();
    let mut b = std::fs::read(&f.0).unwrap();
    // Turn the NeedsIdr record into kind 200.
    b[FILE_HEADER + 4] = 200;
    let mut r = Reader::new(&b[..]).unwrap();
    let (t, rec) = r.next_record().unwrap().unwrap();
    assert_eq!((t, rec), (6, Record::End(Totals::default())));
    assert!(r.next_record().unwrap().is_none());
}

#[test]
fn a_file_cut_inside_a_record_is_an_error_not_an_end() {
    let f = TempFile::new("cut");
    let mut w = Writer::create(&f.0, RING_BYTES, 0).unwrap();
    w.push(5, &Record::Av { header: header(), data: &[1; 100] });
    w.finish(6, 0, 0).unwrap();
    let b = std::fs::read(&f.0).unwrap();
    let mut r = Reader::new(&b[..FILE_HEADER + 40]).unwrap();
    assert!(r.next_record().is_err());
}

#[test]
fn a_record_larger_than_a_chunk_is_dropped_and_counted() {
    let f = TempFile::new("large");
    let mut w = Writer::create(&f.0, RING_BYTES, 0).unwrap();
    let big = vec![0u8; CHUNK];
    w.push(1, &Record::Av { header: header(), data: &big });
    w.push(2, &Record::Connected);
    assert_eq!(w.finish(3, 0, 0).unwrap().recorder_dropped, 1);
    let mut r = Reader::open(&f.0).unwrap();
    assert_eq!(r.next_record().unwrap().map(|(t, _)| t), Some(2));
}

/// Recording on: a push is a copy into a chunk the ring already holds, also when chunks
/// change hands with the file thread.
#[test]
fn push_allocates_nothing() {
    let f = TempFile::new("alloc");
    let mut w = Writer::create(&f.0, 4 * CHUNK, 0).unwrap();
    let data = [0x5a; 1200];
    let h = header();
    // About two chunks: the ring hands over a full one and takes an empty one.
    let n = crate::alloc_count::counted(|| {
        for t in 0..100 {
            w.push(t, &Record::Av { header: h, data: &data });
        }
    });
    assert_eq!(n, 0, "allocations in push");
    let t = w.finish(100, 0, 0).unwrap();
    assert_eq!(t.recorder_dropped, 0);
}

/// A recording never replaces a file: an existing path is refused and left as it was.
#[test]
fn an_existing_file_is_never_overwritten() {
    let f = TempFile::new("exists");
    std::fs::write(&f.0, b"pairing").unwrap();
    let e = Writer::create(&f.0, RING_BYTES, 0).err().unwrap();
    assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&f.0).unwrap(), b"pairing");
}

/// The user's content: on Unix only its owner can read a recording.
#[cfg(unix)]
#[test]
fn a_recording_is_the_owners_only() {
    use std::os::unix::fs::PermissionsExt;
    let f = TempFile::new("mode");
    Writer::create(&f.0, RING_BYTES, 0).unwrap().finish(0, 0, 0).unwrap();
    assert_eq!(std::fs::metadata(&f.0).unwrap().permissions().mode() & 0o777, 0o600);
}
