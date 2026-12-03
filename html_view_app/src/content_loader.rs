use anyhow::{Context, Result};
use html_view_shared::{ToolbarOptions, ViewerContent, ViewerRequest};
use std::path::{Path, PathBuf};
use tauri::WebviewWindow;
use url::Url;

/// Load content into the window based on ViewerContent type.
pub fn load_content(window: &WebviewWindow, request: &ViewerRequest) -> Result<()> {
    let toolbar_html = if request.window.toolbar.show {
        Some(generate_toolbar_html(&request.window.toolbar))
    } else {
        None
    };

    match &request.content {
        ViewerContent::InlineHtml { html, base_dir } => {
            let toolbar = toolbar_html.as_deref().unwrap_or("");
            match base_dir {
                Some(dir) => {
                    let base_url = directory_url(&resolve(dir, request))?;
                    let final_html = inject_into_html(html, toolbar, Some(base_url.as_str()));
                    load_html_file(window, &final_html, request)?;
                }
                None if toolbar_html.is_some() => {
                    load_inline_html(window, &inject_into_html(html, toolbar, None))?;
                }
                None => load_inline_html(window, html)?,
            }
        }
        ViewerContent::LocalFile { path } => {
            let path = &resolve(path, request);
            if let Some(toolbar) = &toolbar_html {
                // Read file, inject base and toolbar
                let content = std::fs::read_to_string(path).context("Failed to read HTML file")?;
                let base_path = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let base_url = directory_url(base_path)?;
                let final_html = inject_into_html(&content, toolbar, Some(base_url.as_str()));
                load_html_file(window, &final_html, request)?;
            } else {
                // Use file URL to ensure relative paths (images, css) work correctly
                let abs_path =
                    std::fs::canonicalize(path).context("Failed to canonicalize file path")?;
                let url = Url::from_file_path(&abs_path)
                    .map_err(|_| anyhow::anyhow!("Invalid file path {:?}", abs_path))?;
                window
                    .navigate(url)
                    .context("Failed to navigate to local file")?;
            }
        }
        ViewerContent::AppDir { root, entry } => {
            let entry_file = entry.as_deref().unwrap_or("index.html");
            let root = &resolve(root, request);
            let full_path = root.join(entry_file);

            if let Some(toolbar) = &toolbar_html {
                let content =
                    std::fs::read_to_string(&full_path).context("Failed to read app entry file")?;
                let base_url = directory_url(root)?;
                let final_html = inject_into_html(&content, toolbar, Some(base_url.as_str()));
                load_html_file(window, &final_html, request)?;
            } else {
                let abs_path = std::fs::canonicalize(&full_path)
                    .context("Failed to canonicalize app entry file path")?;
                let url = Url::from_file_path(&abs_path)
                    .map_err(|_| anyhow::anyhow!("Invalid file path {:?}", abs_path))?;
                window
                    .navigate(url)
                    .context("Failed to navigate to app entry file")?;
            }
        }
        ViewerContent::RemoteUrl { url } => {
            if !request.behaviour.allow_remote_content {
                anyhow::bail!("Remote content is not allowed");
            }

            if let Some(toolbar) = &toolbar_html {
                // For remote URLs with toolbar, use iframe wrapper
                let wrapper = format!(
                    r#"<!DOCTYPE html>
                    <html>
                    <body style="margin:0; padding:0; overflow:hidden;">
                        {}
                        <iframe src="{}" style="width:100%; height:calc(100vh - 30px); border:none;"></iframe>
                    </body>
                    </html>"#,
                    toolbar, url
                );
                load_inline_html(window, &wrapper)?;
            } else {
                // For remote URLs without toolbar, use redirect
                let redirect_html = format!(
                    r#"<!DOCTYPE html>
                    <html>
                    <head>
                        <meta http-equiv="refresh" content="0;url={}">
                    </head>
                    <body>
                        <p>Redirecting to <a href="{}">{}</a>...</p>
                    </body>
                    </html>"#,
                    url, url, url
                );
                load_inline_html(window, &redirect_html)?;
            }
        }
    }

    Ok(())
}

