//! A rule file that still lists a built-in check that was removed
//! (`backslash-shrink-guard`, `commit-pathspec-guard`) neither stops the hook nor fails `yhooky check`.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const RULES: &str = r#"
builtins = ["backslash-shrink-guard", "commit-pathspec-guard", "rm-junction-guard"]

[[rule]]
id = "no-danger"
event = "PreToolUse"
tools = '^Bash$'
fields = ["tool_input.command"]
all = ['danger']
action = "deny"
message = "no"
"#;

fn setup() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let rules = home.path().join(".claude").join("hooks").join("rules");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(rules.join("r.toml"), RULES).unwrap();
    home
}

fn yhooky(home: &std::path::Path, arg: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yhooky"));
    command
        .arg(arg)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("RULE_ONCE_STATE_DIR", home.join("state"))
        .env_remove("CLAUDE_PROJECT_DIR");
    command
}

#[test]
fn the_other_checks_and_rules_still_run() {
    let home = setup();
    let mut child = yhooky(home.path(), "hook")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let input = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s",
        "tool_name": "Bash",
        "tool_input": { "command": "echo danger" },
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    let log = home.path().join(".claude").join("logs").join("yhooky.log");
    let log = std::fs::read_to_string(log).unwrap_or_default();
    assert!(!log.contains("unknown builtin"), "{log}");
}

#[test]
fn check_notes_it_and_succeeds() {
    let home = setup();
    let out = yhooky(home.path(), "check").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("note: built-in check backslash-shrink-guard no longer exists"),
        "{text}"
    );
    assert!(
        text.contains("note: built-in check commit-pathspec-guard no longer exists"),
        "{text}"
    );
    assert!(!text.contains("problem:"), "{text}");
}
