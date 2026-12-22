//! The pointer a message gives to the docs folder named by YHOOKY_DOCS_DIR.
//! One test, as it sets the environment variable the checks read.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use yhooky::input::Input;

/// The message python-empty-heredoc-guard stops a call with, a session of
/// its own each time so that the stop is the first.
fn heredoc_note() -> String {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let raw = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "session_id": format!("docs-{}-{}", common::run_id(), CALLS.fetch_add(1, Ordering::Relaxed)),
        "tool_name": "Bash",
        "tool_input": { "command": "timeout 5 python - <<'EOF'\nEOF" },
    });
    let input = Input::parse(&raw.to_string()).unwrap();
    let found = yhooky::builtin::python_empty_heredoc::run(&input);
    assert_eq!(found.len(), 1);
    found[0].message.clone()
}

#[test]
fn points_to_the_docs_folder_only_when_set() {
    // SAFETY: the only test in this file, so no other thread reads the
    // environment meanwhile.
    unsafe { std::env::remove_var("YHOOKY_DOCS_DIR") };
    let state = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("RULE_ONCE_STATE_DIR", state.path()) };
    assert_eq!(yhooky::docs::path("bash.md"), None);
    assert_eq!(yhooky::docs::pointer("(", "bash.md", ")"), "");
    let note = heredoc_note();
    assert!(note.contains("python <file> で実行する。"), "{note}");
    assert!(!note.contains("bash.md"), "{note}");

    unsafe { std::env::set_var("YHOOKY_DOCS_DIR", "  ") };
    assert_eq!(yhooky::docs::path("bash.md"), None, "blank counts as unset");

    unsafe { std::env::set_var("YHOOKY_DOCS_DIR", "/home/u/docs/") };
    assert_eq!(
        yhooky::docs::path("bash.md").as_deref(),
        Some("/home/u/docs/bash.md")
    );
    assert_eq!(
        yhooky::docs::pointer("詳しくは ", "public-repo.md", "。"),
        "詳しくは /home/u/docs/public-repo.md。"
    );
    let note = heredoc_note();
    assert!(
        note.contains("python <file> で実行する(/home/u/docs/bash.md)。"),
        "{note}"
    );
}
