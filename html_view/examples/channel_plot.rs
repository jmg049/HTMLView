//! Rust streams a moving sine wave to a plot in the page.
//!
//! Rust computes 512 points about 60 times a second and sends them with
//! [`Channel::send_latest`](html_view::Channel::send_latest), so if the page falls behind it
//! skips to the newest wave instead of building a backlog. The page draws each wave on a
//! canvas. The example ends when the window closes.
//!
//! Run with `cargo run --example channel_plot`.

use html_view::{ChannelError, ViewerOptions, ViewerResult};
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

const POINTS: usize = 512;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ViewerResult::NonBlocking(handle) = ViewerOptions::new()
        .title("Channel: live plot")
        .size(820, 400)
        .channel()
        .non_blocking()
        .show_html(include_str!("channel_plot.html"))?
    else {
        return Err("non_blocking() returns a handle".into());
    };
    let channel = handle
        .channel()
        .ok_or("the viewer was opened with a channel")?;

    let start = Instant::now();
    let mut wave = vec![0.0f32; POINTS];
    loop {
        // Three cycles across the plot, moving right at half a cycle per second.
        let t = start.elapsed().as_secs_f32();
        for (i, y) in wave.iter_mut().enumerate() {
            let x = i as f32 / (POINTS - 1) as f32;
            *y = (TAU * (3.0 * x - 0.5 * t)).sin();
        }
        match channel.send_latest("wave", &wave) {
            Ok(()) => {}
            Err(ChannelError::Closed(_)) => break,
            Err(e) => return Err(e.into()),
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    println!("window closed");
    handle.wait()?;
    Ok(())
}