/// A relative path is taken from the request's working directory, if it has one.
fn resolve(path: &Path, request: &ViewerRequest) -> PathBuf {
    match &request.environment.working_dir {
        Some(dir) => dir.join(path),
        None => path.to_path_buf(),
    }
}

/// The `file:` address of a directory, ending in `/` so relative paths resolve inside it.
fn directory_url(dir: &Path) -> Result<Url> {
    let dir = std::fs::canonicalize(dir)
        .with_context(|| format!("Failed to find directory {}", dir.display()))?;
    Url::from_directory_path(&dir).map_err(|_| anyhow::anyhow!("Invalid directory path {:?}", dir))
}

/// Where the viewer writes a page that must load local files.
pub fn page_file(request: &ViewerRequest) -> PathBuf {
    std::env::temp_dir().join(format!("html_view_page_{}.html", request.id))
}

/// Show HTML from a temporary file.
///
/// A page loaded from a `data:` address may not load `file:` assets, so HTML whose `<base>`
/// points at a local directory is shown from a file instead.
fn load_html_file(window: &WebviewWindow, html: &str, request: &ViewerRequest) -> Result<()> {
    let path = page_file(request);
    std::fs::write(&path, html)
        .with_context(|| format!("Failed to write page to {}", path.display()))?;
    let url =
        Url::from_file_path(&path).map_err(|_| anyhow::anyhow!("Invalid file path {:?}", path))?;
    window.navigate(url).context("Failed to load HTML")?;
    Ok(())
}

/// Load inline HTML into the window using a data URL.
fn load_inline_html(window: &WebviewWindow, html: &str) -> Result<()> {
    use base64::{Engine as _, engine::general_purpose};

    // Encode HTML as base64 data URL
    let encoded = general_purpose::STANDARD.encode(html.as_bytes());
    let data_url = format!("data:text/html;base64,{}", encoded);

    // Try to parse the data URL. Some embedded WebView implementations may
    // reject extremely long data URLs or have parsing quirks; in that case
    // fall back to writing the HTML using `eval` and `atob` which is more
    // robust for large payloads.
    match Url::parse(&data_url) {
        Ok(url) => {
            window.navigate(url).context("Failed to load HTML")?;
        }
        Err(_) => {
            // Use JavaScript to write the decoded HTML into the document.
            let js = format!(
                "document.open();document.write(atob(\"{}\"));document.close();",
                encoded
            );
            window
                .eval(&js)
                .context("Failed to load HTML via eval fallback")?;
        }
    }

    Ok(())
}

/// Generate HTML for the custom toolbar.
fn generate_toolbar_html(options: &ToolbarOptions) -> String {
    // NOTE: The generated toolbar uses inline `onclick` handlers that call
    // `window.__TAURI__.invoke('toolbar_action', { action: '...' })` to send
    // commands to the Rust backend. Tauri's recommended frontend API is
    // `@tauri-apps/api` (which exposes an `invoke` function), but in many
    // packaging setups `window.__TAURI__` is available as a backwards
    // compatibility shim. If you change your frontend bundling or update
    // Tauri, ensure the `invoke` function is reachable from the global
    // `window` object, or adapt these handlers to use your frontend's
    // API (e.g. `import { invoke } from '@tauri-apps/api'`).

    let title = options.title_text.as_deref().unwrap_or("HTML Viewer");
    let bg_color = options.background_color.as_deref().unwrap_or("#f0f0f0");
    let text_color = options.text_color.as_deref().unwrap_or("#333333");

    format!(
        r#"
        <div data-tauri-drag-region style="
            height: 30px;
            background: {bg_color};
            color: {text_color};
            display: flex;
            align_items: center;
            justify_content: space-between;
            padding: 0 10px;
            font-family: system-ui, sans-serif;
            font-size: 12px;
            user-select: none;
            position: fixed;
            top: 0;
            left: 0;
            right: 0;
            z-index: 999999;
            box-shadow: 0 1px 2px rgba(0,0,0,0.1);
        ">
            <div data-tauri-drag-region style="flex: 1; display: flex; align_items: center;">
                <span data-tauri-drag-region style="font-weight: 600;">{title}</span>
            </div>
            <div style="display: flex; gap: 8px;">
                <button onclick="window.__TAURI__.invoke('toolbar_action', {{ action: 'minimize' }})" style="border: none; background: transparent; cursor: pointer; color: inherit; padding: 4px;">&#9472;</button>
                <button onclick="window.__TAURI__.invoke('toolbar_action', {{ action: 'maximize' }})" style="border: none; background: transparent; cursor: pointer; color: inherit; padding: 4px;">&#9633;</button>
                <button onclick="window.__TAURI__.invoke('toolbar_action', {{ action: 'close' }})" style="border: none; background: transparent; cursor: pointer; color: inherit; padding: 4px;">&#10005;</button>
            </div>
        </div>
        <div style="height: 30px;"></div> <!-- Spacer -->
        "#,
        bg_color = bg_color,
        text_color = text_color,
        title = title
    )
}

