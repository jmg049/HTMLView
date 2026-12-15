//! A live audio plot on the message channel, as an application would build one: Rust streams
//! a waveform and a spectrogram with `send_latest` many times a second while controls in the
//! page send parameter changes back.
//!
//! They need Xvfb, WebKitWebDriver and a built viewer:
//! `cargo build -p html_view_app && cargo test -p html_view_harness --test live_plot -- --ignored --nocapture`
//!
//! Only for Linux, where the harness has a virtual display to open the window on.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code

use html_view::{Channel, ChannelError, ChannelOptions, ViewerOptions};
use html_view_harness::Window;
use html_view_shared::ViewerContent;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const NEEDS: &str = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`";
const WAIT: Duration = Duration::from_secs(20);

/// Samples in one waveform frame.
const WAVE_LEN: usize = 4096;
/// Frequency bins and time columns in one spectrogram frame.
const BINS: usize = 513;
const COLUMNS: usize = 64;

/// The page: draws the newest waveform and spectrogram on each animation frame, and sends a
/// numbered control message every 10 ms, as a slider being dragged would.
///
/// The first sample of each waveform is the frame number, so the page can check order and
/// report which frame it has.
const PAGE: &str = r#"<!DOCTYPE html>
<canvas id="wave" width="800" height="200"></canvas>
<canvas id="spec" width="512" height="256"></canvas>
<p id="info">waiting</p>
<script>
  const BINS = 513, COLUMNS = 64;
  const stats = window.stats = {
    frames: 0, specs: 0, lastFrame: -1, disorder: 0, maxGapMs: 0, drawn: 0,
    sent: 0, sendErrors: 0, closed: false,
  };
  let wave = null, spec = null, lastAt = 0;
  htmlview.onArray((name, a) => {
    const now = performance.now();
    if (name === "wave") {
      const frame = a[0];
      if (frame <= stats.lastFrame) stats.disorder++;
      stats.lastFrame = frame;
      if (stats.frames > 0) stats.maxGapMs = Math.max(stats.maxGapMs, now - lastAt);
      lastAt = now;
      stats.frames++;
      wave = a.slice();
    } else if (name === "spec") {
      stats.specs++;
      spec = a.slice();
    }
  });

  const wc = document.getElementById("wave").getContext("2d");
  const sc = document.getElementById("spec").getContext("2d");
  const image = sc.createImageData(COLUMNS, BINS);
  const off = new OffscreenCanvas(COLUMNS, BINS);
  const oc = off.getContext("2d");
  function draw() {
    if (wave) {
      wc.clearRect(0, 0, 800, 200);
      wc.beginPath();
      for (let i = 1; i < wave.length; i++) {
        const x = (i / wave.length) * 800, y = 100 - wave[i] * 90;
        if (i === 1) wc.moveTo(x, y); else wc.lineTo(x, y);
      }
      wc.stroke();
    }
    if (spec) {
      // spec is column-major: COLUMNS columns of BINS values in 0..1.
      for (let c = 0; c < COLUMNS; c++) {
        for (let b = 0; b < BINS; b++) {
          const v = Math.max(0, Math.min(255, spec[c * BINS + b] * 255));
          const p = ((BINS - 1 - b) * COLUMNS + c) * 4;
          image.data[p] = v; image.data[p + 1] = v / 2; image.data[p + 2] = 255 - v;
          image.data[p + 3] = 255;
        }
      }
      oc.putImageData(image, 0, 0);
      sc.drawImage(off, 0, 0, 512, 256);
    }
    stats.drawn++;
    document.getElementById("info").textContent =
      "frames " + stats.frames + ", drawn " + stats.drawn + ", controls " + stats.sent;
    requestAnimationFrame(draw);
  }
  requestAnimationFrame(draw);

  const timer = setInterval(() => {
    if (htmlview.closed) {
      stats.closed = true;
      clearInterval(timer);
      return;
    }
    const seq = stats.sent++;
    htmlview.send({ seq, gain: seq % 100, frame: stats.lastFrame })
      .catch(() => stats.sendErrors++);
  }, 10);
</script>"#;

fn open() -> Window {
    let mut options = ViewerOptions::new()
        .content(ViewerContent::InlineHtml {
            html: PAGE.into(),
            base_dir: None,
        })
        .build();
    options.window.width = Some(840);
    options.window.height = Some(560);
    let window = Window::open_with_channel(options, ChannelOptions::new()).expect(NEEDS);
    window
        .wait_for("window.stats !== undefined", WAIT)
        .expect("page loaded");
    window
}

/// What the streaming thread saw.
struct Sent {
    updates: u64,
    /// Longest time one update took to queue.
    slowest: Duration,
    /// When each update was queued, by frame number.
    times: Vec<Instant>,
    /// Why sending stopped, if the channel closed.
    error: Option<ChannelError>,
}

/// Stream one waveform and one spectrogram per update, `rate` times a second, until `stop`
/// is set or the channel closes.
fn stream(channel: Channel, rate: u32, stop: Arc<AtomicBool>) -> JoinHandle<Sent> {
    std::thread::spawn(move || {
        let period = Duration::from_secs(1) / rate;
        let start = Instant::now();
        let mut wave = vec![0.0f32; WAVE_LEN];
        let mut spec = vec![0.0f32; BINS * COLUMNS];
        let mut sent = Sent {
            updates: 0,
            slowest: Duration::ZERO,
            times: Vec::new(),
            error: None,
        };
        while !stop.load(Ordering::Relaxed) {
            let frame = sent.updates;
            let t = frame as f32 / rate as f32;
            wave[0] = frame as f32;
            for (i, y) in wave.iter_mut().enumerate().skip(1) {
                *y = (std::f32::consts::TAU * (i as f32 / 512.0 - t)).sin();
            }
            for (i, v) in spec.iter_mut().enumerate() {
                let (c, b) = (i / BINS, i % BINS);
                *v = 0.5 + 0.5 * ((b as f32 / 40.0) + (c as f32 + t * 30.0) / 10.0).sin();
            }
            let begin = Instant::now();
            sent.times.push(begin);
            let result = channel
                .send_latest("wave", &wave)
                .and_then(|()| channel.send_latest("spec", &spec));
            sent.slowest = sent.slowest.max(begin.elapsed());
            if let Err(e) = result {
                sent.error = Some(e);
                break;
            }
            sent.updates += 1;
            let next = start + period * (sent.updates as u32);
            if let Some(wait) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        sent
    })
}

/// What the receiving thread saw of the control messages.
#[derive(Default)]
struct Controls {
    count: u64,
    /// Messages whose `seq` was not one more than the one before.
    out_of_order: Vec<(u64, u64)>,
    /// Frame number the page reported, and when it arrived.
    reports: Vec<(u64, Instant)>,
}

/// Read control messages until the channel closes.
fn receive(channel: Channel) -> JoinHandle<Controls> {
    std::thread::spawn(move || {
        let mut controls = Controls::default();
        let mut expected = 0;
        for message in channel.iter() {
            let seq = message["seq"].as_u64().unwrap();
            if seq != expected {
                controls.out_of_order.push((expected, seq));
            }
            expected = seq + 1;
            controls.count += 1;
            if let Some(frame) = message["frame"].as_f64()
                && frame >= 0.0
            {
                controls.reports.push((frame as u64, Instant::now()));
            }
        }
        controls
    })
}

/// Resident memory, in KiB, of process `pid` and every process under it (WebKit runs the
/// page in child processes).
fn tree_rss_kib(pid: u32) -> u64 {
    let mut total = 0;
    let mut pending = vec![pid];
    while let Some(p) = pending.pop() {
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{p}/status")) {
            total += status
                .lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .unwrap_or(0);
        }
        let children =
            std::fs::read_to_string(format!("/proc/{p}/task/{p}/children")).unwrap_or_default();
        pending.extend(
            children
                .split_whitespace()
                .filter_map(|c| c.parse::<u32>().ok()),
        );
    }
    total
}

fn stats(window: &Window) -> Value {
    window.eval("return window.stats").unwrap()
}

/// Where `SCREENSHOT_DIR` is set, save a screenshot there to look at.
fn keep_screenshot(window: &Window, name: &str) {
    if let Some(dir) = std::env::var_os("SCREENSHOT_DIR") {
        window
            .save_screenshot(std::path::Path::new(&dir).join(name))
            .unwrap();
    }
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn a_live_plot_streams_for_twenty_seconds_without_growing_or_stalling() {
    let window = open();
    let channel = window.channel().unwrap().clone();
    let stop = Arc::new(AtomicBool::new(false));
    let rate = 100;
    let sender = stream(channel.clone(), rate, stop.clone());
    let receiver = receive(channel.clone());
    let pid = window.viewer_pid();

    let start = Instant::now();
    let duration = Duration::from_secs(20);
    let mut memory = Vec::new();
    let mut last_frames = 0;
    while start.elapsed() < duration {
        std::thread::sleep(Duration::from_secs(2));
        let s = stats(&window);
        let frames = s["frames"].as_u64().unwrap();
        assert!(
            frames > last_frames,
            "no frame arrived in 2 s at {:?}: {s}",
            start.elapsed()
        );
        last_frames = frames;
        memory.push(tree_rss_kib(pid) / 1024);
    }
    keep_screenshot(&window, "live_plot.png");
    stop.store(true, Ordering::Relaxed);
    let sent = sender.join().unwrap();
    assert!(sent.error.is_none(), "{:?}", sent.error);
    let elapsed = start.elapsed().as_secs_f64();

    // Stop the page sending and let its last control messages arrive, so that both sides have
    // counted the same ones. Then close the channel to end the receiver.
    window.eval("clearInterval(timer)").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let s = stats(&window);
    channel.close();
    let controls = receiver.join().unwrap();

    let frames = s["frames"].as_u64().unwrap();
    let wave_mib = (frames * WAVE_LEN as u64 * 4) as f64 / (1024.0 * 1024.0);
    let spec_mib =
        (s["specs"].as_u64().unwrap() * (BINS * COLUMNS) as u64 * 4) as f64 / (1024.0 * 1024.0);
    let mut latencies: Vec<Duration> = controls
        .reports
        .iter()
        .filter_map(|&(frame, at)| Some(at - *sent.times.get(frame as usize)?))
        .collect();
    latencies.sort();
    let pct = |p: usize| latencies[latencies.len() * p / 100];
    eprintln!(
        "{} updates sent at {rate}/s; page got {frames} waveforms and {} spectrograms \
         ({:.1} MiB/s), drew {} times, longest gap {:.0} ms; slowest send {:?}; \
         {} control messages; frame to control report latency median {:?}, p95 {:?}; \
         viewer and WebKit memory every 2 s in MiB: {memory:?}",
        sent.updates,
        s["specs"],
        (wave_mib + spec_mib) / elapsed,
        s["drawn"],
        s["maxGapMs"].as_f64().unwrap(),
        sent.slowest,
        controls.count,
        pct(50),
        pct(95),
    );

    assert_eq!(s["disorder"], 0, "waveforms arrived out of order");
    assert!(
        controls.out_of_order.is_empty(),
        "control messages out of order (expected, got): {:?}",
        &controls.out_of_order[..controls.out_of_order.len().min(20)]
    );
    assert_eq!(s["sendErrors"], 0, "the viewer refused control messages");
    assert_eq!(controls.count, s["sent"].as_u64().unwrap());
    // send_latest replaces frames the page has not taken, so it never waits for the page.
    assert!(
        sent.slowest < Duration::from_millis(500),
        "a send took {:?}",
        sent.slowest
    );
    assert!(
        s["maxGapMs"].as_f64().unwrap() < 1000.0,
        "the page went {} ms without a frame",
        s["maxGapMs"]
    );
    // Most frames reach the page; a busy machine may skip some.
    assert!(
        frames * 2 > sent.updates,
        "{frames} of {} arrived",
        sent.updates
    );
    // After the first samples, memory stays within a bound.
    let settled = memory[2];
    let peak = *memory[2..].iter().max().unwrap();
    assert!(
        peak < settled + 64,
        "memory grew from {settled} MiB to {peak} MiB"
    );
}

/// Stream until the window closes, and check that both threads end soon after.
fn closes_mid_stream(close: impl FnOnce(&mut Window)) {
    let mut window = open();
    let channel = window.channel().unwrap().clone();
    let stop = Arc::new(AtomicBool::new(false));
    let sender = stream(channel.clone(), 60, stop.clone());
    let receiver = receive(channel.clone());
    window
        .wait_for("window.stats.frames > 30 && window.stats.sent > 30", WAIT)
        .unwrap();

    let closed_at = Instant::now();
    close(&mut window);
    let sent = sender.join().unwrap();
    let controls = receiver.join().unwrap();
    let ended = closed_at.elapsed();
    eprintln!(
        "both threads ended {ended:?} after the close; {} updates and {} control messages before it",
        sent.updates, controls.count
    );
    assert!(
        matches!(sent.error, Some(ChannelError::Closed(_))),
        "{:?}",
        sent.error
    );
    assert!(
        controls.out_of_order.is_empty(),
        "{:?}",
        controls.out_of_order
    );
    assert!(ended < Duration::from_secs(10), "took {ended:?} to notice");
    assert!(channel.is_closed());
    assert!(matches!(channel.send(&1), Err(ChannelError::Closed(_))));
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn the_page_closing_the_window_mid_stream_ends_both_directions() {
    closes_mid_stream(|window| {
        let _ = window.eval("window.close()");
        let status = window.wait_exit(WAIT).unwrap();
        assert!(
            matches!(status.reason, html_view::ViewerExitReason::ClosedByUser),
            "{status:?}"
        );
    });
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn rust_ending_the_viewer_mid_stream_ends_both_directions() {
    // `ViewerHandle::terminate` ends the viewer process the same way.
    closes_mid_stream(|window| {
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &window.viewer_pid().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
    });
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn rust_closing_the_channel_mid_stream_tells_the_page() {
    let mut window = open();
    let channel = window.channel().unwrap().clone();
    let stop = Arc::new(AtomicBool::new(false));
    let sender = stream(channel.clone(), 60, stop.clone());
    let receiver = receive(channel.clone());
    window.wait_for("window.stats.frames > 30", WAIT).unwrap();

    channel.close();
    let sent = sender.join().unwrap();
    assert!(matches!(sent.error, Some(ChannelError::Closed(_))));
    receiver.join().unwrap();
    // The page learns that Rust has gone and stops sending; the window stays usable.
    window.wait_for("window.stats.closed", WAIT).unwrap();
    assert_eq!(window.eval("return 1 + 1").unwrap(), 2);
    let _ = window.eval("window.close()");
    window.wait_exit(WAIT).unwrap();
}
