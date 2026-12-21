//! What the rules found, and the one answer Claude Code gets for them all.

use serde::Serialize;
use serde_json::{Value, json};

use crate::input::Input;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Adds a note to Claude's context and lets the call go on.
    Context,
    /// Refuses the tool call (PreToolUse).
    Deny,
    /// Keeps Claude from stopping (Stop).
    Block,
}

/// A change to the Bash command a tool call carries: `expect`, which the
/// command has at `start..end`, becomes `with`. The offsets are bytes of
/// `tool_input.command` as the hook got it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub expect: String,
    pub with: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub rule: String,
    pub kind: Kind,
    pub message: String,
    /// For a note (Context) that says the command was rewritten: the
    /// changes. The answer then carries the changed command (see
    /// [`answer_for`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<Edit>,
}

impl Finding {
    pub fn new(rule: &str, kind: Kind, message: impl Into<String>) -> Self {
        Self {
            rule: rule.to_string(),
            kind,
            message: message.into(),
            edits: Vec::new(),
        }
    }

    /// A note that the command was rewritten by `edits`.
    pub fn rewrite(rule: &str, message: impl Into<String>, edits: Vec<Edit>) -> Self {
        Self {
            edits,
            ..Self::new(rule, Kind::Context, message)
        }
    }
}

/// `command` with the `edits` made, or None when they do not fit it: an
/// offset that is out of range or not on a character, text there that is
/// not what the edit expects, or edits that overlap.
pub fn apply_edits(command: &str, edits: &[Edit]) -> Option<String> {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|e| (e.start, e.end));
    let mut out = String::with_capacity(command.len());
    let mut at = 0;
    for edit in sorted {
        if edit.start < at || command.get(edit.start..edit.end)? != edit.expect {
            return None;
        }
        out.push_str(&command[at..edit.start]);
        out.push_str(&edit.with);
        at = edit.end;
    }
    out.push_str(&command[at..]);
    Some(out)
}

/// What to do with a refusal that is wrong, added to one refusal a session.
const WRONG_REFUSAL: &str = "\n(指摘が外れなら、従ったうえで「hook の誤検知: [名前]」と理由を 1 行で伝え、作業の区切りで直しか削除を提案する。理由は、規則のファイルか、組み込みの規則なら https://github.com/ycookiey/yhooky/tree/main/src/builtin のコードを読んでから書き、推測では書かない)";

/// Ends every refusal (Deny, Block) with the name of its rule in brackets,
/// so that a refusal that is wrong can be reported by name. With `explain`,
/// the first refusal also says what to do with a wrong one; the caller asks
/// for that once a session, as the sentence costs far more than a name.
/// Notes (Context) are left as they are: they are the most frequent and
/// stop nothing.
pub fn name_refusals(findings: &mut [Finding], explain: bool) {
    let mut explain = explain;
    for finding in findings.iter_mut().filter(|f| f.kind != Kind::Context) {
        finding.message.push_str(&format!(" [{}]", finding.rule));
        if explain {
            finding.message.push_str(WRONG_REFUSAL);
            explain = false;
        }
    }
}

