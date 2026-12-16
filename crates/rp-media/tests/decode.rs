//! Headless decode of the clips in `testdata/` (regenerate with `testdata/make_clips.sh`) through
//! the real hardware decoder. Counters are asserted exactly; timings are only printed.
#![cfg(target_vendor = "apple")]

use std::path::PathBuf;
use std::time::Instant;

use rp_media::apple::{FOURCC_NV12, FOURCC_P010, VtMetalSink, hardware_decode_supported};
use rp_media::{Codec, ColorSpace, Error, SinkStats, VideoSink, annexb};

const CLIP_FRAMES: u64 = 60;
const GOP: usize = 30;

fn clip(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(name);
    std::fs::read(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run testdata/make_clips.sh)", path.display()))
}

/// True (after saying so) when this machine cannot run the test at all.
fn skip_without_hardware(codec: Codec) -> bool {
    if hardware_decode_supported(codec) {
        return false;
    }
    eprintln!("SKIP: no hardware decoder for {codec:?} on this machine");
    true
}

fn submit_all(sink: &mut VtMetalSink, aus: &[&[u8]]) {
    for (i, au) in aus.iter().enumerate() {
        sink.submit(au, i as u16, None, Instant::now())
            .unwrap_or_else(|e| panic!("frame {i}: {e}"));
    }
    sink.flush();
}

fn report(name: &str, s: &SinkStats) {
    eprintln!(
        "{name}: {} frames {}x{} {}  decode avg {} us (last {})  submit avg {} us max {} us  buffers {}",
        s.frames_decoded,
        s.width,
        s.height,
        s.pixel_format_fourcc().iter().collect::<String>(),
        s.avg_decode_us(),
        s.last_decode_us,
        s.avg_submit_us(),
        s.max_submit_us,
        s.input_buffers,
    );
}

/// Every frame of `name` decodes, in the expected pixel format and size, with no copies, no
/// errors, one decoder session and a bounded number of input buffers.
fn decodes_cleanly(name: &str, codec: Codec, bit_depth: u8, fourcc: u32) {
    if skip_without_hardware(codec) {
        return;
    }
    let data = clip(name);
    let aus: Vec<&[u8]> = annexb::access_units(codec.is_hevc(), &data).collect();
    assert_eq!(aus.len() as u64, CLIP_FRAMES, "access unit split");

    let mut sink = VtMetalSink::headless();
    assert_eq!(
        sink.submit(aus[0], 0, Some(true), Instant::now()),
        Err(Error::NotConfigured)
    );
    assert!(!sink.request_idr(), "nothing to request before configure");

    // The first access unit starts with the parameter sets, like a STREAMINFO header.
    let format = sink.configure(codec, aus[0]).expect("configure");
    assert_eq!(
        (format.width, format.height, format.bit_depth),
        (320, 180, bit_depth)
    );
    assert_eq!(format.color, rp_media::ColorSpace::of(codec));
    assert_eq!(sink.format(), Some(format));
    assert!(sink.request_idr(), "a fresh stream needs an IDR");

    submit_all(&mut sink, &aus);
    let s = sink.stats();
    report(name, &s);
    assert_eq!(s.frames_submitted, CLIP_FRAMES);
    assert_eq!(s.frames_decoded, CLIP_FRAMES);
    assert_eq!(s.decode_errors, 0);
    assert_eq!(s.frames_dropped, 0);
    assert_eq!(s.frames_presented, 0, "headless");
    assert_eq!(s.frame_copies, 0);
    assert_eq!(s.sessions_created, 1);
    assert_eq!((s.width, s.height), (320, 180));
    assert_eq!(
        s.pixel_format,
        fourcc,
        "decoder output format {:?}",
        s.pixel_format_fourcc()
    );
    assert!(!sink.request_idr());
    assert!(
        (1..=8).contains(&s.input_buffers),
        "input buffers: {}",
        s.input_buffers
    );

    // A second pass over the clip reuses the session and allocates no further input buffers.
    submit_all(&mut sink, &aus);
    let s2 = sink.stats();
    assert_eq!(s2.frames_decoded, 2 * CLIP_FRAMES);
    assert_eq!(s2.decode_errors, 0);
    assert_eq!(s2.sessions_created, 1);
    assert_eq!(
        s2.input_buffers, s.input_buffers,
        "steady state must not allocate input buffers"
    );
}

