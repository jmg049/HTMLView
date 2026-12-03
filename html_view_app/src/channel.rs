//! The viewer's part of the message channel: it passes messages between the library's socket
//! and the page.
//!
//! Messages from the library wait in a queue until the page asks for them with
//! `GET channel/recv`. That request stays open until there is something to send, then gets
//! every waiting frame at once as a numbered batch. The page's next request names the last
//! batch it handled (`a=` in the query). Until it does, the viewer keeps that batch and sends
//! it again in answer to the next request, so a batch that reached a page as it unloaded goes
//! to the page that replaces it. When the queue is full the viewer stops reading the socket, so
//! the library waits instead of the viewer's memory growing. Messages from the page arrive as
//! `POST channel/send` and go to the library through a bounded queue.

use crate::protocol::{lock, reply, text};
use anyhow::{Context, Result};
use html_view_shared::ChannelEndpoint;
use html_view_shared::channel::{Frame, FrameKind, FrameQueue, MAX_FRAME_LEN};
use std::io::{BufReader, BufWriter, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use tauri::UriSchemeResponder;
use tauri::http::StatusCode;

/// Most undelivered bytes held for the page, counting the batch the page has not confirmed.
const QUEUE_BYTES: usize = MAX_FRAME_LEN;

/// Most bytes sent to the page in one reply, unless a single frame is larger.
const BATCH_BYTES: usize = 8 * 1024 * 1024;

/// Most messages from the page waiting to go to the library.
const OUTGOING_MESSAGES: usize = 256;

/// Largest message the page may send, in bytes.
const MAX_PAGE_MESSAGE: usize = 16 * 1024 * 1024;

/// The viewer's end of the channel.
pub struct Relay {
    state: Mutex<State>,
    /// Signalled when the page confirms a batch, freeing room in the queue.
    room: Condvar,
    to_library: SyncSender<Vec<u8>>,
}

struct State {
    queue: FrameQueue,
    /// The page's open `channel/recv` request, if it is waiting.
    waiting: Option<UriSchemeResponder>,
    /// Whether the library has gone.
    closed: bool,
    /// The last batch sent to the page, until the page confirms it handled it.
    unconfirmed: Option<Batch>,
    /// The number of the last batch made.
    last_batch: u32,
}

/// A reply to `channel/recv`: an 8-byte header holding the batch number (`u32`, little
/// endian, then 4 zero bytes so the frames stay 8-byte aligned), then frames back to back.
struct Batch {
    number: u32,
    body: Vec<u8>,
}

impl State {
    /// Move frames from the queue into a new unconfirmed batch and return its body.
    fn next_batch(&mut self) -> Vec<u8> {
        self.last_batch = self.last_batch.checked_add(1).unwrap_or(1);
        let mut body = Vec::with_capacity(8 + self.queue.bytes().min(BATCH_BYTES));
        body.extend_from_slice(&self.last_batch.to_le_bytes());
        body.extend_from_slice(&[0; 4]);
        body.extend(self.queue.take_encoded(BATCH_BYTES));
        self.unconfirmed = Some(Batch {
            number: self.last_batch,
            body: body.clone(),
        });
        body
    }

    /// Bytes held for the page.
    fn held_bytes(&self) -> usize {
        self.queue.bytes() + self.unconfirmed.as_ref().map_or(0, |b| b.body.len())
    }
}

impl Relay {
    /// Connect to the library at `endpoint` and start passing messages.
    pub fn connect(endpoint: &ChannelEndpoint) -> Result<Arc<Self>> {
        let mut stream = TcpStream::connect(("127.0.0.1", endpoint.port))
            .context("Failed to connect to the library's channel")?;
        let _ = stream.set_nodelay(true);
        Frame {
            kind: FrameKind::Hello,
            element: None,
            flags: 0,
            name: String::new(),
            data: endpoint.token.as_bytes().to_vec(),
        }
        .write_to(&mut stream)
        .context("Failed to greet the library")?;

        let (to_library, outgoing) = mpsc::sync_channel::<Vec<u8>>(OUTGOING_MESSAGES);
        let relay = Arc::new(Self {
            state: Mutex::new(State {
                queue: FrameQueue::new(),
                waiting: None,
                closed: false,
                unconfirmed: None,
                last_batch: 0,
            }),
            room: Condvar::new(),
            to_library,
        });

        let writer_stream = stream.try_clone()?;
        std::thread::Builder::new()
            .name("channel write".into())
            .spawn(move || {
                let mut writer = BufWriter::new(writer_stream);
                for message in outgoing {
                    let sent = Frame::json(message)
                        .write_to(&mut writer)
                        .and_then(|()| writer.flush());
                    if sent.is_err() {
                        break;
                    }
                }
            })?;

        let reader_relay = relay.clone();
        std::thread::Builder::new()
            .name("channel read".into())
            .spawn(move || {
                let mut reader = BufReader::new(stream);
                while let Ok(Some(frame)) = Frame::read_from(&mut reader) {
                    if matches!(frame.kind, FrameKind::Json | FrameKind::Array) {
                        reader_relay.queue_for_page(frame);
                    }
                }
                reader_relay.library_closed();
            })?;

        Ok(relay)
    }

    /// Queue a frame for the page, waiting while the queue is full.
    fn queue_for_page(&self, frame: Frame) {
        let len = frame.encoded_len();
        let mut state = lock(&self.state);
        while state.held_bytes() > 0
            && state.held_bytes() - state.queue.replaced_bytes(&frame) + len > QUEUE_BYTES
        {
            state = self.room.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.queue.push(frame);
        // A waiting request has confirmed every batch before it, so none is unconfirmed.
        if state.unconfirmed.is_none()
            && let Some(waiting) = state.waiting.take()
        {
            let batch = state.next_batch();
            waiting.respond(reply(StatusCode::OK, "application/octet-stream", batch));
        }
    }

    fn library_closed(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        if let Some(waiting) = state.waiting.take() {
            waiting.respond(text(StatusCode::GONE, "channel closed"));
        }
    }

    /// Answer the page's request for messages: at once if some are waiting, otherwise when
    /// the next one arrives. `confirmed` is the number of the last batch the page handled.
    ///
    /// A batch the request does not confirm is sent again: the page that asks is a new one,
    /// and the page the batch went to unloaded before handling it, or before it could say so.
    pub fn page_receives(&self, responder: UriSchemeResponder, confirmed: Option<u32>) {
        let mut state = lock(&self.state);
        if confirmed.is_some() && state.unconfirmed.as_ref().map(|b| b.number) == confirmed {
            state.unconfirmed = None;
            self.room.notify_all();
        }
        if let Some(batch) = &state.unconfirmed {
            let body = batch.body.clone();
            drop(state);
            responder.respond(reply(StatusCode::OK, "application/octet-stream", body));
        } else if !state.queue.is_empty() {
            let batch = state.next_batch();
            drop(state);
            responder.respond(reply(StatusCode::OK, "application/octet-stream", batch));
        } else if state.closed {
            responder.respond(text(StatusCode::GONE, "channel closed"));
        } else if let Some(earlier) = state.waiting.replace(responder) {
            // Only one request waits at a time; the newer one is from the page on show.
            earlier.respond(text(StatusCode::NO_CONTENT, ""));
        }
    }

    /// Pass a message from the page to the library. Returns the reply for the page.
    pub fn page_sends(&self, body: Vec<u8>) -> (StatusCode, &'static str) {
        if body.len() > MAX_PAGE_MESSAGE {
            return (StatusCode::PAYLOAD_TOO_LARGE, "message too large");
        }
        if serde_json::from_slice::<serde::de::IgnoredAny>(&body).is_err() {
            return (StatusCode::BAD_REQUEST, "message is not JSON");
        }
        if lock(&self.state).closed {
            return (StatusCode::GONE, "channel closed");
        }
        match self.to_library.try_send(body) {
            Ok(()) => (StatusCode::OK, "ok"),
            Err(TrySendError::Full(_)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "queue full: the Rust side is not reading messages",
            ),
            Err(TrySendError::Disconnected(_)) => (StatusCode::GONE, "channel closed"),
        }
    }

    /// A new page started loading: release the old page's waiting request. Undelivered
    /// messages, and a batch the old page did not confirm, stay for the new page.
    pub fn page_started(&self) {
        if let Some(waiting) = lock(&self.state).waiting.take() {
            waiting.respond(text(StatusCode::NO_CONTENT, ""));
        }
    }
}

/// The script that defines `window.htmlview` in trusted pages.
pub fn page_script(token: &str, hosts: &[String]) -> String {
    let hosts: Vec<String> = hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
    include_str!("htmlview.js")
        .replace("__BASE__", crate::protocol::Session::base_url())
        .replace("__TOKEN__", token)
        .replace(
            "__HOSTS__",
            &serde_json::to_string(&hosts).unwrap_or_else(|_| "[]".into()),
        )
}
