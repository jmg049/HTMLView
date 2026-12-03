//! Drives a real `html_view_app` window without a desktop.
//!
//! [`Window::open`] starts a private X server (Xvfb), launches the viewer binary in it with
//! WebKit automation turned on, and connects `WebKitWebDriver` to it. The returned [`Window`]
//! runs JavaScript, clicks, types, reads text, saves screenshots, sends refresh commands and
//! reads the viewer's exit status. [`Window::open_with_channel`] also opens the message
//! channel, available from [`Window::channel`]. Everything it started is stopped when the [`Window`] drops.
//!
//! Needs, on Linux: `Xvfb`, `WebKitWebDriver` (ships with webkit2gtk-4.1) and a built viewer
//! (`cargo build -p html_view_app`). Set `HTML_VIEW_APP_PATH` to use another viewer binary, or
//! `HTML_VIEW_HARNESS_DISPLAY` (for example `:0`) to show the window on an existing display
//! instead of Xvfb.
//!
//! ```no_run
//! use html_view::{Channel, ChannelOptions, ViewerOptions};
//! use html_view_harness::Window;
//!
//! let window = Window::open(ViewerOptions::inline_html("<button onclick=\"this.textContent='ok'\">go</button>"))?;
//! window.click("button")?;
//! assert_eq!(window.text("button")?, "ok");
//! window.save_screenshot("window.png")?;
//! # Ok::<(), html_view_harness::Error>(())
//! ```

use base64::Engine as _;
use html_view::{Channel, ChannelOptions, ViewerOptions};
use html_view_shared::{
    ViewerCommand, ViewerCommandResponse, ViewerContent, ViewerExitStatus, ViewerRequest,
};
use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// WebDriver's key for an element reference.
const ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";

/// How long to wait for the window to start and its content to load.
const START_TIMEOUT: Duration = Duration::from_secs(60);

/// How many times to start the viewer when its inspector port is taken.
const LAUNCH_ATTEMPTS: u32 = 3;

/// What WebKit prints when the viewer cannot listen on its inspector port.
const INSPECTOR_FAILED: &str = "Failed to start remote inspector server";

/// How long one WebDriver request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the viewer has to print its Tauri version after it starts.
const VERSION_TIMEOUT: Duration = Duration::from_secs(20);

/// Size of the private X screen.
const SCREEN: &str = "1920x1080x24";

/// Display numbers the harness uses for its X servers.
const DISPLAYS: std::ops::Range<u32> = 90..200;

/// Start of the line the viewer prints under automation, followed by its Tauri version.
const TAURI_PREFIX: &str = "html_view_app: tauri ";

/// The oldest Tauri whose WebKit automation works: with older versions (2.10, 2.11) WebDriver
/// starts a session but the viewer never hands it a window, so `POST /session` never returns.
const MIN_TAURI: (u64, u64) = (2, 12);

/// Errors from the harness.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A program the harness needs is not installed.
    #[error("`{0}` was not found on PATH; install it to use the harness")]
    MissingTool(&'static str),
    /// The viewer binary does not exist.
    #[error(
        "viewer binary not found at {0}; run `cargo build -p html_view_app` or set HTML_VIEW_APP_PATH"
    )]
    AppNotBuilt(PathBuf),
    /// The viewer exited before the harness could connect to it.
    #[error("the viewer exited early ({status}); its output:\n{log}")]
    AppExited {
        /// The process exit status.
        status: String,
        /// The viewer's stdout and stderr.
        log: String,
    },
    /// No X display could be started.
    #[error("could not start Xvfb: {0}")]
    Display(String),
    /// WebDriver reported an error, or could not be reached.
    #[error("WebDriver: {0}")]
    WebDriver(String),
    /// The viewer cannot be driven by WebDriver.
    #[error("the viewer cannot be automated: {0}")]
    ViewerUnsupported(String),
    /// Another program took the viewer's inspector port.
    #[error("the viewer could not listen for WebDriver: {0}")]
    PortTaken(String),
    /// WebDriver could not open a session with the viewer.
    #[error("no WebDriver session: {0}")]
    NoSession(String),
    /// A wait ran out of time.
    #[error("timed out after {0:?} waiting for {1}")]
    Timeout(Duration, String),
    /// File or process I/O failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// JSON could not be written or read.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Result type of the harness.
pub type Result<T> = std::result::Result<T, Error>;

