//! The hook's answer for a rule that rewrites the command, as the binary
//! prints it.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const RULES: &str = r#"
builtins = ["python-empty-heredoc-guard"]

[[rule]]
id = "rename-sed"
event = "PreToolUse"
tools = '^Bash$'
fields = ["tool_input.command"]
all = ['(^|[[:space:];&|(])sed[[:space:]]+([^|;&]*[[:space:]])?(-[A-Za-z]*i|--in-place)']
action = "rewrite-command"
rewrite = { from = "sed", to = "sed-keep-eol" }
message = "stopped"

[[rule]]
id = "no-danger"
event = "PreToolUse"
tools = '^Bash$'
fields = ["tool_input.command"]
all = ['danger']
action = "deny"
message = "no"
"#;

fn hook(command: &str) -> Option<Value> {
    let home = tempfile::tempdir().unwrap();
    let rules = home.path().join(".claude").join("hooks").join("rules");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(rules.join("r.toml"), RULES).unwrap();
    let state = home.path().join("state");
    let mut child = Command::new(env!("CARGO_BIN_EXE_yhooky"))
        .arg("hook")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("RULE_ONCE_STATE_DIR", state.join("once"))
        .env("YHOOKY_REFUSAL_NOTE_STATE_DIR", state.join("note"))
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let input = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s",
        "tool_name": "Bash",
        "tool_input": { "command": command, "description": "edit", "run_in_background": false },
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    (!text.trim().is_empty()).then(|| serde_json::from_str(&text).unwrap())
}

#[test]
fn a_rewritten_command_is_answered_with_the_whole_changed_input() {
    let out = hook("cd d && sed -i 's/a/b/' x.md").unwrap();
    let specific = &out["hookSpecificOutput"];
    assert_eq!(
        specific["updatedInput"],
        json!({
            "command": "cd d && sed-keep-eol -i 's/a/b/' x.md",
            "description": "edit",
            "run_in_background": false,
        })
    );
    assert!(specific.get("permissionDecision").is_none(), "{out}");
    let note = specific["additionalContext"].as_str().unwrap();
    assert!(
        note.contains("`sed`") && note.contains("`sed-keep-eol`"),
        "{note}"
    );
}

#[test]
fn a_command_the_rule_does_not_find_is_not_answered() {
    assert!(hook("sed -n 1p x.md").is_none());
}

#[test]
fn another_rule_that_stops_the_call_leaves_it_unchanged() {
    let out = hook("sed -i s/a/b/ x && echo danger").unwrap();
    let specific = &out["hookSpecificOutput"];
    assert_eq!(specific["permissionDecision"], "deny");
    assert!(specific.get("updatedInput").is_none(), "{out}");
    assert!(specific.get("additionalContext").is_none(), "{out}");
}

#[test]
fn rewrites_of_a_rule_and_of_a_built_in_check_are_made_in_one_command() {
    let out = hook("sed -i s/a/b/ x && python - <<'EOF'\nEOF").unwrap();
    let specific = &out["hookSpecificOutput"];
    assert_eq!(
        specific["updatedInput"]["command"],
        "sed-keep-eol -i s/a/b/ x && true <<'EOF'\nEOF"
    );
    assert!(specific.get("permissionDecision").is_none(), "{out}");
    let note = specific["additionalContext"].as_str().unwrap();
    assert!(
        note.contains("sed-keep-eol") && note.contains("true に書き換えて"),
        "{note}"
    );
}

#[test]
fn a_command_that_cannot_be_changed_in_place_is_stopped_once() {
    let out = hook("echo x | xargs sed -i s/a/b/").unwrap();
    let specific = &out["hookSpecificOutput"];
    assert_eq!(specific["permissionDecision"], "deny");
    assert!(specific.get("updatedInput").is_none(), "{out}");
}
