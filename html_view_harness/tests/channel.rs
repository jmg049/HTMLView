//! Tests of the message channel in a real viewer window under Xvfb.
//!
//! They need Xvfb, WebKitWebDriver and a built viewer:
//! `cargo build -p html_view_app && cargo test -p html_view_harness --test channel -- --ignored`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code

use html_view::{ChannelError, ChannelOptions, ViewerOptions};
use html_view_harness::Window;
use html_view_shared::ViewerContent;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

const NEEDS: &str = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`";
const WAIT: Duration = Duration::from_secs(20);

/// Open a window showing `options` with a channel.
fn open(options: ViewerOptions) -> Window {
    Window::open_with_channel(options, ChannelOptions::new()).expect(NEEDS)
}

/// Options that show `content`.
fn showing(content: ViewerContent) -> ViewerOptions {
    ViewerOptions::new().content(content).build()
}

fn inline(html: &str) -> ViewerContent {
    ViewerContent::InlineHtml {
        html: html.into(),
        base_dir: None,
    }
}

/// A page that sends back every JSON message, and reports each array as
/// `{ name, type, length, first }`.
const ECHO: &str = r#"<p id="state">ready</p><script>
  htmlview.onMessage(m => htmlview.send(m));
  htmlview.onArray((name, a) => htmlview.send({ name, type: a.constructor.name, length: a.length, first: a[0] }));
</script>"#;

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn messages_and_arrays_reach_the_page_and_come_back() {
    let window = open(showing(inline(ECHO)));
    let channel = window.channel().unwrap();
    channel.send(&json!({ "hello": [1, 2, 3] })).unwrap();
    assert_eq!(
        channel.recv_timeout(WAIT).unwrap(),
        json!({ "hello": [1, 2, 3] })
    );
    channel.send_array("f32", &[1.5f32, 2.5, 3.5]).unwrap();
    channel.send_array("f64", &[-0.25f64; 10]).unwrap();
    channel.send_array("i16", &[-7i16, 8]).unwrap();
    // A name of odd length moves the data; it must still start on a multiple of 8.
    channel.send_array("abc", &[9u8]).unwrap();
    let got: Vec<Value> = (0..4)
        .map(|_| channel.recv_timeout(WAIT).unwrap())
        .collect();
    assert_eq!(
        got,
        vec![
            json!({ "name": "f32", "type": "Float32Array", "length": 3, "first": 1.5 }),
            json!({ "name": "f64", "type": "Float64Array", "length": 10, "first": -0.25 }),
            json!({ "name": "i16", "type": "Int16Array", "length": 2, "first": -7 }),
            json!({ "name": "abc", "type": "Uint8Array", "length": 1, "first": 9 }),
        ]
    );
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn messages_sent_before_the_page_listens_are_kept() {
    // The page starts listening a second after it loads.
    let page = r#"<script>
      window.got = [];
      setTimeout(() => htmlview.onMessage(m => window.got.push(m)), 1000);
    </script>"#;
    let window = open(showing(inline(page)));
    let channel = window.channel().unwrap();
    for i in 0..5 {
        channel.send(&i).unwrap();
    }
    window.wait_for("window.got.length === 5", WAIT).unwrap();
    assert_eq!(
        window.eval("return window.got").unwrap(),
        json!([0, 1, 2, 3, 4])
    );
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn local_files_and_app_directories_get_the_channel() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("page.html"), ECHO).unwrap();
    std::fs::create_dir(dir.path().join("app")).unwrap();
    std::fs::write(dir.path().join("app/index.html"), ECHO).unwrap();
    let contents = [
        ViewerContent::LocalFile {
            path: dir.path().join("page.html"),
        },
        ViewerContent::AppDir {
            root: dir.path().join("app"),
            entry: None,
        },
        // Inline HTML with a base directory is shown from a file.
        ViewerContent::InlineHtml {
            html: ECHO.into(),
            base_dir: Some(dir.path().to_path_buf()),
        },
    ];
    for content in contents {
        let label = format!("{content:?}");
        let window = open(showing(content));
        let channel = window.channel().unwrap();
        channel.send(&label).unwrap();
        assert_eq!(channel.recv_timeout(WAIT).unwrap(), json!(label));
    }
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn a_refreshed_page_gets_the_messages_still_queued() {
    let mut window = open(showing(inline("<p>no listener</p>")));
    let channel = window.channel().unwrap().clone();
    channel.send(&"for the next page").unwrap();
    let reply = window.refresh(inline(ECHO)).unwrap();
    assert!(reply.success, "{reply:?}");
    assert_eq!(
        channel.recv_timeout(WAIT).unwrap(),
        json!("for the next page")
    );
}

/// Serve `body` as HTML on a local port.
fn serve(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}/")
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn web_pages_reached_by_navigation_do_not_get_the_channel() {
    let target = serve("<p id='away'>away</p>");
    let mut options = showing(inline(&format!(
        "<script>htmlview.onMessage(() => {{}}); window.token = 'kept';</script><a id='link' href='{target}'>go</a>"
    )));
    options.behaviour.allow_external_navigation = true;
    let window = open(options);
    assert_eq!(
        window.eval("return typeof window.htmlview").unwrap(),
        "object"
    );
    window.click("#link").unwrap();
    window
        .wait_for("document.getElementById('away') !== null", WAIT)
        .unwrap();
    assert_eq!(
        window.eval("return typeof window.htmlview").unwrap(),
        "undefined"
    );
    // A request without the token is refused, whatever the page.
    let status = window
        .eval_async(
            "const done = arguments[0]; fetch('htmlview://localhost/channel/recv?t=guess').then(r => done(r.status), e => done(String(e)))",
        )
        .unwrap();
    assert_eq!(status, 403);
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn allowed_hosts_get_the_channel() {
    let target =
        serve("<script>htmlview.onMessage(m => htmlview.send(m));</script><p id='away'>away</p>");
    let mut options = showing(inline(&format!("<a id='link' href='{target}'>go</a>")));
    options.behaviour.allow_external_navigation = true;
    let channel_options = ChannelOptions::new().allowed_hosts(vec!["127.0.0.1".into()]);
    let window = Window::open_with_channel(options, channel_options).expect(NEEDS);
    window.click("#link").unwrap();
    window
        .wait_for("document.getElementById('away') !== null", WAIT)
        .unwrap();
    let channel = window.channel().unwrap();
    channel.send(&"remote").unwrap();
    assert_eq!(channel.recv_timeout(WAIT).unwrap(), json!("remote"));
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn closing_the_window_closes_the_channel() {
    let mut window = open(showing(inline(
        "<script>htmlview.onMessage(() => {}); htmlview.send('hi');</script>",
    )));
    let channel = window.channel().unwrap().clone();
    assert_eq!(channel.recv_timeout(WAIT).unwrap(), json!("hi"));
    let _ = window.eval("window.close()");
    // The page closing the window ends the viewer.
    let status = window.wait_exit(WAIT).unwrap();
    assert!(
        matches!(status.reason, html_view::ViewerExitReason::ClosedByUser),
        "{status:?}"
    );
    drop(window);
    assert!(matches!(
        channel.recv_timeout(WAIT),
        Err(ChannelError::Closed(_))
    ));
    assert!(matches!(channel.send(&1), Err(ChannelError::Closed(_))));
}

/// Resident memory of process `pid` in KiB.
#[cfg(target_os = "linux")]
fn rss_kib(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap()
}

/// CPU time used by process `pid` and its threads, in clock ticks.
#[cfg(target_os = "linux")]
fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    // utime and stime are fields 14 and 15; this slice starts at field 3.
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
#[cfg(target_os = "linux")]
fn a_page_that_never_reads_cannot_grow_memory_without_bound() {
    let window = open(showing(inline("<p>never listens</p>")));
    let channel = window.channel().unwrap();
    let pid = window.viewer_pid();
    let before = rss_kib(pid);
    // A sender that never stops: 1 MiB arrays, every one to be delivered.
    let sender = channel.clone();
    std::thread::spawn(move || {
        let chunk = vec![0.5f32; 256 * 1024];
        while sender.send_array("all", &chunk).is_ok() {}
    });
    // Once the viewer's queue and the socket are full, the library's queue fills too.
    // The probe is larger than the room the 1 MiB arrays can leave.
    let probe = "x".repeat(2 * 1024 * 1024);
    let start = Instant::now();
    let sent = loop {
        match channel.try_send(&probe) {
            Ok(()) => std::thread::sleep(Duration::from_millis(50)),
            Err(ChannelError::Full) => break start.elapsed(),
            Err(e) => panic!("{e}"),
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "the queue never filled"
        );
    };
    std::thread::sleep(Duration::from_secs(1));
    let grown_mib = rss_kib(pid).saturating_sub(before) / 1024;
    eprintln!("queue full after {sent:?}; viewer memory grew by {grown_mib} MiB");
    // The viewer holds at most 64 MiB of messages, plus copies made while handling them.
    assert!(grown_mib < 400, "viewer grew by {grown_mib} MiB");
    channel.close();
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
#[cfg(target_os = "linux")]
fn an_idle_channel_uses_no_cpu() {
    let window = open(showing(inline(ECHO)));
    let channel = window.channel().unwrap();
    channel.send(&"warm up").unwrap();
    channel.recv_timeout(WAIT).unwrap();
    let pid = window.viewer_pid();
    let before = cpu_ticks(pid);
    std::thread::sleep(Duration::from_secs(3));
    let used = cpu_ticks(pid) - before;
    eprintln!("viewer used {used} ticks in 3 s while idle");
    // A clock tick is usually 10 ms; polling in a loop would use far more.
    assert!(used < 50, "viewer used {used} ticks while idle");
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn round_trip_latency_and_throughput() {
    let page = r#"<script>
      htmlview.onMessage(m => htmlview.send(m));
      let frames = 0, bytes = 0;
      htmlview.onArray((name, a) => {
        frames += 1; bytes += a.byteLength;
        if (name === 'last') htmlview.send({ frames, bytes });
      });
    </script>"#;
    let window = open(showing(inline(page)));
    let channel = window.channel().unwrap();

    let rounds = 200;
    let mut times = Vec::with_capacity(rounds);
    for i in 0..rounds {
        let start = Instant::now();
        channel.send(&i).unwrap();
        assert_eq!(channel.recv_timeout(WAIT).unwrap(), json!(i));
        times.push(start.elapsed());
    }
    times.sort();
    let median = times[rounds / 2];
    let p95 = times[rounds * 95 / 100];

    let frame = vec![0.25f32; 4096];
    let count = 2000;
    let start = Instant::now();
    for _ in 0..count - 1 {
        channel.send_array("wave", &frame).unwrap();
    }
    channel.send_array("last", &frame).unwrap();
    let report = channel.recv_timeout(Duration::from_secs(120)).unwrap();
    let elapsed = start.elapsed().as_secs_f64();
    assert_eq!(report["frames"], count);
    let mib = report["bytes"].as_f64().unwrap() / (1024.0 * 1024.0);
    eprintln!(
        "round trip: median {median:?}, p95 {p95:?}; \
         {count} arrays of 4096 f32 in {elapsed:.2} s = {:.0} arrays/s, {:.1} MiB/s",
        count as f64 / elapsed,
        mib / elapsed
    );
}

/// Where `SCREENSHOT_DIR` is set, screenshots are saved there to look at.
fn keep_screenshot(window: &Window, name: &str) -> Vec<u8> {
    let png = window.screenshot().unwrap();
    if let Some(dir) = std::env::var_os("SCREENSHOT_DIR") {
        std::fs::write(std::path::Path::new(&dir).join(name), &png).unwrap();
    }
    png
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn slider_example_drives_a_value_in_rust() {
    let page = include_str!("../../html_view/examples/channel_slider.html");
    let window = open(showing(inline(page)));
    let channel = window.channel().unwrap().clone();
    // Rust's side of the example: answer each value.
    let rust = std::thread::spawn(move || {
        let mut gain = None;
        for message in channel.iter() {
            gain = message["gain"].as_f64();
            channel.send(&json!({ "gain": gain })).unwrap();
            if gain == Some(52.0) {
                break;
            }
        }
        gain
    });
    // Clicking the middle of the slider sets 50; two presses of the right arrow add 2.
    window.click("#gain").unwrap();
    window.type_text("#gain", "\u{E014}\u{E014}").unwrap();
    assert_eq!(rust.join().unwrap(), Some(52.0));
    window
        .wait_for(
            "document.getElementById('reply').textContent === 'Rust has: 52'",
            WAIT,
        )
        .unwrap();
    assert_eq!(window.text("#sent").unwrap(), "Slider: 52");
    // Give WebKit time to repaint before the screenshot.
    std::thread::sleep(Duration::from_millis(500));
    keep_screenshot(&window, "channel_slider.png");
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn plot_example_shows_a_moving_wave() {
    let page = include_str!("../../html_view/examples/channel_plot.html");
    let mut options = showing(inline(page));
    options.window.width = Some(820);
    options.window.height = Some(400);
    let window = open(options);
    let channel = window.channel().unwrap().clone();
    // Rust's side of the example: stream the wave until the channel closes.
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut wave = vec![0.0f32; 512];
        loop {
            let t = start.elapsed().as_secs_f32();
            for (i, y) in wave.iter_mut().enumerate() {
                let x = i as f32 / 511.0;
                *y = (std::f32::consts::TAU * (3.0 * x - 0.5 * t)).sin();
            }
            if channel.send_latest("wave", &wave).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    });
    window.wait_for("window.framesReceived > 5", WAIT).unwrap();
    let first = keep_screenshot(&window, "channel_plot_1.png");
    let frames_then = window.eval("return window.framesReceived").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let second = keep_screenshot(&window, "channel_plot_2.png");
    let frames_now = window.eval("return window.framesReceived").unwrap();
    assert!(
        frames_now.as_u64() > frames_then.as_u64(),
        "{frames_then} then {frames_now}"
    );
    assert_ne!(first, second, "the plot did not change");
}

/// A page that appends every message to a log in `sessionStorage`, which outlives the page
/// across reloads and navigation, and links to the other page of the pair.
fn logging_page(other: &str) -> String {
    format!(
        r#"<a id="other" href="{other}">other</a><script>
  const log = JSON.parse(sessionStorage.log || "[]");
  window.logged = () => log.length;
  htmlview.onMessage(n => {{
    log.push(n);
    sessionStorage.log = JSON.stringify(log);
  }});
</script>"#
    )
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn no_message_is_lost_or_repeated_while_the_page_reloads_and_navigates() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), logging_page("other.html")).unwrap();
    std::fs::write(dir.path().join("other.html"), logging_page("index.html")).unwrap();
    let app = ViewerContent::AppDir {
        root: dir.path().to_path_buf(),
        entry: None,
    };
    let mut window = open(showing(app.clone()));
    window
        .wait_for("typeof window.logged === 'function'", WAIT)
        .unwrap();
    let channel = window.channel().unwrap().clone();

    // About eight seconds of messages.
    let count: u64 = 10_000;
    let sender = std::thread::spawn(move || {
        for n in 0..count {
            channel.send(&n).unwrap();
            // Bursts make batches of several messages.
            if n % 10 == 9 {
                std::thread::sleep(Duration::from_millis(8));
            }
        }
    });

    // Leave the page in every way the viewer allows, over and over, while messages flow.
    let mut round = 0;
    while !sender.is_finished() {
        let _ = match round % 3 {
            0 => window.eval("setTimeout(() => location.reload(), 0)"),
            1 => window.eval("setTimeout(() => document.getElementById('other').click(), 0)"),
            _ => window.refresh(app.clone()).map(|_| Value::Null),
        };
        round += 1;
        std::thread::sleep(Duration::from_millis(40 + (round % 5) * 20));
    }
    sender.join().unwrap();

    window
        .wait_for(
            &format!("window.logged && window.logged() >= {count}"),
            WAIT,
        )
        .unwrap_or_else(|e| {
            let got = window
                .eval("return JSON.parse(sessionStorage.log || '[]')")
                .unwrap();
            panic!("{e}; {}", describe_gaps(&got, count));
        });
    // Give a repeated message time to arrive.
    std::thread::sleep(Duration::from_millis(500));
    let got = window
        .eval("return JSON.parse(sessionStorage.log)")
        .unwrap();
    let expected: Vec<u64> = (0..count).collect();
    assert!(
        got == json!(expected),
        "after {round} page changes: {}",
        describe_gaps(&got, count)
    );
    eprintln!("{count} messages arrived exactly once, in order, across {round} page changes");
}

/// Which numbers in `got` are missing, repeated or out of order.
fn describe_gaps(got: &Value, count: u64) -> String {
    let got: Vec<u64> = got
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    let mut seen = vec![0u32; count as usize];
    for &n in &got {
        seen[n as usize] += 1;
    }
    let missing: Vec<u64> = (0..count).filter(|&n| seen[n as usize] == 0).collect();
    let repeated: Vec<u64> = (0..count).filter(|&n| seen[n as usize] > 1).collect();
    let out_of_order = got.windows(2).filter(|w| w[1] <= w[0]).count();
    format!(
        "{} received; {} missing {:?}; {} repeated {:?}; {out_of_order} out of order",
        got.len(),
        missing.len(),
        &missing[..missing.len().min(40)],
        repeated.len(),
        &repeated[..repeated.len().min(40)],
    )
}
