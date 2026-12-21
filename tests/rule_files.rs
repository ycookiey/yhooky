//! What a mistake in a rule file costs.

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
