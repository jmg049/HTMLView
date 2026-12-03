# The message channel

The channel lets your Rust code and the page in the viewer window talk while the window is open. Rust can send JSON messages and arrays of numbers to the page without reloading it. The page can send JSON messages back. A typical use is a live plot: Rust streams new data many times a second, and controls in the page send settings back to Rust.

## A minimal example

The page shows a slider and a number. Moving the slider sends its value to Rust. Rust doubles it and sends it back to the page.

```rust,no_run
use html_view::{ChannelOptions, ViewerOptions};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let page = r#"
      <input id="slider" type="range" min="0" max="100">
      <p id="answer"></p>
      <script>
        slider.oninput = () => htmlview.send({ value: Number(slider.value) });
        htmlview.onMessage(m => answer.textContent = "Rust says " + m.doubled);
      </script>"#;

    let (handle, channel) =
        html_view::open_with_channel(ViewerOptions::inline_html(page), ChannelOptions::new())?;

    // `iter` waits for each message and ends when the window closes.
    for message in channel.iter() {
        let value = message["value"].as_f64().unwrap_or(0.0);
        channel.send(&json!({ "doubled": value * 2.0 }))?;
    }
    handle.wait()?;
    Ok(())
}
```

The `channel_slider` and `channel_plot` examples in `examples/` are larger versions you can run.

## Opening and closing

Open a window with a channel in one of two ways:

- `html_view::open_with_channel(options, ChannelOptions::new())` returns the window handle and the `Channel`.
- `ViewerOptions::new().channel().show_html(page)` returns a handle. `handle.channel()` gives the `Channel`.

You can start sending at once. Messages wait until the page is ready for them.

`Channel` can be cloned. Clones share one channel, so one thread can send while another receives.

The channel closes when any of these happens:

- The window closes: the user closes it, the page calls `window.close()`, the timeout passes, or you call `handle.terminate()`.
- You call `channel.close()`. The window stays open.
- Every clone of the `Channel` is dropped.
- The viewer does not connect within 60 seconds. This usually means `html_view_app` is a different version from `html_view`.

After the channel closes:

- In Rust, sending returns `ChannelError::Closed`. Receiving first returns the messages that already arrived, then `ChannelError::Closed`. `iter()` ends.
- In the page, `htmlview.closed` becomes `true`, and `htmlview.send` returns a promise that rejects.

## Sending to the page

| Method | What it sends | When the queue is full |
|---|---|---|
| `send(&value)` | a JSON message | waits for room |
| `try_send(&value)` | a JSON message | returns `ChannelError::Full` at once |
| `send_array(name, &data)` | a named array of numbers | waits for room |
| `send_latest(name, &data)` | a named array that replaces an older one | replaces the older one, so it rarely waits |

The page receives JSON messages through `htmlview.onMessage`, and arrays through `htmlview.onArray`. Arrays arrive as typed arrays: `f32` as `Float32Array`, `f64` as `Float64Array`, `i16` as `Int16Array`, and so on.

### Backpressure: when the page falls behind

Each side holds at most 64 MiB of messages that have not been delivered yet. The page asks for the next batch only after it has handled the last one, so a slow page is never flooded. When the queue is full, `send` and `send_array` wait until the page catches up.

For live data, use `send_latest`. If an array with the same name is still waiting for the page, the new array replaces it. A slow page then skips frames and always draws the newest data, instead of falling further and further behind. Each name is replaced separately, so a waveform and a spectrogram can share the channel:

```rust,no_run
use html_view::{ChannelOptions, ViewerOptions};
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let page = r#"<script>
        htmlview.onArray((name, data) => { /* keep data.slice() and draw it */ });
      </script>"#;
    let (_handle, channel) =
        html_view::open_with_channel(ViewerOptions::inline_html(page), ChannelOptions::new())?;

    let waveform = vec![0.0f32; 4096];
    let spectrogram = vec![0.0f32; 513 * 64];
    loop {
        // ... fill in the newest data ...
        channel.send_latest("waveform", &waveform)?;
        channel.send_latest("spectrogram", &spectrogram)?;
        std::thread::sleep(Duration::from_millis(16)); // about 60 updates a second
    }
}
```

When the window closes, `send_latest` returns an error and the `?` ends the program.

## Receiving from the page

The page calls `htmlview.send(value)`. Rust reads the messages with:

- `recv()`: waits for the next message.
- `recv_timeout(duration)`: waits up to `duration`, then returns `ChannelError::Timeout`.
- `try_recv()`: returns `Ok(None)` at once if no message is waiting.
- `iter()`: a loop over messages that ends when the channel closes.

Rust holds up to 1024 messages that you have not read yet. If your code stops reading, `htmlview.send` in the page starts to reject with a "queue full" error.

## What is delivered

From Rust to the page:

- Messages wait until the page registers its first handler with `onMessage` or `onArray`.
- After that, each message reaches the page exactly once, in the order you sent it.
- This still holds when the page reloads, follows a link, or is replaced with `handle.refresh`. A message the old page had not handled yet goes to the new page instead, once the new page registers a handler.

Messages from Rust are dropped only when:

- The page has no handler for that kind of message. For example, it called `onMessage` but never `onArray`, so arrays are dropped.
- `send_latest` replaced an array before the page received it.
- The channel closed before they were delivered.

From the page to Rust:

- The promise from `htmlview.send` resolves once the viewer has accepted the message. An accepted message reaches Rust once, in the order the page sent it, unless the channel closes first.
- If the promise rejects, the message was not delivered.

## In the page

Pages that get the channel have a `window.htmlview` object before their own scripts run:

- `htmlview.onMessage(fn)`: calls `fn(value)` with each JSON message from Rust.
- `htmlview.onArray(fn)`: calls `fn(name, array)` with each array from Rust. The array is only valid during the call. Copy it (for example with `array.slice()`) if you need it later, such as to draw it on the next animation frame.
- `htmlview.send(value)`: sends a JSON value to Rust. Returns a promise.
- `htmlview.closed`: `true` once the Rust side has gone away.

Handlers run one message at a time. A handler that throws an error is logged to the console and does not stop the channel.

## Security

Only pages you gave the viewer get the channel:

- the inline HTML you passed,
- the local file you passed,
- files inside the app directory you passed.

A web page that the window reaches by following a link does not get `window.htmlview`, and the viewer refuses its requests. The one exception is a host you list in `ChannelOptions::allowed_hosts` (or `ViewerOptions::channel_allowed_hosts`). List only hosts you control: any script on those pages can send messages to your Rust code.

The channel is protected by two secret tokens:

- The viewer connects to your program over a local TCP socket on `127.0.0.1`. It must present a random token first. Other connections are refused.
- Requests from the page to the viewer must carry a second random token. The viewer gives that token only to trusted pages, and checks every request.

Treat messages from the page like any other user input: check them before you act on them.