#[test]
fn h264_8bit_decodes_to_nv12() {
    decodes_cleanly("h264_8bit.h264", Codec::H264, 8, FOURCC_NV12);
}

#[test]
fn hevc_8bit_decodes_to_nv12() {
    decodes_cleanly("hevc_8bit.h265", Codec::H265, 8, FOURCC_NV12);
}

#[test]
fn hevc_10bit_decodes_to_p010() {
    decodes_cleanly("hevc_10bit.h265", Codec::H265, 10, FOURCC_P010);
}

/// `H265Hdr` takes a Main 10 stream and reports the PQ / BT.2020 colour description.
#[test]
fn hevc_hdr_codec_accepts_10bit() {
    if skip_without_hardware(Codec::H265Hdr) {
        return;
    }
    let data = clip("hevc_10bit.h265");
    let aus: Vec<&[u8]> = annexb::access_units(true, &data).collect();
    let mut sink = VtMetalSink::headless();
    let format = sink.configure(Codec::H265Hdr, aus[0]).expect("configure");
    assert_eq!(format.color, ColorSpace::HdrPq2020);
    assert_eq!(format.bit_depth, 10);
    submit_all(&mut sink, &aus);
    let s = sink.stats();
    assert_eq!((s.frames_decoded, s.decode_errors), (CLIP_FRAMES, 0));
    assert_eq!(s.pixel_format, FOURCC_P010);
}

/// Without an IDR nothing is fed to the decoder: P-frames are dropped and counted, and the IDR
/// request stays up until an IDR has decoded.
#[test]
fn waits_for_an_idr() {
    if skip_without_hardware(Codec::H265) {
        return;
    }
    let data = clip("hevc_8bit.h265");
    let aus: Vec<&[u8]> = annexb::access_units(true, &data).collect();
    let mut sink = VtMetalSink::headless();
    sink.configure(Codec::H265, aus[0]).expect("configure");

    submit_all(&mut sink, &aus[1..5]);
    let s = sink.stats();
    assert_eq!((s.frames_submitted, s.frames_decoded), (4, 0));
    assert_eq!(
        (s.dropped_waiting_idr, s.frames_dropped, s.decode_errors),
        (4, 4, 0)
    );
    assert_eq!(
        s.sessions_created, 1,
        "configure builds the decoder ahead of the first frame"
    );
    assert!(sink.request_idr());

    submit_all(&mut sink, &aus[GOP..]);
    let s = sink.stats();
    assert_eq!(s.frames_decoded, (aus.len() - GOP) as u64);
    assert_eq!((s.dropped_waiting_idr, s.decode_errors), (4, 0));
    assert!(!sink.request_idr());
}

/// A header with no usable parameter sets is refused and leaves the sink as it was.
#[test]
fn rejects_bad_headers() {
    let mut sink = VtMetalSink::headless();
    assert_eq!(
        sink.configure(Codec::H264, &[]),
        Err(Error::MissingParameterSets)
    );
    assert_eq!(
        sink.configure(Codec::H265, b"not a header"),
        Err(Error::MissingParameterSets)
    );
    // HEVC parameter sets offered as H.264: no SPS/PPS of that codec in there.
    let data = clip("hevc_8bit.h265");
    let first = annexb::access_units(true, &data)
        .next()
        .expect("clip has frames");
    assert!(sink.configure(Codec::H264, first).is_err());
    assert_eq!(sink.format(), None);
    assert!(!sink.request_idr());

    if skip_without_hardware(Codec::H265) {
        return;
    }
    // A failed reconfigure keeps a working stream working.
    let aus: Vec<&[u8]> = annexb::access_units(true, &data).collect();
    let format = sink.configure(Codec::H265, aus[0]).expect("configure");
    assert!(sink.configure(Codec::H265, &[0, 0, 0, 1]).is_err());
    assert_eq!(sink.format(), Some(format));
    submit_all(&mut sink, &aus);
    assert_eq!(sink.stats().frames_decoded, CLIP_FRAMES);
}

