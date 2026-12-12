#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code
use html_view::AppLocator;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// Set in the copy of this test that runs the locator, to the binary it has to find.
const EXPECTED_BINARY: &str = "LOCATOR_TEST_EXPECTED_BINARY";

/// Integration test that verifies the DefaultAppLocator will find a viewer
/// binary in a `target/debug` directory when invoked from a project root.
///
/// The locator looks in `CARGO_HOME` and next to the running executable first, and either may
/// hold a real viewer, so it runs in a copy of this test started in a folder of its own.
#[test]
fn finds_binary_in_target_debug() {
    if let Some(expected) = env::var_os(EXPECTED_BINARY) {
        let found = html_view::DefaultAppLocator
            .locate_app_binary()
            .expect("locate binary");
        // The temporary folder may be reached through a symlink, as it is on macOS.
        assert_eq!(
            fs::canonicalize(found).expect("canonicalize found binary"),
            fs::canonicalize(PathBuf::from(expected)).expect("canonicalize expected binary")
        );
        return;
    }

    // Create a temporary directory to act as a fake project root.
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    // Create target/debug and a dummy binary file inside it.
    let target_debug = root.join("target").join("debug");
    fs::create_dir_all(&target_debug).expect("create target/debug");

    let bin_name = if cfg!(target_os = "windows") {
        "html_view_app.exe"
    } else {
        "html_view_app"
    };
    let bin_path = target_debug.join(bin_name);
    fs::write(&bin_path, b"stub").expect("write dummy binary");

    let test_dir = root.join("test");
    fs::create_dir(&test_dir).expect("create test folder");
    let test_copy = test_dir.join(format!("locator_test{}", env::consts::EXE_SUFFIX));
    fs::copy(env::current_exe().expect("test executable"), &test_copy).expect("copy test");

    let output = Command::new(&test_copy)
        .args(["--exact", "finds_binary_in_target_debug"])
        .current_dir(root)
        .env(EXPECTED_BINARY, &bin_path)
        .env("CARGO_HOME", root)
        .env_remove("HTML_VIEW_APP_PATH")
        .output()
        .expect("run the copy");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