/// A viewer window under automation. See the [crate docs](crate).
pub struct Window {
    // Fields drop in this order: the viewer and WebDriver stop before their X server.
    app: Process,
    driver: Process,
    _xvfb: Option<Xvfb>,
    agent: ureq::Agent,
    base: String,
    dir: PathBuf,
    result_path: PathBuf,
    command_path: PathBuf,
    /// The page the viewer writes when HTML loads local files; see `html_view_app`.
    page_path: PathBuf,
    seq: u64,
    channel: Option<Channel>,
}

impl Window {
    /// Open a viewer window showing `options`, and wait until its content has loaded.
    ///
    /// `options.wait` is ignored: the window stays open until the [`Window`] drops, the page
    /// closes it, or `options.environment.timeout_seconds` passes.
    pub fn open(options: ViewerOptions) -> Result<Self> {
        Self::launch(options, None)
    }

    /// Open a viewer window as [`open`](Self::open) does, with a message channel to the page.
    pub fn open_with_channel(options: ViewerOptions, channel: ChannelOptions) -> Result<Self> {
        Self::launch(options, Some(channel))
    }

    /// Open the window, starting again with new ports if another program took the viewer's
    /// inspector port between the harness choosing it and the viewer binding it.
    fn launch(options: ViewerOptions, channel: Option<ChannelOptions>) -> Result<Self> {
        let mut attempt = 1;
        loop {
            match Self::launch_once(options.clone(), channel.clone()) {
                Err(Error::PortTaken(_)) if attempt < LAUNCH_ATTEMPTS => attempt += 1,
                result => return result,
            }
        }
    }

