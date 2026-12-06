//! The message channel through the library's own launcher, in a real window.
//!
//! Needs a display and a built viewer:
//! `cargo build -p html_view_app && HTML_VIEW_APP_PATH=target/debug/html_view_app \
//!  xvfb-run -a cargo test -p html_view --test channel_lifecycle -- --ignored`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code

use html_view::{ChannelError, ChannelOptions, ViewerExitReason, ViewerOptions};
use std::time::Duration;

#[test]
#[ignore = "needs a display and a built html_view_app"]
fn channel_carries_messages_until_the_window_closes() {
    let mut options = ViewerOptions::inline_html(
        "<script>htmlview.onMessage(m => htmlview.send(m * 2));</script>",
    );
    options.environment.timeout_seconds = Some(5);
    let (handle, channel) = html_view::open_with_channel(options, ChannelOptions::new()).unwrap();
    channel.send(&21).unwrap();
    assert_eq!(channel.recv_timeout(Duration::from_secs(30)).unwrap(), 42);
    // The timeout closes the window, which closes the channel.
    assert!(matches!(
        channel.recv_timeout(Duration::from_secs(30)),
        Err(ChannelError::Closed(_))
    ));
    assert!(matches!(channel.send(&1), Err(ChannelError::Closed(_))));
    let status = handle.wait().unwrap();
    assert!(
        matches!(status.reason, ViewerExitReason::TimedOut),
        "{status:?}"
    );
}

#[test]
#[ignore = "needs a display and a built html_view_app"]
fn builder_channel_opens_non_blocking() {
    let result = ViewerOptions::new()
        .timeout(3)
        .channel()
        .show_html("<script>htmlview.send('up');</script>")
        .unwrap();
    let html_view::ViewerResult::NonBlocking(handle) = result else {
        panic!("channel() must open in non-blocking mode");
    };
    let channel = handle.channel().unwrap();
    assert_eq!(channel.recv_timeout(Duration::from_secs(30)).unwrap(), "up");
    handle.wait().unwrap();
}