/// The stream switches from 8-bit to 10-bit with in-band parameter sets only (no `configure`):
/// the sink follows, rebuilds the decoder once and switches the output format.
#[test]
fn follows_in_band_format_change() {
    if skip_without_hardware(Codec::H265) {
        return;
    }
    let (a, b) = (clip("hevc_8bit.h265"), clip("hevc_10bit.h265"));
    let first: Vec<&[u8]> = annexb::access_units(true, &a).collect();
    let second: Vec<&[u8]> = annexb::access_units(true, &b).collect();
    let mut sink = VtMetalSink::headless();
    sink.configure(Codec::H265, first[0]).expect("configure");
    submit_all(&mut sink, &first);
    assert_eq!(sink.stats().pixel_format, FOURCC_NV12);
    assert_eq!(sink.format().map(|f| f.bit_depth), Some(8));

    submit_all(&mut sink, &second);
    let s = sink.stats();
    assert_eq!(s.frames_decoded, 2 * CLIP_FRAMES);
    assert_eq!((s.decode_errors, s.frames_dropped), (0, 0));
    assert_eq!(s.sessions_created, 2);
    assert_eq!(s.pixel_format, FOURCC_P010);
    assert_eq!(sink.format().map(|f| f.bit_depth), Some(10));
    assert!(!sink.request_idr());
}

/// Switching codec through `configure` replaces the decoder.
#[test]
fn reconfigures_across_codecs() {
    if skip_without_hardware(Codec::H264) || skip_without_hardware(Codec::H265) {
        return;
    }
    let (a, b) = (clip("h264_8bit.h264"), clip("hevc_8bit.h265"));
    let first: Vec<&[u8]> = annexb::access_units(false, &a).collect();
    let second: Vec<&[u8]> = annexb::access_units(true, &b).collect();
    let mut sink = VtMetalSink::headless();
    sink.configure(Codec::H264, first[0])
        .expect("configure h264");
    submit_all(&mut sink, &first);
    sink.configure(Codec::H265, second[0])
        .expect("configure hevc");
    assert!(sink.request_idr());
    submit_all(&mut sink, &second);
    let s = sink.stats();
    assert_eq!((s.frames_decoded, s.decode_errors), (2 * CLIP_FRAMES, 0));
    assert_eq!(s.sessions_created, 2);
}

/// The sink is built on one thread and driven from another (how the engine uses it), while a
/// third polls `stats` / `request_idr`.
#[test]
fn sink_moves_to_a_worker_thread() {
    if skip_without_hardware(Codec::H264) {
        return;
    }
    let data = clip("h264_8bit.h264");
    let mut sink = VtMetalSink::headless();
    let worker = std::thread::spawn(move || {
        let aus: Vec<&[u8]> = annexb::access_units(false, &data).collect();
        sink.configure(Codec::H264, aus[0]).expect("configure");
        submit_all(&mut sink, &aus);
        sink
    });
    let sink = worker.join().expect("worker");
    let stats = std::thread::scope(|scope| {
        scope
            .spawn(|| (sink.stats(), sink.request_idr()))
            .join()
            .expect("poller")
    });
    assert_eq!(stats.0.frames_decoded, CLIP_FRAMES);
    assert!(!stats.1);
}

/// A real console capture, when one is around: `RP_MEDIA_CAPTURE=/path/to/out.h265`, or a file at
/// `testdata/capture.h265` (git-ignored). Raw Annex-B HEVC, header first.
#[test]
fn decodes_console_capture_if_present() {
    let path = std::env::var_os("RP_MEDIA_CAPTURE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/capture.h265"));
    let Ok(data) = std::fs::read(&path) else {
        eprintln!(
            "SKIP: no capture at {} (set RP_MEDIA_CAPTURE)",
            path.display()
        );
        return;
    };
    if skip_without_hardware(Codec::H265) {
        return;
    }
    let aus: Vec<&[u8]> = annexb::access_units(true, &data).collect();
    assert!(!aus.is_empty(), "no access units in {}", path.display());
    let mut sink = VtMetalSink::headless();
    let format = sink
        .configure(Codec::H265, aus[0])
        .expect("configure from the capture's header");
    eprintln!("capture: {} access units, {format:?}", aus.len());
    submit_all(&mut sink, &aus);
    let s = sink.stats();
    report("capture", &s);
    assert_eq!(s.frames_submitted, aus.len() as u64);
    assert_eq!(s.frames_decoded, s.frames_submitted);
    assert_eq!(
        (s.decode_errors, s.frames_dropped, s.frame_copies),
        (0, 0, 0)
    );
    assert_eq!((s.width, s.height), (format.width, format.height));
    let expected = if format.bit_depth > 8 {
        FOURCC_P010
    } else {
        FOURCC_NV12
    };
    assert_eq!(s.pixel_format, expected);
    assert!(!sink.request_idr());
}

