//! A two-way message channel between the caller and the page in the viewer window.
//!
//! Open a viewer with [`open_with_channel`](crate::open_with_channel), or with
//! `ViewerOptions::new().channel()` and [`ViewerHandle::channel`]. Rust sends JSON messages
//! and arrays of numbers to the page without reloading it; the page sends JSON messages back.
//!
//! ```no_run
//! use html_view::{ViewerOptions, ViewerResult};
//!
//! let page = r#"
//!   <input id="gain" type="range" min="0" max="100">
//!   <p id="level"></p>
//!   <script>
//!     gain.oninput = () => htmlview.send({ gain: Number(gain.value) });
//!     htmlview.onMessage(msg => level.textContent = msg.level);
//!   </script>"#;
//! let ViewerResult::NonBlocking(handle) = ViewerOptions::new().channel().show_html(page)? else {
//!     return Err("a channel viewer opens without blocking".into());
//! };
//! let channel = handle.channel().ok_or("opened with a channel")?;
//! for message in channel.iter() {
//!     let gain = message["gain"].as_f64().unwrap_or(0.0);
//!     channel.send(&serde_json::json!({ "level": gain / 100.0 }))?;
//! }
//! // The loop ends when the window closes.
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! The guide in `CHANNEL.md`, next to this crate's README, explains the channel step by step.
//!
//! # In the page
//!
//! A page the caller loaded gets a `window.htmlview` object before its own scripts run:
//!
//! - `htmlview.onMessage(fn)`: `fn(value)` is called with each JSON message from Rust.
//! - `htmlview.onArray(fn)`: `fn(name, array)` is called with each array from Rust, as a typed
//!   array (`Float32Array` for `f32`, `Float64Array` for `f64`, `Int16Array` for `i16`, and so
//!   on). The array is only valid during the call unless the page copies it.
//! - `htmlview.send(value)`: sends a JSON value to Rust. Returns a promise that rejects if the
//!   viewer refuses the message, for example because Rust is not reading and the queue is full.
//! - `htmlview.closed`: true once the Rust side has gone away.
//!
//! # Delivery
//!
//! Messages from Rust are held until the page registers its first handler with `onMessage` or
//! `onArray`. After that, each message reaches the page exactly once, in the order it was
//! sent. This still holds when the page reloads, follows a link, or is replaced by
//! [`ViewerHandle::refresh`](crate::ViewerHandle::refresh). A message the old page had not
//! handled when it started to unload goes to the new page instead, once that page registers a
//! handler.
//!
//! Messages from Rust are dropped only in these cases:
//!
//! - A message of a kind the page has no handler for: a JSON message when the page called only
//!   `onArray`, or an array when it called only `onMessage`.
//! - An array replaced by a newer one from [`send_latest`](Channel::send_latest) before the
//!   page received it.
//! - Messages not yet delivered when the channel closes.
//!
//! In the other direction, the promise from `htmlview.send` resolves once the viewer has
//! accepted the message. An accepted message reaches Rust once, in order, unless the channel
//! closes first. If the promise rejects, the viewer refused the message and Rust never gets it.
//!
//! # Limits and flow control
//!
//! Each side holds at most 64 MiB of undelivered messages. When the page falls behind,
//! [`send`](Channel::send) and [`send_array`](Channel::send_array) wait for room and
//! [`try_send`](Channel::try_send) returns [`ChannelError::Full`]. For data where only the
//! newest value matters, such as a plot redrawn many times a second, use
//! [`send_latest`](Channel::send_latest): it replaces an array of the same name that the page
//! has not received yet, so a slow page skips frames instead of falling behind.
//!
//! The page pulls messages only when it has handled the previous batch, and Rust buffers at
//! most 1024 messages from the page, so neither side grows without bound.
//!
//! # Security
//!
//! The channel is offered to the content the caller loaded: inline HTML, the local file, files
//! inside the app directory. A web page reached by navigation never gets it, and requests from
//! one are refused, unless its host is listed in [`ChannelOptions::allowed_hosts`]. The viewer
//! connects to the library over a local TCP socket and must present a secret token first.
//!
//! [`ViewerHandle::channel`]: crate::ViewerHandle::channel

