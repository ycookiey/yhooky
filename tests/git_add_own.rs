//! `git add` of files whose names git could read as patterns.

mod common;

use std::path::Path;
use std::process::Command;

use serde_json::json;
use yhooky::input::Input;
use yhooky::output::Kind;

fn git(repo: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

/// A file whose name holds `[` (`app/[id]/page.tsx`) is that file.
#[test]
fn a_file_named_with_brackets_is_a_file() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("r");
    let file = "app/[id]/page.tsx";
    std::fs::create_dir_all(repo.join(file).parent().unwrap()).unwrap();
    std::fs::write(repo.join(file), "one\n").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let cwd = repo.to_string_lossy().replace('\\', "/");
    let session = format!("brackets-{}", common::run_id());
    let add = |command: &str| {
        let raw = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "session_id": session,
            "cwd": cwd,
            "tool_input": { "command": command },
        });
        yhooky::builtin::git_add_own::run(&Input::parse(&raw.to_string()).unwrap())
    };
    // As in HEAD.
    assert!(add("git add 'app/[id]/page.tsx'").is_empty());
    // With changes this session is not known to have made.
    std::fs::write(repo.join(file), "two\n").unwrap();
    let found = add("git add 'app/[id]/page.tsx'");
    assert_eq!(found.len(), 1);
    assert!(matches!(found[0].kind, Kind::Deny));
    // A name that is no file is a pattern.
    assert!(add("git add 'app/[ij]*/page.tsx' 'app/[i]d/page.tsx'").is_empty());
}
