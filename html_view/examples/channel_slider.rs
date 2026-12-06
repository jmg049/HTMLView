//! A slider in the page drives a value in Rust.
//!
//! The page sends `{ "gain": n }` each time the slider moves. Rust prints the value and sends
//! it back, and the page shows what Rust has. When the window closes, Rust prints the last
//! value it received.
//!
//! Run with `cargo run --example channel_slider`.

use html_view::{ViewerOptions, ViewerResult};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ViewerResult::NonBlocking(handle) = ViewerOptions::new()
        .title("Channel: slider")
        .size(600, 300)
        .channel()
        .non_blocking()
        .show_html(include_str!("channel_slider.html"))?
    else {
        return Err("non_blocking() returns a handle".into());
    };
    let channel = handle
        .channel()
        .ok_or("the viewer was opened with a channel")?;

    let mut gain = 0.0;
    // The loop ends when the window closes.
    for message in channel.iter() {
        if let Some(value) = message["gain"].as_f64() {
            gain = value;
            println!("gain = {gain}");
            channel.send(&json!({ "gain": gain }))?;
        }
    }
    println!("window closed; last gain = {gain}");
    handle.wait()?;
    Ok(())
}