fn joined(findings: &[Finding], kind: Kind) -> Option<String> {
    let texts: Vec<&str> = findings
        .iter()
        .filter(|f| f.kind == kind)
        .map(|f| f.message.as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// The hook's answer for `event`: every refusal's reason and every note,
/// each kind joined in the order the rules ran. None when nothing was found.
pub fn answer(event: &str, findings: &[Finding]) -> Option<Value> {
    if findings.is_empty() {
        return None;
    }
    if event == "Stop" || event == "SubagentStop" {
        // A note has no place in a Stop answer: it is sent as the reason.
        let reason = joined(findings, Kind::Block).or_else(|| joined(findings, Kind::Context))?;
        return Some(json!({ "decision": "block", "reason": reason }));
    }
    let mut specific = serde_json::Map::new();
    specific.insert("hookEventName".into(), json!(event));
    if let Some(reason) = joined(findings, Kind::Deny) {
        specific.insert("permissionDecision".into(), json!("deny"));
        specific.insert("permissionDecisionReason".into(), json!(reason));
    }
    if let Some(context) = joined(findings, Kind::Context) {
        specific.insert("additionalContext".into(), json!(context));
    }
    Some(json!({ "hookSpecificOutput": specific }))
}

/// [`answer`] for the hook's `input`, with the rewrite the findings ask for
/// (PreToolUse only): `hookSpecificOutput.updatedInput` is the tool's input
/// with the command changed, without `permissionDecision`, so that the call
/// goes through the permission flow as it would have. It takes the whole
/// input (the fields that do not change too), as Claude Code replaces the
/// input with it.
///
/// A call that any rule stops is not rewritten, and the notes of the
/// rewrites are left out (they say what was done). Edits that do not fit
/// the command (they overlap, or what they expect is not there) stop the
/// call instead: a changed command that is not the one meant must not run.
/// So do edits of an input that had to be repaired to be read
/// ([`Input::from_bytes`]), as its text is not the text sent.
pub fn answer_for(input: &Input, findings: &[Finding]) -> Option<Value> {
    let event = input.event();
    let rewrites = findings.iter().any(|f| !f.edits.is_empty());
    if event != "PreToolUse" || !rewrites {
        return answer(&event, findings);
    }
    if findings.iter().any(|f| f.kind != Kind::Context) {
        let kept: Vec<Finding> = findings
            .iter()
            .filter(|f| f.edits.is_empty())
            .cloned()
            .collect();
        return answer(&event, &kept);
    }
    let edits: Vec<Edit> = findings.iter().flat_map(|f| f.edits.clone()).collect();
    let command = input.command();
    let changed = apply_edits(&command, &edits).filter(|_| !input.repaired);
    let Some(changed) = changed else {
        let mut stopped: Vec<Finding> = findings
            .iter()
            .filter(|f| f.edits.is_empty())
            .cloned()
            .collect();
        for rule in findings.iter().filter(|f| !f.edits.is_empty()) {
            stopped.push(Finding::new(
                &rule.rule,
                Kind::Deny,
                format!(
                    "コマンドの書き換えが、ほかの規則の書き換えと重なるか、元のコマンドと合わないため、書き換えずに止めた。コマンドを自分で書き直して再実行する。 [{}]",
                    rule.rule
                ),
            ));
        }
        return answer(&event, &stopped);
    };
    let mut updated = input.get("tool_input").cloned().unwrap_or(json!({}));
    updated["command"] = json!(changed);
    let mut out = answer(&event, findings)?;
    out["hookSpecificOutput"]["updatedInput"] = updated;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_each_kind() {
        let found = [
            Finding::new("a", Kind::Context, "one"),
            Finding::new("b", Kind::Deny, "no"),
            Finding::new("c", Kind::Context, "two"),
        ];
        let out = answer("PreToolUse", &found).unwrap();
        assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(out["hookSpecificOutput"]["permissionDecisionReason"], "no");
        assert_eq!(out["hookSpecificOutput"]["additionalContext"], "one\n\ntwo");
    }

    #[test]
    fn names_refusals_and_explains_once() {
        let mut found = [
            Finding::new("a", Kind::Context, "one"),
            Finding::new("b", Kind::Deny, "no"),
            Finding::new("c", Kind::Block, "stay"),
        ];
        name_refusals(&mut found, true);
        assert_eq!(found[0].message, "one", "a note is left as it is");
        assert!(
            found[1].message.starts_with("no [b]\n"),
            "{}",
            found[1].message
        );
        assert_eq!(found[2].message, "stay [c]", "explained once only");
        let mut again = [Finding::new("b", Kind::Deny, "no")];
        name_refusals(&mut again, false);
        assert_eq!(again[0].message, "no [b]");
    }

    #[test]
    fn nothing_found_is_no_answer() {
        assert!(answer("PreToolUse", &[]).is_none());
    }

    fn pre(command: &str) -> Input {
        let raw = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": command, "description": "d", "timeout": 5000 },
        });
        Input::parse(&raw.to_string()).unwrap()
    }

    fn edit(start: usize, expect: &str, with: &str) -> Edit {
        Edit {
            start,
            end: start + expect.len(),
            expect: expect.into(),
            with: with.into(),
        }
    }

    #[test]
    fn applies_edits_only_where_they_fit() {
        let command = "a sed -i x; sed -i y";
        let both = [edit(2, "sed", "S"), edit(12, "sed", "S")];
        assert_eq!(apply_edits(command, &both).unwrap(), "a S -i x; S -i y");
        // Given in any order, and with nothing to change.
        let both = [edit(12, "sed", "S"), edit(2, "sed", "S")];
        assert_eq!(apply_edits(command, &both).unwrap(), "a S -i x; S -i y");
        assert_eq!(apply_edits(command, &[]).unwrap(), command);
        // Not what the edit expects, past the end, overlapping.
        assert!(apply_edits(command, &[edit(3, "sed", "S")]).is_none());
        assert!(apply_edits(command, &[edit(18, "sed", "S")]).is_none());
        assert!(apply_edits(command, &[edit(2, "sed", "S"), edit(2, "sed", "T")]).is_none());
        // Not on a character.
        assert!(apply_edits("日本", &[edit(1, "x", "y")]).is_none());
    }

    #[test]
    fn answers_with_the_changed_input_and_no_decision() {
        let found = [Finding::rewrite(
            "r",
            "note",
            vec![edit(0, "sed", "sed-keep-eol")],
        )];
        let out = answer_for(&pre("sed -i x f"), &found).unwrap();
        let specific = &out["hookSpecificOutput"];
        assert_eq!(specific["hookEventName"], "PreToolUse");
        assert_eq!(specific["additionalContext"], "note");
        assert!(specific.get("permissionDecision").is_none());
        assert_eq!(
            specific["updatedInput"],
            json!({ "command": "sed-keep-eol -i x f", "description": "d", "timeout": 5000 })
        );
    }

    #[test]
    fn a_stop_wins_over_a_rewrite_and_its_note() {
        let found = [
            Finding::rewrite("r", "note", vec![edit(0, "sed", "S")]),
            Finding::new("d", Kind::Deny, "no"),
            Finding::new("c", Kind::Context, "other note"),
        ];
        let out = answer_for(&pre("sed -i x f"), &found).unwrap();
        let specific = &out["hookSpecificOutput"];
        assert_eq!(specific["permissionDecision"], "deny");
        assert_eq!(specific["additionalContext"], "other note");
        assert!(specific.get("updatedInput").is_none());
    }

    #[test]
    fn edits_that_do_not_fit_stop_the_call() {
        let found = [
            Finding::rewrite("a", "x", vec![edit(0, "sed", "S")]),
            Finding::rewrite("b", "y", vec![edit(0, "sed", "T")]),
        ];
        let out = answer_for(&pre("sed -i x f"), &found).unwrap();
        let specific = &out["hookSpecificOutput"];
        assert_eq!(specific["permissionDecision"], "deny");
        assert!(specific.get("updatedInput").is_none());
        let reason = specific["permissionDecisionReason"].as_str().unwrap();
        assert!(reason.contains("[a]") && reason.contains("[b]"), "{reason}");
    }

    #[test]
    fn only_a_pre_tool_use_is_rewritten() {
        let raw = json!({ "hook_event_name": "PostToolUse", "tool_input": { "command": "sed" } });
        let post = Input::parse(&raw.to_string()).unwrap();
        let found = [Finding::rewrite("r", "note", vec![edit(0, "sed", "S")])];
        let out = answer_for(&post, &found).unwrap();
        assert!(out["hookSpecificOutput"].get("updatedInput").is_none());
    }
}
