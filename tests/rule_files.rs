//! What a mistake in a rule file costs, and what `yhooky check` says of it.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use yhooky::rules::Rules;

const GOOD: &str = r#"
[[rule]]
id = "good"
event = "PreToolUse"
fields = ["tool_input.command"]
all = ["danger"]
action = "deny"
message = "no"
"#;

fn load(text: &str) -> Rules {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("r.toml"), text).unwrap();
    Rules::load(&[dir.path().to_path_buf()])
}

fn ids(rules: &Rules) -> Vec<&str> {
    rules.rules.iter().map(|r| r.id.as_str()).collect()
}

#[test]
fn a_rule_that_cannot_be_read_costs_only_itself() {
    let builtins = "builtins = [\"rm-junction-guard\"]\n";
    for (bad, names) in [
        // A key that is not known, one missing, one of another type, no id.
        (
            "[[rule]]\nid = \"bad\"\nevent = \"Stop\"\nfields = [\"x\"]\nany = [\"y\"]\naction = \"block\"\nmessage = \"m\"\n",
            ["bad", "any"],
        ),
        (
            "[[rule]]\nid = \"bad\"\nevent = \"Stop\"\nfields = [\"x\"]\naction = \"block\"\n",
            ["bad", "message"],
        ),
        (
            "[[rule]]\nid = \"bad\"\nevent = \"Stop\"\nfields = \"x\"\naction = \"block\"\nmessage = \"m\"\n",
            ["bad", "sequence"],
        ),
        ("[[rule]]\nevent = \"Stop\"\n", ["rule 1", "id"]),
    ] {
        let rules = load(&format!("{builtins}{bad}{GOOD}"));
        assert_eq!(ids(&rules), ["good"], "{bad}");
        assert_eq!(rules.builtins, ["rm-junction-guard"], "{bad}");
        assert_eq!(rules.problems.len(), 1, "{:?}", rules.problems);
        for name in names {
            assert!(rules.problems[0].contains(name), "{:?}", rules.problems);
        }
    }
    // A key of the file that is not known, and a check's name that is none.
    let rules = load(&format!(
        "builtins = [\"rm-junction-guard\", 3]\nbuiltin = []\n{GOOD}"
    ));
    assert_eq!(ids(&rules), ["good"]);
    assert_eq!(rules.builtins, ["rm-junction-guard"]);
    assert_eq!(rules.problems.len(), 2, "{:?}", rules.problems);
    // A file that is not TOML gives nothing.
    let rules = load(&format!("{GOOD}\n[[rule]\n"));
    assert!(rules.rules.is_empty());
    assert_eq!(rules.problems.len(), 1);
}

/// `yhooky check` for a rule file that holds `rules`.
fn check(rules: &str) -> (bool, String) {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".claude").join("hooks").join("rules");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("r.toml"), rules).unwrap();
    let out: Output = Command::new(env!("CARGO_BIN_EXE_yhooky"))
        .arg("check")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("CLAUDE_PROJECT_DIR")
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8(out.stdout).unwrap())
}

fn rule(event: &str, action: &str) -> String {
    format!(
        "[[rule]]\nid = \"r\"\nevent = \"{event}\"\nfields = [\"x\"]\nall = [\"y\"]\naction = \"{action}\"\nmessage = \"m\"\n"
    )
}

#[test]
fn check_reports_an_action_its_event_does_not_take() {
    for (event, action) in [
        ("Stop", "deny"),
        ("Stop", "deny-once"),
        ("SubagentStop", "deny"),
        ("PreToolUse", "block"),
        ("PostToolUse", "deny"),
        ("PostToolUse", "deny-once"),
        ("PostToolUse", "block"),
        ("UserPromptSubmit", "block"),
        ("PreTooluse", "deny"),
        ("stop", "block"),
    ] {
        let (ok, out) = check(&rule(event, action));
        assert!(!ok, "{event} {action}: {out}");
        assert!(out.contains("problem: r: "), "{event} {action}: {out}");
    }
    for (event, action) in [
        ("Stop", "block"),
        ("Stop", "context"),
        ("Stop", "context-once"),
        ("PreToolUse", "context"),
        ("PreToolUse", "context-once"),
        ("PreToolUse", "deny"),
        ("PreToolUse", "deny-once"),
        ("PostToolUse", "context"),
        ("PostToolUseFailure", "context"),
        ("UserPromptSubmit", "context-once"),
        ("SessionStart", "context"),
        ("TextLint", "deny"),
        ("TextLint", "block"),
    ] {
        let (ok, out) = check(&rule(event, action));
        assert!(ok, "{event} {action}: {out}");
        assert!(!out.contains("note: "), "{event} {action}: {out}");
    }
    // Claude Code adds events, so a name not known is only noted.
    let (ok, out) = check(&rule("PreToolUze", "deny"));
    assert!(ok, "{out}");
    assert!(out.contains("note: r: "), "{out}");
}

/// The report is `check`'s alone: a hook runs such a rule as before.
#[test]
fn a_rule_check_reports_is_still_loaded() {
    let rules = load(&rule("PreToolUse", "block"));
    assert_eq!(ids(&rules), ["r"]);
    assert!(rules.problems.is_empty());
}

/// A hook does not look at every pattern first, yet a rule with one that is
/// no regular expression finds nothing, wherever the pattern stands, and
/// says so in the log; the rules after it run, also those of its group.
#[test]
fn a_hook_leaves_out_a_rule_with_a_pattern_that_is_none() {
    let rule = |id: &str, more: &str| {
        format!(
            "[[rule]]\nid = \"{id}\"\nevent = \"PreToolUse\"\nfields = [\"tool_input.command\"]\naction = \"context\"\nmessage = \"note-{id}.\"\n{more}\n"
        )
    };
    let bad = [
        ("all", "all = [\"danger\", \"(\"]"),
        ("none", "all = [\"danger\"]\nnone = [\"(\"]\ngroup = \"g\""),
        ("late", "all = [\"danger\"]\nnone = [\"danger\", \"(\"]"),
        ("tools", "all = [\"danger\"]\ntools = \"(\""),
        (
            "also",
            "all = [\"danger\"]\nalso = [{ fields = [\"cwd\"], none = [\"(\"] }]",
        ),
        ("remote", "all = [\"danger\"]\nrepo_remote = \"(\""),
    ];
    let mut text: String = bad.iter().map(|(id, more)| rule(id, more)).collect();
    text += &rule("good", "all = [\"danger\"]\ngroup = \"g\"");
    text += &rule("quiet", "all = [\"nothing\", \"(\"]");

    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".claude").join("hooks").join("rules");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("r.toml"), &text).unwrap();
    let mut hook = Command::new(env!("CARGO_BIN_EXE_yhooky"))
        .arg("hook")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    hook.stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"danger"}}"#)
        .unwrap();
    let out = String::from_utf8(hook.wait_with_output().unwrap().stdout).unwrap();
    assert!(out.contains("note-good."), "{out}");
    let log = std::fs::read_to_string(home.path().join(".claude/logs/yhooky.log")).unwrap();
    for (id, _) in bad {
        assert!(!out.contains(&format!("note-{id}.")), "{id}: {out}");
    }
    for id in ["all", "none", "tools", "also", "remote"] {
        assert!(log.contains(&format!(" rule {id}: ")), "{id}: {log}");
    }

    // `yhooky check` looks at every pattern, needed or not.
    let (ok, out) = check(&text);
    assert!(!ok);
    for id in ["all", "none", "late", "tools", "also", "remote", "quiet"] {
        assert!(out.contains(&format!("r.toml: {id}: ")), "{id}: {out}");
    }
}