    fn launch_once(options: ViewerOptions, channel: Option<ChannelOptions>) -> Result<Self> {
        let app_path = app_binary()?;
        let driver_path = find_tool("WebKitWebDriver")?;

        let (xvfb, display) = match std::env::var("HTML_VIEW_HARNESS_DISPLAY") {
            Ok(display) => (None, display),
            Err(_) => {
                let (child, display) = start_xvfb()?;
                (Some(child), display)
            }
        };

        let dir = std::env::temp_dir().join(format!("html_view_harness_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        let channel = match channel {
            Some(settings) => Some(Channel::listen(&settings)?),
            None => None,
        };
        let config_path = dir.join("config.json");
        let result_path = dir.join("result.json");
        let command_path = dir.join("commands.json");
        let request = ViewerRequest {
            id: uuid::Uuid::new_v4(),
            content: options.content,
            window: options.window,
            behaviour: options.behaviour,
            environment: options.environment,
            dialog: options.dialog,
            command_path: Some(command_path.clone()),
            channel: channel.as_ref().map(|(_, endpoint)| endpoint.clone()),
        };
        fs::write(&config_path, serde_json::to_vec_pretty(&request)?)?;
        let page_path = std::env::temp_dir().join(format!("html_view_page_{}.html", request.id));

        let inspector_port = free_port()?;
        let log = fs::File::create(dir.join("viewer.log"))?;
        let app = Process(
            dies_with_this_thread(Command::new(&app_path), Signal::Kill)
                .arg("--config-path")
                .arg(&config_path)
                .arg("--result-path")
                .arg(&result_path)
                .env("DISPLAY", &display)
                .env("GDK_BACKEND", "x11")
                .env_remove("WAYLAND_DISPLAY")
                .env("TAURI_WEBVIEW_AUTOMATION", "true")
                .env(
                    "WEBKIT_INSPECTOR_SERVER",
                    format!("127.0.0.1:{inspector_port}"),
                )
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()?,
        );

        let driver_port = free_port()?;
        let driver = Process(
            dies_with_this_thread(Command::new(driver_path), Signal::Kill)
                .arg(format!("--port={driver_port}"))
                .arg(format!("--target=127.0.0.1:{inspector_port}"))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build()
            .into();

        let mut window = Window {
            _xvfb: xvfb,
            app,
            driver,
            agent,
            base: format!("http://127.0.0.1:{driver_port}"),
            dir,
            result_path,
            command_path,
            page_path,
            seq: 0,
            channel: channel.map(|(channel, _)| channel),
        };
        window.connect()?;
        window.wait_for(
            "document.readyState === 'complete' && \
             ['data:', 'file:', 'http:', 'https:'].includes(location.protocol)",
            START_TIMEOUT,
        )?;
        Ok(window)
    }

    /// Create the WebDriver session, retrying while the viewer and driver start.
    ///
    /// Checks first that the viewer was built with a Tauri whose automation works. A session
    /// request that gets no answer is not retried: WebDriver has then started a session that
    /// the viewer never completed, and every later request is refused.
    fn connect(&mut self) -> Result<()> {
        let tauri = self.viewer_tauri()?;
        let start = Instant::now();
        let mut last = String::from("no attempt made");
        while start.elapsed() < START_TIMEOUT {
            self.check_running()?;
            self.check_inspector()?;
            if let Some(status) = self.driver.0.try_wait()? {
                // Most often its port was taken after the harness chose it.
                return Err(Error::PortTaken(format!(
                    "WebKitWebDriver exited ({status})"
                )));
            }
            match self.request("POST", "/session", Some(json!({ "capabilities": {} }))) {
                Ok(value) => {
                    let id = value["sessionId"]
                        .as_str()
                        .ok_or_else(|| Error::WebDriver(format!("no session id in {value}")))?;
                    self.base = format!("{}/session/{id}", self.base);
                    return Ok(());
                }
                Err(Error::Timeout(waited, _)) => {
                    self.check_inspector()?;
                    return Err(Error::NoSession(format!(
                        "the viewer (Tauri {tauri}) accepted WebDriver's session but did not \
                         hand it a window within {waited:?}; its output:\n{}",
                        self.viewer_log()
                    )));
                }
                Err(e) => last = e.to_string(),
            }
            sleep(Duration::from_millis(200));
        }
        Err(Error::Timeout(
            START_TIMEOUT,
            format!("a WebDriver session ({last})"),
        ))
    }

    /// An error if the viewer has exited.
    fn check_running(&mut self) -> Result<()> {
        match self.app.0.try_wait()? {
            Some(status) => Err(Error::AppExited {
                status: status.to_string(),
                log: self.viewer_log(),
            }),
            None => Ok(()),
        }
    }

    /// An error if the viewer reported that it could not listen on its inspector port.
    fn check_inspector(&self) -> Result<()> {
        let log = self.viewer_log();
        match log.lines().find(|line| line.contains(INSPECTOR_FAILED)) {
            Some(line) => Err(Error::PortTaken(line.trim().to_owned())),
            None => Ok(()),
        }
    }

    /// The Tauri version the viewer prints at start, or an error if it is missing or too old.
    fn viewer_tauri(&mut self) -> Result<String> {
        let start = Instant::now();
        loop {
            if let Some(version) = tauri_version_in_log(&self.viewer_log()) {
                return if tauri_supports_automation(&version) {
                    Ok(version)
                } else {
                    Err(Error::ViewerUnsupported(format!(
                        "it was built with Tauri {version}, whose automation never hands \
                         WebDriver a window; Tauri {}.{} or newer is needed. Run \
                         `cargo update -p tauri` and rebuild html_view_app.",
                        MIN_TAURI.0, MIN_TAURI.1
                    )))
                };
            }
            self.check_running()?;
            if start.elapsed() >= VERSION_TIMEOUT {
                return Err(Error::ViewerUnsupported(format!(
                    "it did not print its Tauri version within {VERSION_TIMEOUT:?}, so it was \
                     built from older sources; rebuild html_view_app. Its output:\n{}",
                    self.viewer_log()
                )));
            }
            sleep(Duration::from_millis(50));
        }
    }

    /// Send one WebDriver request and return the `value` of its reply.
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let url = format!("{}{path}", self.base);
        let reply = match (method, body) {
            ("GET", _) => self.agent.get(&url).call(),
            ("DELETE", _) => self.agent.delete(&url).call(),
            (_, body) => self
                .agent
                .post(&url)
                .header("Content-Type", "application/json")
                .send(body.unwrap_or_else(|| json!({})).to_string()),
        };
        let mut reply = reply.map_err(|e| match e {
            ureq::Error::Timeout(_) => Error::Timeout(REQUEST_TIMEOUT, format!("{method} {path}")),
            e => Error::WebDriver(format!("{method} {path}: {e}")),
        })?;
        let ok = reply.status().is_success();
        let text = reply
            .body_mut()
            .read_to_string()
            .map_err(|e| Error::WebDriver(format!("{method} {path}: {e}")))?;
        let mut reply: Value = serde_json::from_str(&text)?;
        let value = reply["value"].take();
        if ok {
            Ok(value)
        } else {
            Err(Error::WebDriver(format!(
                "{method} {path}: {}: {}",
                value["error"].as_str().unwrap_or("error"),
                value["message"].as_str().unwrap_or(&text)
            )))
        }
    }

    /// Run `script` as the body of a function in the page and return what it returns.
    ///
    /// `window.eval("return document.title")`
    pub fn eval(&self, script: &str) -> Result<Value> {
        self.request(
            "POST",
            "/execute/sync",
            Some(json!({ "script": script, "args": [] })),
        )
    }

    /// Run `script` in the page and wait until it calls its last argument with the result.
    ///
    /// `window.eval_async("const done = arguments[0]; setTimeout(() => done(1), 100)")`
    pub fn eval_async(&self, script: &str) -> Result<Value> {
        self.request(
            "POST",
            "/execute/async",
            Some(json!({ "script": script, "args": [] })),
        )
    }

    /// Wait until the JavaScript expression `condition` is true.
    pub fn wait_for(&self, condition: &str, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        let script = format!("return !!({condition});");
        loop {
            // The page may be between documents; treat a failed check as "not yet".
            if let Ok(Value::Bool(true)) = self.eval(&script) {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                let url = self.url().unwrap_or_default();
                return Err(Error::Timeout(
                    timeout,
                    format!("`{condition}` (page at {url})"),
                ));
            }
            sleep(Duration::from_millis(100));
        }
    }

    /// The settings the viewer reports for the page on show, such as `{"devtools": true}`.
    ///
    /// Under automation the viewer sets `window.__HTML_VIEW_SETTINGS__` when a page finishes
    /// loading. On Linux `devtools` is read back from WebKit (`"source": "webkit"`); elsewhere
    /// it is the value that was asked for (`"source": "request"`).
    pub fn settings(&self) -> Result<Value> {
        self.wait_for("window.__HTML_VIEW_SETTINGS__", Duration::from_secs(10))?;
        self.eval("return window.__HTML_VIEW_SETTINGS__")
    }

    /// The first element matching the CSS selector.
    fn find(&self, selector: &str) -> Result<String> {
        let value = self.request(
            "POST",
            "/element",
            Some(json!({ "using": "css selector", "value": selector })),
        )?;
        value[ELEMENT_KEY]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::WebDriver(format!("no element reference in {value}")))
    }