use html_view_shared::ChannelEndpoint;
use html_view_shared::channel::{
    ElementType, FLAG_LATEST, Frame, FrameKind, FrameQueue, MAX_FRAME_LEN,
};
use serde::Serialize;
use serde_json::Value;
use std::io::{self, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Most undelivered bytes the library holds for the page.
const QUEUE_BYTES: usize = MAX_FRAME_LEN;

/// Most messages from the page the library holds before the caller reads them.
const INCOMING_MESSAGES: usize = 1024;

/// How long the viewer has to connect after the channel opens.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a new connection has to present the token.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// Most bytes written to the viewer in one go.
const WRITE_BATCH: usize = 1024 * 1024;

/// Errors from a [`Channel`].
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum ChannelError {
    /// The channel is closed: the window closed, the viewer exited or never connected, or
    /// [`Channel::close`] was called. The text says which.
    #[error("channel closed: {0}")]
    Closed(String),
    /// The queue to the page is full; see [`Channel::try_send`].
    #[error("channel queue is full")]
    Full,
    /// No message arrived in time; see [`Channel::recv_timeout`].
    #[error("no message within the timeout")]
    Timeout,
    /// The message could not be turned into JSON.
    #[error("could not serialize message: {0}")]
    Serialize(String),
    /// The message is larger than the channel carries.
    #[error("message of {size} bytes is over the limit of {max} bytes")]
    TooLarge {
        /// Encoded size of the message.
        size: usize,
        /// Largest size allowed.
        max: usize,
    },
}

/// Numbers that [`Channel::send_array`] can send. The page receives each as the matching
/// typed array, for example `f32` as `Float32Array`.
pub trait ArrayElement: Copy + private::Sealed {
    /// The element type on the wire.
    #[doc(hidden)]
    const ELEMENT: ElementType;
    /// Append `data` to `out` as little-endian bytes.
    #[doc(hidden)]
    fn extend_le(data: &[Self], out: &mut Vec<u8>);
}

mod private {
    pub trait Sealed {}
}

macro_rules! array_element {
    ($($t:ty => $e:ident),*) => {$(
        impl private::Sealed for $t {}
        impl ArrayElement for $t {
            const ELEMENT: ElementType = ElementType::$e;
            fn extend_le(data: &[Self], out: &mut Vec<u8>) {
                out.reserve(std::mem::size_of_val(data));
                for x in data {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
    )*};
}

array_element!(i8 => I8, u8 => U8, i16 => I16, u16 => U16, i32 => I32, u32 => U32, f32 => F32, f64 => F64);

/// Settings for a message channel.
///
/// ```
/// use html_view::ChannelOptions;
///
/// let options = ChannelOptions::new().allowed_hosts(vec!["localhost".into()]);
/// ```
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct ChannelOptions {
    /// Hosts whose web pages may also use the channel. Empty by default: only content the
    /// caller loaded gets the channel, and web pages reached by navigation never do.
    pub allowed_hosts: Vec<String>,
}

impl ChannelOptions {
    /// Default settings: only content the caller loaded gets the channel.
    pub fn new() -> Self {
        Self::default()
    }

    /// Also offer the channel to web pages on these hosts.
    pub fn allowed_hosts(mut self, hosts: Vec<String>) -> Self {
        self.allowed_hosts = hosts;
        self
    }
}

/// The library's end of a message channel to the page. See the [module docs](self).
///
/// Cloning gives another handle to the same channel, so one thread can send while another
/// receives. The channel closes when the window closes or when every clone is dropped.
#[derive(Clone)]
pub struct Channel {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Channel")
            .field("closed", &self.is_closed())
            .finish()
    }
}

/// Owned by the [`Channel`] clones; closes the channel when the last one drops.
struct Inner {
    shared: Arc<Shared>,
    incoming: Mutex<Receiver<Value>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shared.close("every Channel handle was dropped");
    }
}

/// State shared with the channel's threads.
struct Shared {
    out: Mutex<Outgoing>,
    changed: Condvar,
    /// Wakes the connecting thread when the channel closes before the viewer connects.
    wake: Mutex<Option<Sender<Option<TcpStream>>>>,
}

struct Outgoing {
    queue: FrameQueue,
    closed: Option<String>,
    stream: Option<TcpStream>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn close(&self, reason: &str) {
        let mut out = lock(&self.out);
        if out.closed.is_none() {
            out.closed = Some(reason.to_owned());
        }
        out.queue = FrameQueue::new();
        if let Some(stream) = out.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        drop(out);
        self.changed.notify_all();
        if let Some(wake) = lock(&self.wake).take() {
            let _ = wake.send(None);
        }
    }

    fn closed_reason(&self) -> String {
        lock(&self.out)
            .closed
            .clone()
            .unwrap_or_else(|| "the viewer window closed".to_owned())
    }
}

impl Channel {
    /// Open the library's end of a channel and return it with the endpoint the viewer must
    /// connect to.
    ///
    /// [`open_with_channel`](crate::open_with_channel) does this for you. Call it yourself
    /// only when you start `html_view_app` some other way: put the endpoint in the request's
    /// `channel` field. If no viewer connects within 60 seconds the channel closes.
    pub fn listen(options: &ChannelOptions) -> io::Result<(Channel, ChannelEndpoint)> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let (accept_tx, accept_rx) = mpsc::channel();
        let (incoming_tx, incoming_rx) = mpsc::sync_channel(INCOMING_MESSAGES);
        let shared = Arc::new(Shared {
            out: Mutex::new(Outgoing {
                queue: FrameQueue::new(),
                closed: None,
                stream: None,
            }),
            changed: Condvar::new(),
            wake: Mutex::new(Some(accept_tx.clone())),
        });
        let stopped = Arc::new(AtomicBool::new(false));

        let expected = token.clone();
        let accept_stopped = stopped.clone();
        std::thread::Builder::new()
            .name("html_view channel accept".into())
            .spawn(move || accept(listener, &expected, &accept_tx, &accept_stopped))?;

        let connect_shared = shared.clone();
        std::thread::Builder::new()
            .name("html_view channel".into())
            .spawn(move || {
                let connected = accept_rx.recv_timeout(CONNECT_TIMEOUT);
                stopped.store(true, Ordering::SeqCst);
                if !matches!(connected, Ok(Some(_))) {
                    // Wake the accepting thread so it sees `stopped` and ends.
                    let _ = TcpStream::connect(addr);
                }
                match connected {
                    Ok(Some(stream)) => run(stream, &connect_shared, incoming_tx),
                    Ok(None) | Err(RecvTimeoutError::Disconnected) => {}
                    Err(RecvTimeoutError::Timeout) => {
                        connect_shared.close(
                            "the viewer did not connect within 60 seconds; \
                             check that html_view_app is the same version as html_view",
                        );
                    }
                }
            })?;

        let channel = Channel {
            inner: Arc::new(Inner {
                shared,
                incoming: Mutex::new(incoming_rx),
            }),
        };
        Ok((
            channel,
            ChannelEndpoint {
                port: addr.port(),
                token,
                allowed_hosts: options.allowed_hosts.clone(),
            },
        ))
    }

    /// Send a JSON message to the page, waiting while the queue is full.
    ///
    /// The page receives it through `htmlview.onMessage`.
    pub fn send<T: Serialize + ?Sized>(&self, message: &T) -> Result<(), ChannelError> {
        self.push(json_frame(message)?, true)
    }

    /// Send a JSON message to the page, or return [`ChannelError::Full`] at once if the queue
    /// is full.
    pub fn try_send<T: Serialize + ?Sized>(&self, message: &T) -> Result<(), ChannelError> {
        self.push(json_frame(message)?, false)
    }

    /// Send a named array of numbers to the page, waiting while the queue is full.
    ///
    /// The page receives it through `htmlview.onArray(fn(name, array))`, where `array` is the
    /// matching typed array. Every array sent this way is delivered, in order.
    pub fn send_array<T: ArrayElement>(&self, name: &str, data: &[T]) -> Result<(), ChannelError> {
        self.push(array_frame(name, data, 0)?, true)
    }

    /// Send a named array that replaces any array of the same name the page has not received
    /// yet.
    ///
    /// Use this to stream values where only the newest matters, such as plot data. Arrays sent
    /// with [`send_array`](Self::send_array) are never replaced. If nothing can be replaced
    /// and the queue is full, this waits like `send_array`.
    pub fn send_latest<T: ArrayElement>(&self, name: &str, data: &[T]) -> Result<(), ChannelError> {
        self.push(array_frame(name, data, FLAG_LATEST)?, true)
    }

    fn push(&self, frame: Frame, wait: bool) -> Result<(), ChannelError> {
        let shared = &self.inner.shared;
        let len = frame.encoded_len();
        let mut out = lock(&shared.out);
        loop {
            if let Some(reason) = &out.closed {
                return Err(ChannelError::Closed(reason.clone()));
            }
            let after = out.queue.bytes() - out.queue.replaced_bytes(&frame) + len;
            if after <= QUEUE_BYTES || out.queue.is_empty() {
                out.queue.push(frame);
                drop(out);
                shared.changed.notify_all();
                return Ok(());
            }
            if !wait {
                return Err(ChannelError::Full);
            }
            out = shared.changed.wait(out).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Wait for the next message from the page.
    ///
    /// Returns [`ChannelError::Closed`] once the channel is closed and every message that
    /// arrived before has been read.
    pub fn recv(&self) -> Result<Value, ChannelError> {
        lock(&self.inner.incoming)
            .recv()
            .map_err(|_| ChannelError::Closed(self.inner.shared.closed_reason()))
    }

    /// Wait up to `timeout` for the next message from the page.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Value, ChannelError> {
        lock(&self.inner.incoming)
            .recv_timeout(timeout)
            .map_err(|e| match e {
                RecvTimeoutError::Timeout => ChannelError::Timeout,
                RecvTimeoutError::Disconnected => {
                    ChannelError::Closed(self.inner.shared.closed_reason())
                }
            })
    }

    /// The next message from the page if one is waiting.
    pub fn try_recv(&self) -> Result<Option<Value>, ChannelError> {
        match lock(&self.inner.incoming).try_recv() {
            Ok(value) => Ok(Some(value)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                Err(ChannelError::Closed(self.inner.shared.closed_reason()))
            }
        }
    }

    /// Messages from the page as they arrive. The iterator ends when the channel closes.
    pub fn iter(&self) -> impl Iterator<Item = Value> + '_ {
        std::iter::from_fn(move || self.recv().ok())
    }

    /// Whether the channel is closed. Messages already received can still be read.
    pub fn is_closed(&self) -> bool {
        lock(&self.inner.shared.out).closed.is_some()
    }

    /// Close the channel. Undelivered messages are dropped; the window stays open.
    pub fn close(&self) {
        self.inner.shared.close("closed by the caller");
    }
}

fn json_frame<T: Serialize + ?Sized>(message: &T) -> Result<Frame, ChannelError> {
    let text = serde_json::to_vec(message).map_err(|e| ChannelError::Serialize(e.to_string()))?;
    check_size(Frame::json(text))
}

fn array_frame<T: ArrayElement>(name: &str, data: &[T], flags: u8) -> Result<Frame, ChannelError> {
    if name.len() > usize::from(u16::MAX) {
        return Err(ChannelError::TooLarge {
            size: name.len(),
            max: usize::from(u16::MAX),
        });
    }
    let mut bytes = Vec::new();
    T::extend_le(data, &mut bytes);
    check_size(Frame {
        kind: FrameKind::Array,
        element: Some(T::ELEMENT),
        flags,
        name: name.to_owned(),
        data: bytes,
    })
}

fn check_size(frame: Frame) -> Result<Frame, ChannelError> {
    let size = frame.encoded_len();
    if size > MAX_FRAME_LEN {
        return Err(ChannelError::TooLarge {
            size,
            max: MAX_FRAME_LEN,
        });
    }
    Ok(frame)
}

/// Accept connections until one presents `token`, then hand it over.
fn accept(
    listener: TcpListener,
    token: &str,
    found: &Sender<Option<TcpStream>>,
    stopped: &AtomicBool,
) {
    for stream in listener.incoming() {
        if stopped.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut stream) = stream else { continue };
        if stream.set_read_timeout(Some(HELLO_TIMEOUT)).is_err() {
            continue;
        }
        let hello = Frame::read_from(&mut stream);
        if let Ok(Some(frame)) = hello
            && frame.kind == FrameKind::Hello
            && frame.data == token.as_bytes()
            && stream.set_read_timeout(None).is_ok()
        {
            let _ = found.send(Some(stream));
            return;
        }
    }
}

