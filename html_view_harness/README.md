# html_view_harness

Opens a real `html_view_app` window without a desktop, then drives it the way Playwright drives a browser. It can run JavaScript, click, type, read text, take screenshots, send refresh commands and read the viewer's exit status. It is a development and test tool and is not published.

How it works: it starts a private X server (Xvfb), launches the viewer in it with WebKit automation turned on (`TAURI_WEBVIEW_AUTOMATION=true`, `WEBKIT_INSPECTOR_SERVER`), and connects `WebKitWebDriver` to the viewer. Everything it starts is stopped when the window is dropped, when opening the window fails, and on Linux when the process that started it is killed. Before it starts Xvfb, it removes X lock files and sockets in `:90` to `:199` that belong to the current user and whose server is no longer running.

## Needs

- Linux with `Xvfb` and `WebKitWebDriver` (WebKitWebDriver ships with webkit2gtk-4.1).
- A built viewer: `cargo build -p html_view_app`. Set `HTML_VIEW_APP_PATH` to use a different binary.
- The viewer must be built with Tauri 2.12 or newer. With older Tauri, WebDriver starts a session but the viewer never hands it a window. Under automation the viewer prints its Tauri version, and the harness refuses an older build, or one that prints no version, at once and says why. `Cargo.lock` is not committed, so a build with an old Rust toolchain can resolve an older Tauri; run `cargo update -p tauri` and rebuild.
- Set `HTML_VIEW_HARNESS_DISPLAY=:0` to show the window on your own display instead of Xvfb.

## Command line

```sh
cargo build -p html_view_app -p html_view_harness
target/debug/html_view_harness --html page.html --size 800x600 -- \
    type '#name' Ada click '#go' text '#out' eval 'return document.title' screenshot out.png
```

Content options: `--html FILE`, `--inline HTML`, `--file FILE`, `--app-dir DIR`, `--url URL`, plus `--base-dir`, `--working-dir`, `--toolbar` and `--allow-navigation`. Steps after `--` run in order: `eval JS`, `wait JS`, `click CSS`, `type CSS TEXT`, `text CSS`, `url`, `screenshot PATH`, `sleep MS`. Run `html_view_harness --help` for the full list.

## From Rust

```rust,no_run
use html_view::ViewerOptions;
use html_view_harness::Window;

let window = Window::open(ViewerOptions::new().title("Test").build())?;
window.click("button")?;
let title = window.eval("return document.title")?;
window.save_screenshot("window.png")?;
# Ok::<(), html_view_harness::Error>(())
```

## Viewer settings

Under automation the viewer sets `window.__HTML_VIEW_SETTINGS__` on each page, for example `{"devtools": true, "source": "webkit"}`. `Window::settings()` returns it. On Linux the devtools value is read back from WebKit; on other systems it is the value that was asked for.

## Tests

The window tests are ignored by default because they need the tools above:

```sh
cargo build -p html_view_app
cargo test -p html_view_harness -- --ignored
xvfb-run -a cargo test -p html_view --test viewer_lifecycle -- --ignored --test-threads=1
```