    /// Click the first element matching the CSS selector.
    pub fn click(&self, selector: &str) -> Result<()> {
        let id = self.find(selector)?;
        self.request("POST", &format!("/element/{id}/click"), None)?;
        Ok(())
    }

    /// Type `text` into the first element matching the CSS selector.
    pub fn type_text(&self, selector: &str, text: &str) -> Result<()> {
        let id = self.find(selector)?;
        self.request(
            "POST",
            &format!("/element/{id}/value"),
            Some(json!({ "text": text })),
        )?;
        Ok(())
    }

    /// The visible text of the first element matching the CSS selector.
    pub fn text(&self, selector: &str) -> Result<String> {
        let id = self.find(selector)?;
        let value = self.request("GET", &format!("/element/{id}/text"), None)?;
        Ok(value.as_str().unwrap_or_default().to_owned())
    }

    /// The address of the page on show.
    pub fn url(&self) -> Result<String> {
        let value = self.request("GET", "/url", None)?;
        Ok(value.as_str().unwrap_or_default().to_owned())
    }

    /// A PNG image of the page as the window shows it.
    pub fn screenshot(&self) -> Result<Vec<u8>> {
        let value = self.request("GET", "/screenshot", None)?;
        let data = value
            .as_str()
            .ok_or_else(|| Error::WebDriver(format!("no image in {value}")))?;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| Error::WebDriver(format!("screenshot is not base64: {e}")))
    }

    /// Save a PNG image of the page to `path`.
    pub fn save_screenshot(&self, path: impl AsRef<Path>) -> Result<()> {
        fs::write(path, self.screenshot()?)?;
        Ok(())
    }

    /// Replace the content through the viewer's command file, as
    /// [`ViewerHandle::refresh`](html_view::ViewerHandle::refresh) does, and wait for the reply.
    pub fn refresh(&mut self, content: ViewerContent) -> Result<ViewerCommandResponse> {
        self.seq += 1;
        let seq = self.seq;
        let reply_path = self.dir.join("command_responses.json");
        let command = ViewerCommand::Refresh { seq, content };
        let temp = self.dir.join(format!("command_{seq}.tmp"));
        fs::write(&temp, serde_json::to_vec(&command)?)?;
        fs::rename(&temp, &self.command_path)?;
        let start = Instant::now();
        while start.elapsed() < START_TIMEOUT {
            if let Ok(data) = fs::read_to_string(&reply_path)
                && let Ok(reply) = serde_json::from_str::<ViewerCommandResponse>(&data)
                && reply.seq == seq
            {
                return Ok(reply);
            }
            sleep(Duration::from_millis(50));
        }
        Err(Error::Timeout(
            START_TIMEOUT,
            format!("the reply to refresh {seq}"),
        ))
    }

    /// Wait for the viewer to exit by itself and return the status it wrote.
    pub fn wait_exit(&mut self, timeout: Duration) -> Result<ViewerExitStatus> {
        let start = Instant::now();
        while self.app.0.try_wait()?.is_none() {
            if start.elapsed() >= timeout {
                return Err(Error::Timeout(timeout, "the viewer to exit".into()));
            }
            sleep(Duration::from_millis(100));
        }
        let data = fs::read_to_string(&self.result_path).map_err(|e| {
            Error::Io(std::io::Error::new(
                e.kind(),
                format!(
                    "viewer wrote no result file ({e}); its output:\n{}",
                    self.viewer_log()
                ),
            ))
        })?;
        Ok(serde_json::from_str(&data)?)
    }

    /// The message channel to the page, if the window was opened with one.
    pub fn channel(&self) -> Option<&Channel> {
        self.channel.as_ref()
    }

    /// The viewer's process ID.
    pub fn viewer_pid(&self) -> u32 {
        self.app.0.id()
    }

    /// Everything the viewer printed so far.
    pub fn viewer_log(&self) -> String {
        fs::read_to_string(self.dir.join("viewer.log")).unwrap_or_default()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // The viewer, WebDriver and Xvfb stop when their fields drop, after this.
        let _ = self.request("DELETE", "", None);
        let _ = fs::remove_dir_all(&self.dir);
        let _ = fs::remove_file(&self.page_path);
    }
}

