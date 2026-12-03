//! The `htmlview:` address scheme, through which the page talks to the viewer.
//!
//! Tauri's own IPC refuses pages loaded from `data:` and `file:` addresses, which is how the
//! viewer shows content, so the page calls `fetch` on this scheme instead. Every request must
//! carry the session token (`t=` in the query) and come while a trusted page is on show: see
//! [`Session::trusts`].

use html_view_shared::{ViewerContent, ViewerRequest};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tauri::http::{Request, Response, StatusCode};
use tauri::{AppHandle, Manager, UriSchemeResponder};
use url::Url;

/// The scheme name.
pub const SCHEME: &str = "htmlview";

/// What the address scheme needs to answer requests.
pub struct Session {
    /// The secret every request must carry.
    pub token: String,
    /// The address of the page on show, set as each page starts to load.
    pub current_url: Mutex<Option<Url>>,
    /// The content the caller asked for; a refresh replaces it.
    pub content: Mutex<ViewerContent>,
    /// Hosts whose web pages may use the scheme.
    pub allowed_hosts: Vec<String>,
    /// Where the viewer writes pages that load local files.
    pub page_file: PathBuf,
    /// The working directory relative content paths are taken from.
    pub working_dir: Option<PathBuf>,
}

impl Session {
    /// A session for `request` with a fresh token.
    pub fn new(request: &ViewerRequest) -> Self {
        Self {
            token: uuid::Uuid::new_v4().simple().to_string(),
            current_url: Mutex::new(None),
            content: Mutex::new(request.content.clone()),
            allowed_hosts: request
                .channel
                .as_ref()
                .map(|c| c.allowed_hosts.clone())
                .unwrap_or_default(),
            page_file: crate::content_loader::page_file(request),
            working_dir: request.environment.working_dir.clone(),
        }
    }

    /// The address requests go to, ending in `/`.
    pub fn base_url() -> &'static str {
        // Windows and Android serve custom schemes from `http://<scheme>.localhost/`.
        if cfg!(any(windows, target_os = "android")) {
            "http://htmlview.localhost/"
        } else {
            "htmlview://localhost/"
        }
    }

    /// Whether the page on show is content the caller loaded.
    ///
    /// Trusted pages are the inline document, the caller's local file or a file under its app
    /// directory, the viewer's own page file, and web pages on `allowed_hosts`. Pages reached
    /// by navigation elsewhere are not trusted.
    pub fn trusts_current_page(&self) -> bool {
        let current = lock(&self.current_url);
        let content = lock(&self.content);
        current
            .as_ref()
            .is_some_and(|url| self.trusts(url, &content))
    }

    fn trusts(&self, url: &Url, content: &ViewerContent) -> bool {
        match url.scheme() {
            // The viewer shows inline HTML, and the wrapper around a remote URL, as `data:`.
            "data" => matches!(
                content,
                ViewerContent::InlineHtml { .. } | ViewerContent::RemoteUrl { .. }
            ),
            "file" => {
                let Ok(path) = url.to_file_path() else {
                    return false;
                };
                if path == self.page_file {
                    return true;
                }
                let resolve = |p: &Path| match &self.working_dir {
                    Some(dir) => dir.join(p),
                    None => p.to_path_buf(),
                };
                match content {
                    ViewerContent::LocalFile { path: file } => same_file(&path, &resolve(file)),
                    ViewerContent::AppDir { root, .. } => {
                        match (path.canonicalize(), resolve(root).canonicalize()) {
                            (Ok(path), Ok(root)) => path.starts_with(root),
                            _ => false,
                        }
                    }
                    _ => false,
                }
            }
            "http" | "https" => url.host_str().is_some_and(|host| {
                self.allowed_hosts
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(host))
            }),
            _ => false,
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Lock a mutex, recovering the data if a thread panicked while holding it.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A response with the headers every reply needs.
pub fn reply(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("Access-Control-Allow-Origin", "*")
        .header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        .header("Access-Control-Allow-Headers", "Content-Type")
        .header("Content-Type", content_type)
        .header("Cache-Control", "no-store")
        .body(body)
        .unwrap_or_default()
}

/// A plain text reply.
pub fn text(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    reply(status, "text/plain", message.as_bytes().to_vec())
}

/// The value of `name` in the query of `uri`.
fn query<'a>(request: &'a Request<Vec<u8>>, name: &str) -> Option<&'a str> {
    request.uri().query()?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then_some(value)
    })
}