/// Inject content into HTML string.
fn inject_into_html(html: &str, toolbar: &str, base_url: Option<&str>) -> String {
    let mut result = html.to_string();

    // The base must come before any element that loads something, so it goes first in the head.
    if let Some(base) = base_url {
        let base_tag = format!(r#"<base href="{}">"#, base);
        let at = ["head", "html", "!doctype"]
            .iter()
            .find_map(|tag| after_start_tag(&result, tag))
            .unwrap_or(0);
        result.insert_str(at, &base_tag);
    }

    if toolbar.is_empty() {
        return result;
    }

    // Inject toolbar
    if let Some(body_start) = result.find("<body") {
        if let Some(body_open_end) = result[body_start..].find(">") {
            let insert_pos = body_start + body_open_end + 1;
            result.insert_str(insert_pos, toolbar);
        } else {
            result = format!("{}{}", toolbar, result);
        }
    } else {
        result = format!("{}{}", toolbar, result);
    }

    result
}

/// The byte just past the start tag `<tag ...>`, matched without regard to case.
fn after_start_tag(html: &str, tag: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let mut from = 0;
    while let Some(i) = lower[from..].find(&open) {
        let start = from + i;
        let next = lower[start + open.len()..].chars().next();
        // `<head` must not match `<header`.
        if next.is_some_and(|c| c == '>' || c.is_ascii_whitespace()) {
            return lower[start..].find('>').map(|end| start + end + 1);
        }
        from = start + open.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Option<&str> = Some("file:///assets/");
    const TAG: &str = r#"<base href="file:///assets/">"#;

    #[test]
    fn base_goes_first_in_the_head() {
        let html = r#"<!DOCTYPE html><html><HEAD lang="en"><link href="a.css"></HEAD><body></body></html>"#;
        let out = inject_into_html(html, "", BASE);
        assert!(
            out.contains(&format!(r#"<HEAD lang="en">{TAG}<link"#)),
            "{out}"
        );
    }

    #[test]
    fn base_without_a_head_follows_html_or_doctype() {
        let out = inject_into_html("<html><header>x</header></html>", "", BASE);
        assert_eq!(out, format!("<html>{TAG}<header>x</header></html>"));
        let out = inject_into_html("<!doctype html><p>x</p>", "", BASE);
        assert_eq!(out, format!("<!doctype html>{TAG}<p>x</p>"));
        let out = inject_into_html("<p>x</p>", "", BASE);
        assert_eq!(out, format!("{TAG}<p>x</p>"));
    }

    #[test]
    fn directory_url_ends_in_a_slash() {
        let dir = std::env::temp_dir();
        assert!(directory_url(&dir).unwrap().as_str().ends_with('/'));
    }
}
