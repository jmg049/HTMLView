//! Open a viewer window without a desktop, run steps against it and save screenshots.
//!
//! ```text
//! html_view_harness --html page.html -- type '#name' Ada click '#go' text '#out' screenshot out.png
//! ```

use clap::Parser;
use html_view::ViewerOptions;
use html_view_harness::Window;
use html_view_shared::ViewerContent;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

/// Open a viewer window under Xvfb and drive it.
///
/// Steps run in order after the content loads:
///   eval JS             run JS as a function body and print the result as JSON
///   wait JS             wait up to 30 s until the expression JS is true
///   click CSS           click the first element matching CSS
///   type CSS TEXT       type TEXT into the first element matching CSS
///   text CSS            print the visible text of the first element matching CSS
///   url                 print the address of the page
///   screenshot PATH     save a PNG of the page
///   sleep MS            wait MS milliseconds
#[derive(Parser, Debug)]
#[command(verbatim_doc_comment)]
struct Cli {
    /// Show this HTML file as inline HTML.
    #[arg(long, group = "content")]
    html: Option<PathBuf>,
    /// Show this HTML text as inline HTML.
    #[arg(long, group = "content")]
    inline: Option<String>,
    /// Show this local file.
    #[arg(long, group = "content")]
    file: Option<PathBuf>,
    /// Show this app directory (entry index.html).
    #[arg(long, group = "content")]
    app_dir: Option<PathBuf>,
    /// Show this remote URL (turns on remote content).
    #[arg(long, group = "content")]
    url: Option<url::Url>,
    /// Base directory for relative paths in inline HTML.
    #[arg(long)]
    base_dir: Option<PathBuf>,
    /// Working directory for relative content paths.
    #[arg(long)]
    working_dir: Option<PathBuf>,
    /// Window size as WIDTHxHEIGHT.
    #[arg(long, default_value = "1024x768")]
    size: String,
    /// Show the custom toolbar.
    #[arg(long)]
    toolbar: bool,
    /// Allow navigation to other addresses.
    #[arg(long)]
    allow_navigation: bool,
    /// Steps to run; see above.
    #[arg(last = true)]
    steps: Vec<String>,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let mut options = ViewerOptions::default();
    options.content = if let Some(path) = &cli.html {
        ViewerContent::InlineHtml {
            html: std::fs::read_to_string(path)?,
            base_dir: cli.base_dir.clone(),
        }
    } else if let Some(html) = cli.inline {
        ViewerContent::InlineHtml {
            html,
            base_dir: cli.base_dir.clone(),
        }
    } else if let Some(path) = cli.file {
        ViewerContent::LocalFile { path }
    } else if let Some(root) = cli.app_dir {
        ViewerContent::AppDir { root, entry: None }
    } else if let Some(url) = cli.url {
        options.behaviour.allow_remote_content = true;
        ViewerContent::RemoteUrl { url }
    } else {
        return Err("give one of --html, --inline, --file, --app-dir or --url".into());
    };
    let (w, h) = cli
        .size
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .ok_or("--size must be WIDTHxHEIGHT")?;
    options.window.width = Some(w);
    options.window.height = Some(h);
    options.window.toolbar.show = cli.toolbar;
    options.behaviour.allow_external_navigation = cli.allow_navigation;
    options.environment.working_dir = cli.working_dir;

    let window = Window::open(options)?;
    let mut steps = cli.steps.iter().map(String::as_str);
    while let Some(step) = steps.next() {
        let mut arg = |name: &str| {
            steps
                .next()
                .ok_or_else(|| format!("step `{step}` needs {name}"))
        };
        match step {
            "eval" => println!("{}", window.eval(arg("JS")?)?),
            "wait" => window.wait_for(arg("JS")?, Duration::from_secs(30))?,
            "click" => window.click(arg("CSS")?)?,
            "type" => {
                let selector = arg("CSS")?;
                window.type_text(selector, arg("TEXT")?)?;
            }
            "text" => println!("{}", window.text(arg("CSS")?)?),
            "url" => println!("{}", window.url()?),
            "screenshot" => {
                let path = arg("PATH")?;
                window.save_screenshot(path)?;
                println!("saved {path}");
            }
            "sleep" => std::thread::sleep(Duration::from_millis(arg("MS")?.parse()?)),
            other => return Err(format!("unknown step `{other}`").into()),
        }
    }
    Ok(())
}
