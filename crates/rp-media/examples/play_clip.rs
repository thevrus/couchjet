//! Plays a raw Annex-B elementary stream (a Remote Play dump, or a clip from `testdata/`) in a
//! bare window and prints the sink's counters once a second.
//!
//! ```text
//! cargo run --release -p rp-media --example play_clip -- <file> [options]
//!   --codec h264|h265|h265hdr   default: by extension (.h264 → h264, anything else → h265)
//!   --fps N                     feed rate, default 60
//!   --seconds N                 stop after N seconds and print a summary (default: loop forever)
//!   --sync                      decode synchronously inside submit (default: asynchronous)
//!   --headless                  no window: decode and count only
//!   --minimize-at S             minimise the window S seconds in (occlusion test)
//!   --restore-at S              bring it back S seconds in
//!   --window WxH                window size in points, default 960x540 (1080p on Retina);
//!                               larger than the stream turns on upscaling where it is asked for
//!   --cover                     open a second, smaller window on top (partial occlusion test)
//!   --hide-at S / --show-at S   call set_presenting(false) / (true) S seconds in
//!   --configure-lead-ms N       wait N ms between configure and the first frame, as a live
//!                               session does between STREAMINFO and the first IDR
//! ```
//!
//! The shape to copy: the main thread opens the window, builds the sink from its layer and runs
//! AppKit; a plain thread owns the sink and calls `configure` / `submit`.

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = macos::run() {
        eprintln!("play_clip: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("play_clip needs macOS");
}

#[cfg(target_os = "macos")]
mod macos {
    use std::time::{Duration, Instant};

    use rp_media::apple::VtMetalSink;
    use rp_media::apple::window::{Window, run_app, run_on_main};
    use rp_media::{Codec, SinkStats, VideoSink, annexb};

    struct Options {
        path: String,
        codec: Codec,
        fps: f64,
        seconds: Option<f64>,
        sync: bool,
        headless: bool,
        minimize_at: Option<f64>,
        restore_at: Option<f64>,
        cover: bool,
        window: (f64, f64),
        configure_lead_ms: u64,
        hide_at: Option<f64>,
        show_at: Option<f64>,
    }

    /// Bit 0: the window is (partly) on screen. Bit 1: it is the frontmost window. 9: not known yet.
    static VISIBLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(9);

    thread_local! {
        /// The windows, parked on the main thread that owns them.
        static WINDOWS: std::cell::RefCell<Vec<Window>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn options() -> Result<Options, String> {
        let mut args = std::env::args().skip(1);
        let mut o = Options {
            path: String::new(),
            codec: Codec::H265,
            fps: 60.0,
            seconds: None,
            window: (960.0, 540.0),
            sync: false,
            headless: false,
            minimize_at: None,
            restore_at: None,
            cover: false,
            configure_lead_ms: 0,
            hide_at: None,
            show_at: None,
        };
        let mut codec = None;
        while let Some(arg) = args.next() {
            let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
            match arg.as_str() {
                "--codec" => {
                    codec = Some(match value("--codec")?.as_str() {
                        "h264" => Codec::H264,
                        "h265" => Codec::H265,
                        "h265hdr" => Codec::H265Hdr,
                        other => return Err(format!("unknown codec {other}")),
                    })
                }
                "--fps" => o.fps = value("--fps")?.parse().map_err(|e| format!("--fps: {e}"))?,
                "--seconds" => {
                    o.seconds = Some(
                        value("--seconds")?
                            .parse()
                            .map_err(|e| format!("--seconds: {e}"))?,
                    )
                }
                "--sync" => o.sync = true,
                "--headless" => o.headless = true,
                "--cover" => o.cover = true,
                "--window" => {
                    let size = value("--window")?;
                    let (w, h) = size.split_once('x').ok_or("--window: WxH")?;
                    let parse = |n: &str| n.parse::<f64>().map_err(|e| format!("--window: {e}"));
                    o.window = (parse(w)?, parse(h)?);
                }
                "--hide-at" => {
                    o.hide_at = Some(
                        value("--hide-at")?
                            .parse()
                            .map_err(|e| format!("--hide-at: {e}"))?,
                    )
                }
                "--show-at" => {
                    o.show_at = Some(
                        value("--show-at")?
                            .parse()
                            .map_err(|e| format!("--show-at: {e}"))?,
                    )
                }
                "--configure-lead-ms" => {
                    o.configure_lead_ms = value("--configure-lead-ms")?
                        .parse()
                        .map_err(|e| format!("--configure-lead-ms: {e}"))?
                }
                "--minimize-at" => {
                    o.minimize_at = Some(
                        value("--minimize-at")?
                            .parse()
                            .map_err(|e| format!("--minimize-at: {e}"))?,
                    )
                }
                "--restore-at" => {
                    o.restore_at = Some(
                        value("--restore-at")?
                            .parse()
                            .map_err(|e| format!("--restore-at: {e}"))?,
                    )
                }
                path if !path.starts_with("--") && o.path.is_empty() => o.path = path.to_owned(),
                other => return Err(format!("unexpected argument {other}")),
            }
        }
        if o.path.is_empty() {
            return Err("usage: play_clip <file> [--codec h264|h265|h265hdr] [--fps N] [--seconds N] [--sync] [--headless]".into());
        }
        o.codec = codec.unwrap_or(if o.path.ends_with(".h264") || o.path.ends_with(".264") {
            Codec::H264
        } else {
            Codec::H265
        });
        Ok(o)
    }

    pub fn run() -> Result<(), String> {
        let o = options()?;
        let data = std::fs::read(&o.path).map_err(|e| format!("{}: {e}", o.path))?;
        if o.headless {
            feed(VtMetalSink::headless(), &o, &data);
            return Ok(());
        }
        let window = Window::open("rp-media play_clip", o.window.0, o.window.1).map_err(|e| e.to_string())?;
        println!(
            "window number {} screen max {:?} Hz",
            window.number(),
            window.screen_max_fps()
        );
        if let Some((rect, scale)) = window.content_rect() {
            println!("content rect {rect:?} scale {scale}");
        }
        // SAFETY: the window's own live CAMetalLayer; the sink retains it.
        let sink =
            unsafe { VtMetalSink::with_layer(window.layer_ptr()) }.map_err(|e| e.to_string())?;
        WINDOWS.with_borrow_mut(|w| w.push(window));
        if o.cover {
            let cover = Window::open("cover", 420.0, 300.0).map_err(|e| e.to_string())?;
            WINDOWS.with_borrow_mut(|w| w.push(cover));
        }
        std::thread::Builder::new()
            .name("feeder".into())
            .spawn(move || {
                feed(sink, &o, &data);
                std::process::exit(0);
            })
            .map_err(|e| e.to_string())?;
        run_app(|| false).map(drop).map_err(|e| e.to_string())
    }

    /// Owns the sink: configures it from the stream's leading parameter sets, then submits one
    /// access unit per frame interval, looping the clip.
    fn feed(mut sink: VtMetalSink, o: &Options, data: &[u8]) {
        sink.set_synchronous_decode(o.sync);
        let hevc = o.codec.is_hevc();
        let aus: Vec<&[u8]> = annexb::access_units(hevc, data).collect();
        let Some(first) = aus.first() else {
            eprintln!("no access units in {}", o.path);
            return;
        };
        let configure_at = Instant::now();
        match sink.configure(o.codec, first) {
            Ok(format) => println!("{}: {} access units, {format:?}", o.path, aus.len()),
            Err(e) => {
                eprintln!("configure: {e}");
                return;
            }
        }

        let configure_us = configure_at.elapsed().as_micros();
        std::thread::sleep(Duration::from_millis(o.configure_lead_ms));
        let mut first_frame = true;

        let interval = Duration::from_secs_f64(1.0 / o.fps);
        let started = Instant::now();
        let mut due = started;
        let mut last_report = started;
        let mut last = sink.stats();
        let mut second: Vec<u64> = Vec::with_capacity(1024);
        let mut all: Vec<u64> = Vec::with_capacity(1 << 16);
        let mut errors = 0u64;
        let (mut minimize_at, mut restore_at) = (o.minimize_at, o.restore_at);
        let (mut hide_at, mut show_at) = (o.hide_at, o.show_at);
        'play: loop {
            for (i, au) in aus.iter().enumerate() {
                let now = Instant::now();
                if let Some(wait) = due.checked_duration_since(now) {
                    std::thread::sleep(wait);
                }
                due += interval;

                let arrival = Instant::now();
                if let Err(e) = sink.submit(au, i as u16, None, arrival) {
                    errors += 1;
                    eprintln!("frame {i}: {e}");
                }
                let took = arrival.elapsed().as_micros() as u64;
                second.push(took);
                if first_frame {
                    first_frame = false;
                    // Wait for the first picture (decoded, when headless) and time it.
                    let deadline = Instant::now() + Duration::from_secs(1);
                    let (shown, stats) = loop {
                        let s = sink.stats();
                        let shown = s.frames_presented > 0 || (o.headless && s.frames_decoded > 0);
                        if shown || Instant::now() > deadline {
                            break (shown, s);
                        }
                        std::thread::sleep(Duration::from_micros(100));
                    };
                    println!(
                        "FIRST shown={shown} configure_us={configure_us} lead_ms={} first_submit_us={took} \
                         first_decode_us={} arrival_to_shown_us={} configure_to_shown_us={}",
                        o.configure_lead_ms,
                        stats.last_decode_us,
                        stats.last_total_us,
                        configure_at.elapsed().as_micros(),
                    );
                    due = Instant::now() + interval;
                }

                if last_report.elapsed() >= Duration::from_secs(1) {
                    last_report = Instant::now();
                    let now_stats = sink.stats();
                    report(&now_stats.since(&last), &mut second, sink.request_idr());
                    last = now_stats;
                    let epoch_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis());
                    println!(
                        "MARK au={i} epoch_ms={epoch_ms} visible={}",
                        VISIBLE.load(std::sync::atomic::Ordering::Relaxed)
                    );
                    all.append(&mut second);
                }
                let elapsed = started.elapsed().as_secs_f64();
                if !o.headless {
                    run_on_main(|| {
                        WINDOWS.with_borrow(|w| {
                            if let Some(window) = w.first() {
                                let visible = u8::from(window.is_visible())
                                    + 2 * u8::from(window.is_frontmost());
                                VISIBLE.store(visible, std::sync::atomic::Ordering::Relaxed);
                            }
                        })
                    });
                }
                if minimize_at.is_some_and(|t| elapsed >= t) {
                    minimize_at = None;
                    println!("-- minimise");
                    run_on_main(|| {
                        WINDOWS.with_borrow(|w| w.iter().take(1).for_each(Window::miniaturize))
                    });
                }
                if restore_at.is_some_and(|t| elapsed >= t) {
                    restore_at = None;
                    println!("-- restore");
                    run_on_main(|| {
                        WINDOWS.with_borrow(|w| w.iter().take(1).for_each(Window::deminiaturize))
                    });
                }
                if hide_at.is_some_and(|t| elapsed >= t) {
                    hide_at = None;
                    println!("-- set_presenting(false)");
                    sink.set_presenting(false);
                }
                if show_at.is_some_and(|t| elapsed >= t) {
                    show_at = None;
                    println!("-- set_presenting(true)");
                    sink.set_presenting(true);
                }
                if o.seconds.is_some_and(|s| elapsed >= s) {
                    break 'play;
                }
            }
        }
        sink.flush();
        all.append(&mut second);
        let total = sink.stats();
        let (p50, p99) = percentiles(&mut all);
        println!(
            "SUMMARY {} mode={} frames submitted={} decoded={} presented={} on_glass={} glass_zero={} \
             dropped={} (idr={} decoder={} drawable={} superseded={}) decode_errors={} submit_errors={errors} \
             | avg us: decode={} decode->present={} decode->glass={} arrival->presented={} \
             | submit us: p50={p50} p99={p99} max={} | max_drawable_wait_us={} \
             | {}x{} {} sessions={} input_buffers={} copies={} ticks={} skipped_hidden={}",
            o.path,
            if o.sync { "sync" } else { "async" },
            total.frames_submitted,
            total.frames_decoded,
            total.frames_presented,
            total.frames_on_glass,
            total.frames_glass_unreported,
            total.frames_dropped,
            total.dropped_waiting_idr,
            total.dropped_by_decoder,
            total.dropped_no_drawable,
            total.dropped_superseded,
            total.decode_errors,
            total.avg_decode_us(),
            total.avg_present_us(),
            total.avg_glass_us(),
            total.avg_total_us(),
            total.max_submit_us,
            total.max_drawable_wait_us,
            total.width,
            total.height,
            total.pixel_format_fourcc().iter().collect::<String>(),
            total.sessions_created,
            total.input_buffers,
            total.frame_copies,
            total.display_ticks,
            total.skipped_hidden,
        );
    }

    fn report(s: &SinkStats, submit_us: &mut [u64], need_idr: bool) {
        let (p50, p99) = percentiles(submit_us);
        println!(
            "frames {:>3} decoded {:>3} presented {:>3} | avg decode {:>5} us  decode->present {:>5} us  \
             decode->glass {:>6} us  arrival->presented {:>5} us | drops {} (drawable {}) errors {} \
             | submit p50 {p50} p99 {p99} us | glass {} zero {} wait_max {} us | superseded {} ticks {} hidden {} probes {} recov {}{}",
            s.frames_submitted,
            s.frames_decoded,
            s.frames_presented,
            s.avg_decode_us(),
            s.avg_present_us(),
            s.avg_glass_us(),
            s.avg_total_us(),
            s.frames_dropped,
            s.dropped_no_drawable,
            s.decode_errors,
            s.frames_on_glass,
            s.frames_glass_unreported,
            s.max_drawable_wait_us,
            s.dropped_superseded,
            s.display_ticks,
            s.skipped_hidden,
            s.layer_probes,
            s.layer_recoveries,
            if need_idr { " | NEED IDR" } else { "" },
        );
    }

    fn percentiles(samples: &mut [u64]) -> (u64, u64) {
        if samples.is_empty() {
            return (0, 0);
        }
        samples.sort_unstable();
        let at = |p: f64| samples[((samples.len() - 1) as f64 * p).round() as usize];
        (at(0.50), at(0.99))
    }
}
