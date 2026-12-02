//! Which addresses the viewer window may move to.

use html_view_shared::{BehaviourOptions, ViewerContent};
use url::Url;

/// Whether the window may go to `url`.
///
/// Inline documents and local files are always allowed: they are how content is loaded. A web
/// address is allowed on the host of the content's own remote URL, or where
/// `allow_external_navigation` and `allowed_domains` permit it.
pub fn is_allowed(url: &Url, content: &ViewerContent, behaviour: &BehaviourOptions) -> bool {
    if matches!(url.scheme(), "data" | "about" | "blob" | "file" | "tauri") {
        return true;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    // The address of the app's own start page on Windows and Android.
    if host == "tauri.localhost" {
        return true;
    }
    if behaviour.allow_remote_content
        && let ViewerContent::RemoteUrl { url: start } = content
        && start.host_str().is_some_and(|s| bare(s) == bare(host))
    {
        return true;
    }
    behaviour.allow_external_navigation
        && behaviour
            .allowed_domains
            .as_ref()
            .is_none_or(|domains| domains.iter().any(|d| d.eq_ignore_ascii_case(host)))
}

fn bare(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn inline() -> ViewerContent {
        ViewerContent::InlineHtml {
            html: String::new(),
            base_dir: None,
        }
    }

    #[test]
    fn content_itself_loads() {
        let b = BehaviourOptions::default();
        for u in [
            "data:text/html;base64,",
            "file:///tmp/a.html",
            "tauri://localhost",
            "about:blank",
        ] {
            assert!(is_allowed(&url(u), &inline(), &b), "{u}");
        }
    }

    #[test]
    fn web_addresses_are_blocked_by_default() {
        let b = BehaviourOptions::default();
        assert!(!is_allowed(&url("https://example.com"), &inline(), &b));
    }

    #[test]
    fn domains_limit_external_navigation() {
        let mut b = BehaviourOptions {
            allow_external_navigation: true,
            ..Default::default()
        };
        assert!(is_allowed(&url("https://example.com"), &inline(), &b));
        b.allowed_domains = Some(vec!["example.com".into()]);
        assert!(is_allowed(&url("https://example.com/a"), &inline(), &b));
        assert!(!is_allowed(
            &url("https://example.com.evil.org"),
            &inline(),
            &b
        ));
        b.allow_external_navigation = false;
        assert!(!is_allowed(&url("https://example.com"), &inline(), &b));
    }

    #[test]
    fn remote_content_stays_on_its_host() {
        let content = ViewerContent::RemoteUrl {
            url: url("http://example.com"),
        };
        let mut b = BehaviourOptions {
            allow_remote_content: true,
            ..Default::default()
        };
        assert!(is_allowed(&url("https://www.example.com/a"), &content, &b));
        assert!(!is_allowed(&url("https://other.com"), &content, &b));
        b.allow_remote_content = false;
        assert!(!is_allowed(&url("https://example.com"), &content, &b));
    }
}