/// The viewer binary: `HTML_VIEW_APP_PATH`, or the workspace's debug build.
fn app_binary() -> Result<PathBuf> {
    let path = match std::env::var_os("HTML_VIEW_APP_PATH") {
        Some(path) => PathBuf::from(path),
        None => {
            let target = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../target"));
            target
                .join("debug")
                .join(format!("html_view_app{}", std::env::consts::EXE_SUFFIX))
        }
    };
    if path.is_file() {
        Ok(path)
    } else {
        Err(Error::AppNotBuilt(path))
    }
}

/// The full path of a program on PATH.
fn find_tool(name: &'static str) -> Result<PathBuf> {
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .ok_or(Error::MissingTool(name))
}

/// Start Xvfb on the first free display number and return it with its `DISPLAY` value.
fn start_xvfb() -> Result<(Xvfb, String)> {
    let xvfb = find_tool("Xvfb")?;
    remove_stale_displays();
    for n in DISPLAYS {
        if display_in_use(n) {
            continue;
        }
        let mut server = Xvfb(
            dies_with_this_thread(Command::new(&xvfb), Signal::Term)
                .arg(format!(":{n}"))
                .args(["-screen", "0", SCREEN, "-nolisten", "tcp"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if server.0.try_wait()?.is_some() {
                // Another server took this number first.
                break;
            }
            if x_server_ready(n, server.0.id()) {
                return Ok((server, format!(":{n}")));
            }
            sleep(Duration::from_millis(20));
        }
    }
    Err(Error::Display(format!(
        "no free display number in :{} to :{}",
        DISPLAYS.start,
        DISPLAYS.end - 1
    )))
}

/// Whether the Xvfb with process ID `pid` serves display `n`: it holds the lock and accepts
/// connections. A socket file alone can be left over from a server that was killed.
fn x_server_ready(n: u32, pid: u32) -> bool {
    if lock_owner(&lock_path(n)) != Some(pid) {
        return false;
    }
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(socket_path(n)).is_ok()
    }
    #[cfg(not(unix))]
    {
        socket_path(n).exists()
    }
}

/// The lock file of display `n`.
fn lock_path(n: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/.X{n}-lock"))
}

/// The socket of display `n`.
fn socket_path(n: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/.X11-unix/X{n}"))
}

/// The process ID written in an X lock file, if it can be read.
fn lock_owner(lock: &Path) -> Option<u32> {
    fs::read_to_string(lock).ok()?.trim().parse().ok()
}

/// Whether the X lock file at `lock` was left by a server that is no longer running.
fn lock_is_stale(lock: &Path) -> bool {
    lock_owner(lock).is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists())
}

