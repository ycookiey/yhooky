//! Input that is not quite JSON (half of a surrogate pair, a byte that is
//! not UTF-8, a byte order mark) is still checked.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::Value;

const RULES: &str = r#"
[[rule]]
id = "no-danger"
event = "PreToolUse"
fields = ["tool_input.command"]
all = ['danger']
action = "deny"
message = "no"

[[rule]]
id = "rename-sed"
event = "PreToolUse"
tools = '^Bash$'
fields = ["tool_input.command"]
all = ['(^|[[:space:];&|(])sed[[:space:]]+-i']
action = "rewrite-command"
rewrite = { from = "sed", to = "sed-keep-eol" }
message = "stopped"
"#;

fn hook(input: &[u8]) -> Option<Value> {
    let home = tempfile::tempdir().unwrap();
    let rules = home.path().join(".claude").join("hooks").join("rules");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(rules.join("r.toml"), RULES).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_yhooky"))
        .arg("hook")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("RULE_ONCE_STATE_DIR", home.path().join("once"))
        .env("YHOOKY_REFUSAL_NOTE_STATE_DIR", home.path().join("note"))
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    (!text.trim().is_empty()).then(|| serde_json::from_str(&text).unwrap())
}

/// The input for `command` and `description`, both put in as written, with
/// each `@` in them a backslash.
fn input(command: &str, description: &str) -> Vec<u8> {
    format!(
        r#"{{"hook_event_name":"PreToolUse","session_id":"s","tool_name":"Bash","tool_input":{{"command":"{command}","description":"{description}"}}}}"#
    )
    .replace('@', "\\")
    .into_bytes()
}

fn decision(out: &Option<Value>) -> Option<&str> {
    out.as_ref()?["hookSpecificOutput"]["permissionDecision"].as_str()
}

#[test]
fn a_damaged_field_does_not_turn_the_rules_off() {
    for description in [
        "x",
        "@ud83d@ude00",
        "@ud83d",
        "@ude00 x",
        "@ud83d@ud83d@ude00",
        "@@@uD83D@n",
        "@@ud83d",
    ] {
        assert_eq!(
            decision(&hook(&input("danger", description))),
            Some("deny"),
            "{description}"
        );
        assert!(hook(&input("ls", description)).is_none(), "{description}");
    }
    // A byte that is not UTF-8, and a byte order mark.
    let mut bytes = input("danger", "x");
    let at = bytes.len() - 4;
    bytes[at] = 0x83;
    assert_eq!(decision(&hook(&bytes)), Some("deny"));
    let mut bytes = vec![0xef, 0xbb, 0xbf];
    bytes.extend(input("danger", "x"));
    assert_eq!(decision(&hook(&bytes)), Some("deny"));
    assert!(hook(b"danger, not JSON").is_none());
}

/// The command read from a repaired input is not the one that would run, so
/// a changed copy of it is not sent back.
#[test]
fn a_repaired_command_is_stopped_rather_than_rewritten() {
    let out = hook(&input("sed -i s/@ud83d/b/ x", "x"));
    assert_eq!(decision(&out), Some("deny"), "{out:?}");
    let out = out.unwrap();
    assert!(out["hookSpecificOutput"].get("updatedInput").is_none());
    // The rest of the input goes back with the command, so damage there
    // stops the rewrite too.
    let out = hook(&input("sed -i s/a/b/ x", "@ud83d"));
    assert_eq!(decision(&out), Some("deny"), "{out:?}");
}