/// Carry messages both ways over the connected `stream` until either side closes.
fn run(stream: TcpStream, shared: &Arc<Shared>, incoming: SyncSender<Value>) {
    let (Ok(reader), Ok(stream_for_close)) = (stream.try_clone(), stream.try_clone()) else {
        shared.close("could not set up the connection to the viewer");
        return;
    };
    {
        let mut out = lock(&shared.out);
        if out.closed.is_some() {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        out.stream = Some(stream_for_close);
    }
    let _ = stream.set_nodelay(true);

    let read_shared = shared.clone();
    let spawned = std::thread::Builder::new()
        .name("html_view channel read".into())
        .spawn(move || {
            let mut reader = io::BufReader::new(reader);
            loop {
                match Frame::read_from(&mut reader) {
                    Ok(Some(frame)) if frame.kind == FrameKind::Json => {
                        // The viewer checks that the page sent JSON, so a bad frame is skipped.
                        if let Ok(value) = serde_json::from_slice(&frame.data)
                            && incoming.send(value).is_err()
                        {
                            // Every receiver is gone.
                            break;
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
            read_shared.close("the viewer window closed");
        });
    if spawned.is_err() {
        shared.close("could not start the channel's reading thread");
        return;
    }

    let mut writer = io::BufWriter::new(stream);
    loop {
        let batch = {
            let mut out = lock(&shared.out);
            while out.queue.is_empty() && out.closed.is_none() {
                out = shared.changed.wait(out).unwrap_or_else(|e| e.into_inner());
            }
            if out.closed.is_some() {
                return;
            }
            out.queue.take_encoded(WRITE_BATCH)
        };
        // Room was freed for senders that are waiting.
        shared.changed.notify_all();
        if writer
            .write_all(&batch)
            .and_then(|()| writer.flush())
            .is_err()
        {
            shared.close("the viewer window closed");
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Connect to `endpoint` as the viewer would.
    fn fake_viewer(endpoint: &ChannelEndpoint) -> TcpStream {
        let mut s = TcpStream::connect(("127.0.0.1", endpoint.port)).unwrap();
        Frame {
            kind: FrameKind::Hello,
            element: None,
            flags: 0,
            name: String::new(),
            data: endpoint.token.as_bytes().to_vec(),
        }
        .write_to(&mut s)
        .unwrap();
        s
    }

    #[test]
    fn messages_flow_both_ways() {
        let (channel, endpoint) = Channel::listen(&ChannelOptions::new()).unwrap();
        // Sent before the viewer connects: held until it does.
        channel.send(&serde_json::json!({ "a": 1 })).unwrap();
        channel.send_array("wave", &[1.5f32, -2.0]).unwrap();
        let mut viewer = fake_viewer(&endpoint);

        let first = Frame::read_from(&mut viewer).unwrap().unwrap();
        assert_eq!(first.data, br#"{"a":1}"#);
        let second = Frame::read_from(&mut viewer).unwrap().unwrap();
        assert_eq!(second.name, "wave");
        assert_eq!(second.element, Some(ElementType::F32));
        assert_eq!(
            second.data,
            [1.5f32.to_le_bytes(), (-2.0f32).to_le_bytes()].concat()
        );

        Frame::json(br#"{"slider":3}"#.to_vec())
            .write_to(&mut viewer)
            .unwrap();
        let got = channel.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got["slider"], 3);
    }

    #[test]
    fn a_closed_viewer_closes_the_channel() {
        let (channel, endpoint) = Channel::listen(&ChannelOptions::new()).unwrap();
        let mut viewer = fake_viewer(&endpoint);
        Frame::json(b"7".to_vec()).write_to(&mut viewer).unwrap();
        drop(viewer);
        // The message sent before closing is still read, then the channel reports closed.
        assert_eq!(channel.recv_timeout(Duration::from_secs(5)).unwrap(), 7);
        assert!(matches!(channel.recv(), Err(ChannelError::Closed(_))));
        assert!(matches!(channel.send(&1), Err(ChannelError::Closed(_))));
    }

    #[test]
    fn a_wrong_token_is_refused() {
        let (channel, endpoint) = Channel::listen(&ChannelOptions::new()).unwrap();
        let wrong = ChannelEndpoint {
            token: "wrong".into(),
            ..endpoint.clone()
        };
        let mut intruder = fake_viewer(&wrong);
        Frame::json(b"1".to_vec()).write_to(&mut intruder).unwrap();
        assert!(matches!(
            channel.recv_timeout(Duration::from_millis(300)),
            Err(ChannelError::Timeout)
        ));
        // The real viewer still gets in.
        let mut viewer = fake_viewer(&endpoint);
        Frame::json(b"2".to_vec()).write_to(&mut viewer).unwrap();
        assert_eq!(channel.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
    }

    #[test]
    fn a_full_queue_is_reported_and_latest_replaces() {
        let (channel, _endpoint) = Channel::listen(&ChannelOptions::new()).unwrap();
        let big = vec![0u8; QUEUE_BYTES / 2];
        channel.send_array("a", &big).unwrap();
        assert!(matches!(
            channel.try_send(&"x".repeat(QUEUE_BYTES / 2 + 1)),
            Err(ChannelError::Full)
        ));
        // Replacing the queued array of the same name needs no extra room.
        let (latest, _e) = Channel::listen(&ChannelOptions::new()).unwrap();
        // Three of these would not fit together, so each must replace the one before.
        for i in 0..5u8 {
            latest
                .send_latest("plot", &vec![i; QUEUE_BYTES / 2])
                .unwrap();
        }
        assert_eq!(lock(&latest.inner.shared.out).queue.len(), 1);
    }

    #[test]
    fn close_wakes_a_waiting_receiver() {
        let (channel, _endpoint) = Channel::listen(&ChannelOptions::new()).unwrap();
        let other = channel.clone();
        let waiter = std::thread::spawn(move || other.recv());
        std::thread::sleep(Duration::from_millis(100));
        channel.close();
        assert!(matches!(
            waiter.join().unwrap(),
            Err(ChannelError::Closed(_))
        ));
    }

    #[test]
    fn oversized_messages_are_refused() {
        let (channel, _endpoint) = Channel::listen(&ChannelOptions::new()).unwrap();
        let huge = vec![0u8; MAX_FRAME_LEN + 1];
        assert!(matches!(
            channel.send_array("x", &huge),
            Err(ChannelError::TooLarge { .. })
        ));
    }
}