#[test]
fn hidden_sink_decodes_without_presenting() {
    if skip_without_hardware(Codec::H265) {
        return;
    }
    let data = clip("hevc_8bit.h265");
    let aus: Vec<&[u8]> = rp_media::annexb::access_units(true, &data).collect();
    let mut sink = VtMetalSink::headless();
    sink.configure(Codec::H265, aus[0]).unwrap();

    sink.set_presenting(false);
    submit_all(&mut sink, &aus);
    sink.flush();
    let hidden = sink.stats();
    assert!(hidden.frames_decoded > 0);
    assert_eq!(hidden.frames_decoded, hidden.frames_submitted);
    assert_eq!(hidden.skipped_hidden, hidden.frames_decoded);
    assert_eq!(hidden.frames_dropped, 0, "hidden frames are not drops");
    assert_eq!(hidden.decode_errors, 0);

    // Back on: the counter stops and decoding carries on.
    sink.set_presenting(true);
    submit_all(&mut sink, &aus);
    sink.flush();
    let shown = sink.stats();
    assert_eq!(shown.frames_decoded, shown.frames_submitted);
    assert!(shown.frames_decoded > hidden.frames_decoded);
    assert_eq!(shown.skipped_hidden, hidden.skipped_hidden);
    assert_eq!(shown.decode_errors, 0);
}

#[test]
fn reconfigure_keeps_the_idr_request_up() {
    if skip_without_hardware(Codec::H265) {
        return;
    }
    let data = clip("hevc_8bit.h265");
    let aus: Vec<&[u8]> = rp_media::annexb::access_units(true, &data).collect();
    let mut sink = VtMetalSink::headless();
    sink.configure(Codec::H265, aus[0]).unwrap();
    sink.submit(aus[0], 0, None, Instant::now()).unwrap();
    // Reconfigured while that IDR may still be inside the decoder: its completion must not
    // cancel the request the reconfigure raised.
    sink.configure(Codec::H265, aus[0]).unwrap();
    sink.flush();
    assert!(
        sink.request_idr(),
        "the earlier IDR must not have cleared it"
    );
    sink.submit(aus[1], 1, None, Instant::now()).unwrap();
    sink.flush();
    assert!(sink.request_idr());
    assert_eq!(sink.stats().dropped_waiting_idr, 1);
}

#[test]
fn recovers_from_a_decode_error_at_the_next_idr() {
    if skip_without_hardware(Codec::H265) {
        return;
    }
    let data = clip("hevc_8bit.h265");
    let aus: Vec<&[u8]> = rp_media::annexb::access_units(true, &data).collect();
    let mut sink = VtMetalSink::headless();
    sink.configure(Codec::H265, aus[0]).unwrap();
    submit_all(&mut sink, &aus[..10]);
    assert!(!sink.request_idr());

    sink.inject_decode_failure();
    assert!(sink.request_idr());
    let before = sink.stats();
    for (i, au) in aus[10..15].iter().enumerate() {
        sink.submit(au, i as u16, None, Instant::now()).unwrap();
    }
    sink.flush();
    let gated = sink.stats();
    assert_eq!(
        gated.frames_decoded, before.frames_decoded,
        "P frames are gated"
    );
    assert_eq!(gated.dropped_waiting_idr, before.dropped_waiting_idr + 5);
    assert!(sink.request_idr(), "still asking while frames are dropped");

    submit_all(&mut sink, &aus); // the stream again, from its IDR
    let healed = sink.stats();
    assert!(!sink.request_idr());
    assert_eq!(
        healed.frames_decoded,
        gated.frames_decoded + aus.len() as u64
    );
    assert_eq!(healed.decode_errors, 1);
}
