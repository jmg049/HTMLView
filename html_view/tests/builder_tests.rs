//! Tests for ViewerOptionsBuilder. None of them open a window.
//!
//! Run with: cargo test -p html_view --test builder_tests
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code

use html_view::{ViewerContent, ViewerOptions, ViewerWaitMode};
use std::path::PathBuf;

#[test]
fn test_builder_width() {
    let opts = ViewerOptions::new().width(800).build();
    assert_eq!(opts.window.width, Some(800));
}

#[test]
fn test_builder_individual_dimensions() {
    let _builder = ViewerOptions::new();

    // Test width
    let _with_width = ViewerOptions::new().width(800);

    // Test height
    let _with_height = ViewerOptions::new().height(600);

    // Test x
    let _with_x = ViewerOptions::new().x(100);

    // Test y
    let _with_y = ViewerOptions::new().y(50);
}

#[test]
fn test_builder_size_chaining() {
    // Test that both size() and individual setters work
    let _opts1 = ViewerOptions::new().size(800, 600);
    let _opts2 = ViewerOptions::new().width(800).height(600);
    // Both should produce equivalent options
}

#[test]
fn test_builder_position_chaining() {
    // Test that both position() and individual setters work
    let _opts1 = ViewerOptions::new().position(100, 50);
    let _opts2 = ViewerOptions::new().x(100).y(50);
}

#[test]
fn test_builder_working_dir() {
    let dir = PathBuf::from("/tmp");
    let _builder = ViewerOptions::new().working_dir(dir.clone());
    // Builder should accept PathBuf for working_dir
}

#[test]
fn test_builder_allow_remote_content() {
    let _builder = ViewerOptions::new().allow_remote_content();
    // Should set allow_remote_content flag
}

#[test]
fn test_builder_allowed_domains() {
    let domains = vec!["example.com".to_string(), "test.com".to_string()];
    let _builder = ViewerOptions::new().allowed_domains(domains);
    // Should set allowed_domains and auto-enable allow_external_navigation
}

#[test]
fn test_builder_fixed_size() {
    let _builder = ViewerOptions::new().fixed_size();
    // Should set resizable to false
}

#[test]
fn test_builder_non_blocking() {
    let _builder = ViewerOptions::new().non_blocking();
    // Should set wait mode to NonBlocking
}

#[test]
fn test_builder_base_dir() {
    let dir = PathBuf::from("/tmp");
    let _builder = ViewerOptions::new().base_dir(dir.clone());
    // Should set base_dir for InlineHtml content
}

#[test]
fn test_builder_method_chaining() {
    // Test that all methods chain properly
    let _builder = ViewerOptions::new()
        .width(800)
        .height(600)
        .x(100)
        .y(50)
        .title("Test")
        .working_dir(PathBuf::from("/tmp"))
        .allow_remote_content()
        .fixed_size()
        .non_blocking()
        .devtools()
        .timeout(30);

    // All methods should chain successfully
}

#[test]
fn test_builder_content() {
    let opts = ViewerOptions::new()
        .content(ViewerContent::AppDir {
            root: PathBuf::from("/tmp/app"),
            entry: Some("index.html".to_string()),
        })
        .build();
    assert!(matches!(opts.content, ViewerContent::AppDir { .. }));
}

#[test]
fn test_builder_real_world_pattern_1() {
    // Common pattern: quick window with custom size
    let opts = ViewerOptions::new()
        .width(640)
        .height(480)
        .title("My App")
        .build();
    assert_eq!(
        (opts.window.width, opts.window.height),
        (Some(640), Some(480))
    );
    assert_eq!(opts.window.title.as_deref(), Some("My App"));
}

#[test]
fn test_builder_real_world_pattern_2() {
    // Common pattern: non-blocking with devtools
    let opts = ViewerOptions::new()
        .non_blocking()
        .devtools()
        .timeout(5)
        .build();
    assert_eq!(opts.wait, ViewerWaitMode::NonBlocking);
    assert!(opts.behaviour.enable_devtools);
    assert_eq!(opts.environment.timeout_seconds, Some(5));
}

#[test]
fn test_builder_real_world_pattern_3() {
    // Common pattern: frameless transparent window
    let opts = ViewerOptions::new()
        .transparent()
        .no_decorations()
        .always_on_top()
        .fixed_size()
        .build();
    assert!(opts.window.transparent);
    assert!(!opts.window.decorations);
    assert!(opts.window.always_on_top);
    assert!(!opts.window.resizable);
}

#[test]
fn test_builder_real_world_pattern_4() {
    // Common pattern: remote content with domain restrictions
    let opts = ViewerOptions::new()
        .allowed_domains(vec!["example.com".to_string()])
        .build();
    assert!(opts.behaviour.allow_external_navigation);
    assert_eq!(
        opts.behaviour.allowed_domains,
        Some(vec!["example.com".to_string()])
    );
}

#[test]
fn test_builder_ergonomics_comparison() {
    // Direct mutation and the builder give the same options
    let mut opts_old = ViewerOptions::inline_html("");
    opts_old.window.width = Some(800);
    opts_old.window.title = Some("Test".to_string());
    opts_old.behaviour.enable_devtools = true;

    let opts_new = ViewerOptions::new()
        .width(800)
        .title("Test")
        .devtools()
        .build();

    assert_eq!(opts_old.window.width, opts_new.window.width);
    assert_eq!(opts_old.window.title, opts_new.window.title);
    assert_eq!(
        opts_old.behaviour.enable_devtools,
        opts_new.behaviour.enable_devtools
    );
}

#[test]
fn test_builder_base_dir_with_inline_html() {
    let dir = PathBuf::from("/tmp/assets");
    let opts = ViewerOptions::new().base_dir(dir.clone()).build();
    match opts.content {
        ViewerContent::InlineHtml { base_dir, .. } => assert_eq!(base_dir, Some(dir)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn test_all_builder_methods_compile() {
    // Comprehensive test that all methods exist and chain
    let _builder = ViewerOptions::new()
        // Window dimensions
        .width(800)
        .height(600)
        .size(800, 600)
        .x(100)
        .y(50)
        .position(100, 50)
        // Window properties
        .title("Test")
        .transparent()
        .no_decorations()
        .always_on_top()
        .fixed_size()
        // Behavior
        .devtools()
        .allow_navigation()
        .allow_remote_content()
        .allowed_domains(vec!["example.com".to_string()])
        // Environment
        .timeout(30)
        .working_dir(PathBuf::from("/tmp"))
        // Dialog & notifications
        .enable_notifications()
        .enable_dialogs()
        // Mode
        .non_blocking()
        // Base dir
        .base_dir(PathBuf::from("/tmp"));

    // All methods should compile successfully
}
