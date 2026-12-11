//! What the rules found, and the one answer Claude Code gets for them all.

use serde::Serialize;
use serde_json::{Value, json};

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub rule: String,
    pub kind: Kind,
    pub message: String,
}

impl Finding {
    pub fn new(rule: &str, kind: Kind, message: impl Into<String>) -> Self {
        Self {
            rule: rule.to_string(),
            kind,
            message: message.into(),
        }
    }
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
}
