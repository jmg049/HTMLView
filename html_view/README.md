# html_view

The library component of the ``html_view`` suite of crates.
Allows the user to open up the viewer from within their application.

## Quick Start

Render inline HTML with a single call:

```rust
use html_view;

fn main() -> Result<(), html_view::ViewerError> {
    html_view::show("<h1>Hello, World!</h1>")?;
    Ok(())
}
```

## Core Features

* Minimal, single-function API
* Supports inline HTML, local files, application directories, and URLs
* Blocking or non-blocking execution modes
* Secure defaults with explicit opt-in for remote content
* Cross-platform native rendering
* Runtime configuration for window behaviour and lifecycle

## Installation

At runtime, `html_view` requires the viewer application binary.

Install it once:

```bash
cargo install html_view_app
```

This installs the viewer into `~/.cargo/bin`.

### Optional: Command-Line Tool

If you want to use the viewer without writing Rust code:

```bash
cargo install html_view_cli
```

## Usage Patterns

### Inline HTML

```rust
html_view::show("<h1>Hello!</h1><p>Simple HTML display</p>")?;
```

### Configurable Window

```rust
use html_view::ViewerOptions;

let mut options = ViewerOptions::inline_html("<h1>Custom Window</h1>");
options.window.width = Some(800);
options.window.height = Some(600);
options.window.title = Some("My App".to_string());

html_view::open(options)?;
```

### Non-blocking Execution

```rust
use html_view::{ViewerOptions, ViewerWaitMode, ViewerResult};

let mut options = ViewerOptions::inline_html("<h1>Non-blocking</h1>");
options.wait = ViewerWaitMode::NonBlocking;

match html_view::open(options)? {
    ViewerResult::NonBlocking(mut handle) => {
        // Do other work here
        let status = handle.wait()?;
        println!("Viewer closed: {:?}", status.reason);
    }
    ViewerResult::Blocking(_) => {}
}
```

### Files, Directories, and URLs

```rust
ViewerOptions::local_file("index.html".into());
ViewerOptions::app_dir("./dist".into());
ViewerOptions::remote_url("https://example.com".parse()?);
```

Remote URLs require explicit permission, see Security below.

### Time-Limited Display

```rust
let mut options = ViewerOptions::inline_html("<h1>Auto-close</h1>");
options.environment.timeout_seconds = Some(5);

html_view::open(options)?;
```

### Messages Between Rust and the Page

Open the window with a channel to send data to the page without reloading it, and to get messages back:

```rust
use html_view::{ChannelOptions, ViewerOptions};

let page = r#"
  <input id="gain" type="range">
  <script>
    gain.oninput = () => htmlview.send({ gain: Number(gain.value) });
    htmlview.onArray((name, samples) => { /* draw samples, a Float32Array */ });
  </script>"#;
let (handle, channel) =
    html_view::open_with_channel(ViewerOptions::inline_html(page), ChannelOptions::new())?;

channel.send_latest("wave", &[0.0f32, 0.5, 1.0])?;
for message in channel.iter() {
    println!("gain = {}", message["gain"]);
}
// The loop ends when the window closes.
```

In the page, `window.htmlview` has:

* `onMessage(fn)`: `fn(value)` gets each JSON message Rust sends with `channel.send(&value)`.
* `onArray(fn)`: `fn(name, array)` gets each array Rust sends with `send_array` or `send_latest`, as a typed array such as `Float32Array`.
* `send(value)`: sends a JSON value to Rust, which reads it with `recv`, `recv_timeout`, `try_recv` or `iter`.

Messages sent before the page is listening wait until it is, and each message arrives once, in order, even if the page reloads. `send_latest` replaces an array of the same name that the page has not received yet, so a slow page skips frames instead of falling behind. Only content you loaded gets the channel; web pages reached by navigation do not.

The [channel guide](CHANNEL.md) covers opening and closing, what happens when the page falls behind, what is delivered, and security. The `channel_slider` and `channel_plot` examples show it running.

## Security

By default:

* Remote content is disabled
* External navigation is blocked
* Developer tools are disabled
* Only provided content is rendered

To enable remote access:

```rust
let mut options = ViewerOptions::inline_html("<h1>Hello</h1>");
options.behaviour.allow_remote_content = true;
options.behaviour.allow_external_navigation = true;
options.behaviour.allowed_domains = Some(
    vec!["example.com".to_string()]
);
```

This design prevents accidental network access or data leakage.

## License

MIT

## Contributing

Contributions are welcome. See `CONTRIBUTING.md`.

## Acknowledgements

Built using Tauri 2.0.