/// Remove the lock files and sockets that X servers of this user left in the harness's
/// display range when they were killed. Locks of running servers, and of other users, stay.
fn remove_stale_displays() {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        for n in DISPLAYS {
            let lock = lock_path(n);
            let ours = fs::metadata(&lock).is_ok_and(|m| m.uid() == uid);
            if ours && lock_is_stale(&lock) {
                let _ = fs::remove_file(socket_path(n));
                let _ = fs::remove_file(&lock);
            }
        }
    }
}

/// A child process that is killed when this value drops.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// An Xvfb process that is stopped, removing its lock file, when this value drops.
struct Xvfb(Child);

impl Drop for Xvfb {
    fn drop(&mut self) {
        stop_xvfb(&mut self.0);
    }
}

/// The signal a child gets when the thread that started it ends.
enum Signal {
    Kill,
    /// Lets Xvfb remove its lock file.
    Term,
}

/// Make `command`'s process receive `signal` when the thread that starts it ends, so that a
/// test run that is killed, or a test thread that panics, leaves no viewer, WebDriver or X
/// server behind. Only on Linux; elsewhere the child lives until [`Window`] drops.
fn dies_with_this_thread(command: Command, signal: Signal) -> Command {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let mut command = command;
        let signal = match signal {
            Signal::Kill => libc::SIGKILL,
            Signal::Term => libc::SIGTERM,
        };
        // SAFETY: prctl is async-signal-safe and touches no memory of this process.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, signal) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = signal;
        command
    }
}

/// Whether a running X server holds display `n`. A lock file left by a server that was killed
/// does not count: Xvfb replaces such a file itself.
fn display_in_use(n: u32) -> bool {
    let lock = lock_path(n);
    // A lock without a readable process ID may belong to a server that is starting.
    lock.exists() && !lock_is_stale(&lock)
}

/// Stop Xvfb with SIGTERM so that it removes its lock file, then kill it if it lingers.
fn stop_xvfb(child: &mut Child) {
    let stopped = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .is_ok_and(|s| s.success());
    if stopped {
        let start = Instant::now();
        // A loaded machine can take a while; SIGKILL would leave the lock file behind.
        while start.elapsed() < Duration::from_secs(10) {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            sleep(Duration::from_millis(20));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The Tauri version in the viewer's output (see `html_view_app`'s main), if it printed one.
fn tauri_version_in_log(log: &str) -> Option<String> {
    log.lines()
        .find_map(|line| line.strip_prefix(TAURI_PREFIX))
        .map(|version| version.trim().to_owned())
}

/// Whether WebDriver can drive a viewer built with Tauri `version` (`MIN_TAURI` or newer).
fn tauri_supports_automation(version: &str) -> bool {
    let mut parts = version.split('.').map(|part| part.parse::<u64>());
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor) >= MIN_TAURI,
        _ => false,
    }
}

/// A TCP port that was free a moment ago.
fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tauri_version_the_viewer_prints() {
        let log = "MESA: warning\nhtml_view_app: tauri 2.12.7\nmore output\n";
        assert_eq!(tauri_version_in_log(log).as_deref(), Some("2.12.7"));
        assert_eq!(tauri_version_in_log("MESA: warning\n"), None);
    }

    #[test]
    fn refuses_tauri_versions_whose_automation_hangs() {
        // Tauri 2.10.3 and 2.11.0 start a WebDriver session but never hand it a window.
        assert!(!tauri_supports_automation("2.10.3"));
        assert!(!tauri_supports_automation("2.11.0"));
        assert!(tauri_supports_automation("2.12.0"));
        assert!(tauri_supports_automation("2.13.1"));
        assert!(tauri_supports_automation("3.0.0"));
        assert!(!tauri_supports_automation("unknown"));
    }

    #[test]
    fn a_lock_is_stale_only_when_its_owner_is_dead() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join(".X150-lock");
        fs::write(&lock, format!("{:>10}\n", std::process::id())).unwrap();
        assert!(!lock_is_stale(&lock), "this process is alive");

        let mut child = Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        fs::write(&lock, format!("{dead:>10}\n")).unwrap();
        assert!(lock_is_stale(&lock), "the child has exited and been reaped");

        fs::write(&lock, "").unwrap();
        assert!(
            !lock_is_stale(&lock),
            "a lock being written may belong to a starting server"
        );
        assert!(!lock_is_stale(&dir.path().join("missing")));
    }
}