/// Answer one request on the scheme.
pub fn handle(
    app: &AppHandle,
    label: &str,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    if request.method() == "OPTIONS" {
        return responder.respond(text(StatusCode::NO_CONTENT, ""));
    }
    let Some(session) = app.try_state::<Arc<Session>>() else {
        return responder.respond(text(StatusCode::SERVICE_UNAVAILABLE, "not ready"));
    };
    if query(&request, "t") != Some(session.token.as_str()) || !session.trusts_current_page() {
        return responder.respond(text(StatusCode::FORBIDDEN, "forbidden"));
    }
    let Some(window) = app.get_webview_window(label) else {
        return responder.respond(text(StatusCode::GONE, "window closed"));
    };
    let path = request.uri().path().trim_start_matches('/').to_owned();
    match path.split_once('/') {
        Some(("window", action)) => {
            let done = match action {
                "minimize" => window.minimize(),
                "maximize" => match window.is_maximized() {
                    Ok(true) => window.unmaximize(),
                    Ok(false) => window.maximize(),
                    Err(e) => Err(e),
                },
                "close" => window.close(),
                _ => return responder.respond(text(StatusCode::NOT_FOUND, "no such action")),
            };
            responder.respond(match done {
                Ok(()) => text(StatusCode::OK, "ok"),
                Err(e) => text(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            });
        }
        Some(("channel", route)) => {
            let Some(relay) = app
                .try_state::<Option<Arc<crate::channel::Relay>>>()
                .and_then(|r| r.inner().clone())
            else {
                return responder.respond(text(StatusCode::NOT_FOUND, "no channel"));
            };
            match (route, request.method().as_str()) {
                ("recv", "GET") => {
                    let confirmed = query(&request, "a").and_then(|a| a.parse().ok());
                    relay.page_receives(responder, confirmed);
                }
                ("send", "POST") => {
                    let (status, message) = relay.page_sends(request.into_body());
                    responder.respond(text(status, message));
                }
                _ => responder.respond(text(StatusCode::NOT_FOUND, "not found")),
            }
        }
        _ => responder.respond(text(StatusCode::NOT_FOUND, "not found")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use html_view_shared::{
        BehaviourOptions, DialogOptions, EnvironmentOptions, ViewerRequest, WindowOptions,
    };

    fn session(content: ViewerContent, hosts: &[&str]) -> Session {
        let request = ViewerRequest {
            id: uuid::Uuid::new_v4(),
            content,
            window: WindowOptions::default(),
            behaviour: BehaviourOptions::default(),
            environment: EnvironmentOptions::default(),
            dialog: DialogOptions::default(),
            command_path: None,
            channel: None,
        };
        let mut session = Session::new(&request);
        session.allowed_hosts = hosts.iter().map(|h| h.to_string()).collect();
        session
    }

    fn trusts(session: &Session, url: &str) -> bool {
        *lock(&session.current_url) = Some(Url::parse(url).unwrap());
        session.trusts_current_page()
    }

    #[test]
    fn inline_documents_are_trusted_and_web_pages_are_not() {
        let s = session(
            ViewerContent::InlineHtml {
                html: String::new(),
                base_dir: None,
            },
            &[],
        );
        assert!(trusts(&s, "data:text/html;base64,"));
        assert!(!trusts(&s, "https://example.com/"));
        assert!(!trusts(&s, "file:///etc/hosts"));
        let page = Url::from_file_path(&s.page_file).unwrap();
        assert!(trusts(&s, page.as_str()));
    }

    #[test]
    fn no_page_is_trusted_before_one_loads() {
        let s = session(
            ViewerContent::InlineHtml {
                html: String::new(),
                base_dir: None,
            },
            &[],
        );
        assert!(!s.trusts_current_page());
    }

    #[test]
    fn app_directories_trust_files_inside_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("app")).unwrap();
        for f in ["app/index.html", "app/other.html", "outside.html"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        let s = session(
            ViewerContent::AppDir {
                root: dir.path().join("app"),
                entry: None,
            },
            &[],
        );
        let url = |f: &str| Url::from_file_path(dir.path().join(f)).unwrap().to_string();
        assert!(trusts(&s, &url("app/index.html")));
        assert!(trusts(&s, &url("app/other.html")));
        assert!(!trusts(&s, &url("outside.html")));
        assert!(!trusts(&s, "data:text/html,"));
    }

    #[test]
    fn web_pages_need_an_allowed_host() {
        let s = session(
            ViewerContent::RemoteUrl {
                url: Url::parse("https://example.com/").unwrap(),
            },
            &["example.com"],
        );
        assert!(trusts(&s, "https://EXAMPLE.com/a"));
        assert!(!trusts(&s, "https://example.com.evil.org/"));
    }
}
