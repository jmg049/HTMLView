//! Tests that open a real viewer window under Xvfb.
//!
//! They need Xvfb, WebKitWebDriver and a built viewer:
//! `cargo build -p html_view_app && cargo test -p html_view_harness -- --ignored`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code

use html_view::ViewerOptions;
use html_view_harness::Window;
use html_view_shared::{ViewerContent, ViewerExitReason};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

const NEEDS: &str = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`";

/// Serve `body` as HTML on a local port, for as many requests as arrive.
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
fn clicks_types_and_reads_back() {
    let window = Window::open(ViewerOptions::inline_html(
        r#"<input id="name"><button id="go" onclick="document.getElementById('out').textContent = 'Hello ' + document.getElementById('name').value">Go</button><p id="out"></p>"#,
    ))
    .expect(NEEDS);
    window.type_text("#name", "Ada").unwrap();
    window.click("#go").unwrap();
    assert_eq!(window.text("#out").unwrap(), "Hello Ada");
    assert_eq!(window.eval("return 1 + 2").unwrap(), 3);
    let png = window.screenshot().unwrap();
    assert_eq!(&png[1..4], b"PNG");
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn refresh_replaces_the_content() {
    let mut window = Window::open(ViewerOptions::inline_html("<p id='v'>one</p>")).expect(NEEDS);
    let reply = window
        .refresh(ViewerContent::InlineHtml {
            html: "<p id='v'>two</p>".into(),
            base_dir: None,
        })
        .unwrap();
    assert!(reply.success, "{reply:?}");
    window
        .wait_for(
            "document.getElementById('v')?.textContent === 'two'",
            Duration::from_secs(10),
        )
        .unwrap();
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn web_addresses_are_blocked_by_default() {
    let target = serve("<p id='away'>away</p>");
    let window = Window::open(ViewerOptions::inline_html(format!(
        "<a id='link' href='{target}'>go</a>"
    )))
    .expect(NEEDS);
    window.click("#link").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert!(window.url().unwrap().starts_with("data:"));
    assert_eq!(window.text("#link").unwrap(), "go");
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn allowed_navigation_reaches_the_address() {
    let target = serve("<p id='away'>away</p>");
    let options = ViewerOptions::new()
        .allowed_domains(vec!["127.0.0.1".into()])
        .content(ViewerContent::InlineHtml {
            html: format!("<a id='link' href='{target}'>go</a>"),
            base_dir: None,
        })
        .build();
    let window = Window::open(options).expect(NEEDS);
    window.click("#link").unwrap();
    window
        .wait_for(
            "document.getElementById('away') !== null",
            Duration::from_secs(10),
        )
        .unwrap();
    assert_eq!(window.url().unwrap(), target);
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn relative_file_is_found_in_the_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("page.html"), "<p id='p'>from file</p>").unwrap();
    let options = ViewerOptions::new()
        .working_dir(dir.path().to_path_buf())
        .content(ViewerContent::LocalFile {
            path: "page.html".into(),
        })
        .build();
    let window = Window::open(options).expect(NEEDS);
    assert_eq!(window.text("#p").unwrap(), "from file");
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn inline_html_loads_assets_from_base_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("style.css"), "h1 { color: rgb(1, 2, 3); }").unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../logo.png"),
        dir.path().join("logo.png"),
    )
    .unwrap();
    let options = ViewerOptions::new()
        .content(ViewerContent::InlineHtml {
            html: r#"<html><head><link rel="stylesheet" href="style.css"></head>
                     <body><h1>Styled</h1><img id="logo" src="logo.png"></body></html>"#
                .into(),
            base_dir: Some(dir.path().to_path_buf()),
        })
        .build();
    let window = Window::open(options).expect(NEEDS);
    window
        .wait_for(
            "document.getElementById('logo').complete",
            Duration::from_secs(10),
        )
        .unwrap();
    let color = window
        .eval("return getComputedStyle(document.querySelector('h1')).color")
        .unwrap();
    assert_eq!(color, "rgb(1, 2, 3)");
    let width = window
        .eval("return document.getElementById('logo').naturalWidth")
        .unwrap();
    assert!(width.as_u64().unwrap() > 0, "logo did not load");
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn timeout_closes_the_window_and_reports_it() {
    let options = ViewerOptions::new()
        .timeout(2)
        .content(ViewerContent::InlineHtml {
            html: "<p>bye</p>".into(),
            base_dir: None,
        })
        .build();
    let mut window = Window::open(options).expect(NEEDS);
    let status = window.wait_exit(Duration::from_secs(30)).unwrap();
    assert!(
        matches!(status.reason, ViewerExitReason::TimedOut),
        "{status:?}"
    );
}

/// Options that show `html` with the custom toolbar.
fn with_toolbar(html: &str) -> ViewerOptions {
    let mut options = ViewerOptions::inline_html(html);
    options.window.toolbar.show = true;
    options
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn toolbar_close_button_closes_the_window() {
    let mut window = Window::open(with_toolbar("<p>page</p>")).expect(NEEDS);
    // The window can close before WebDriver answers the click, so its reply is not checked.
    let _ = window.click("[data-html-view-action='close']");
    let status = window.wait_exit(Duration::from_secs(10)).unwrap();
    assert!(
        matches!(status.reason, ViewerExitReason::ClosedByUser),
        "{status:?}"
    );
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn toolbar_buttons_reach_the_viewer() {
    let mut window = Window::open(with_toolbar("<p>page</p>")).expect(NEEDS);
    for action in ["maximize", "minimize"] {
        window
            .click(&format!("[data-html-view-action='{action}']"))
            .unwrap();
    }
    // Each button reports whether the viewer carried out its action.
    window
        .wait_for(
            "document.querySelector(\"[data-html-view-action='minimize']\").dataset.result === 'ok' && \
             document.querySelector(\"[data-html-view-action='maximize']\").dataset.result === 'ok'",
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(window.wait_exit(Duration::from_millis(500)).is_err());
}

#[test]
#[ignore = "needs Xvfb, WebKitWebDriver and `cargo build -p html_view_app`"]
fn devtools_option_reaches_the_webview() {
    for enabled in [false, true] {
        let mut options = ViewerOptions::inline_html("<p>devtools</p>");
        options.behaviour.enable_devtools = enabled;
        let window = Window::open(options).expect(NEEDS);
        let settings = window.settings().unwrap();
        assert_eq!(settings["devtools"], enabled, "{settings}");
        if cfg!(target_os = "linux") {
            assert_eq!(settings["source"], "webkit", "{settings}");
        }
    }
}
