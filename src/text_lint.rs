//! `yhooky text-lint <file>...`: checks files as text that will be sent or
//! published (a chat message, a pull request body, a screen's words), like a
//! linter in CI. A hook sees text only as a tool writes or sends it, and the
//! built-in word checks look at a written file only when it is a public
//! repository's README or HTML page or a document an agent reads; here the
//! file is read as outgoing text wherever it is.
//!
//! Each file is turned into an input of its own event, `TextLint`, with the
//! file's path in `tool_input.file_path` and its text in
//! `tool_input.content`, and goes through the same rule files and built-in
//! checks as a hook's input. A rule takes part by naming the event
//! (`event = "TextLint"`). The built-in word checks (wago-verb-reminder,
//! avoid-words-reminder), when a rule file turns them on, read it as they
//! read a pull request body (code and URLs left out) and only note what they
//! find; the other built-in checks ignore the event.

use std::path::Path;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::json;

use crate::input::Input;
use crate::output::Finding;
use crate::rules::Rules;
use crate::text::lines;

/// The event of the inputs made here.
pub const EVENT: &str = "TextLint";

/// The session id of this run's inputs: new for each run, so that a rule
/// with a `-once` action remembers a text only within one run.
static SESSION: LazyLock<String> = LazyLock::new(|| {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("text-lint-{}-{nanos}", std::process::id())
});

/// What the checks found in one file: each finding, with the numbers of the
/// lines of the text that the rule's `all` patterns match (empty for built-in
/// checks, whose message names what they found, and for a rule without
/// `all`).
pub struct Report {
    pub findings: Vec<(Finding, Vec<usize>)>,
}

/// The `TextLint` input for `text`, read from `path`: the event, this run's
/// session id, and the path and text under `tool_input`.
pub fn input_for(path: &str, text: &str) -> Option<Input> {
    let value = json!({
        "hook_event_name": EVENT,
        "session_id": SESSION.as_str(),
        "tool_input": { "file_path": path, "content": text },
    });
    Input::parse(&value.to_string())
}

/// The text of a file as it would be sent: decoded as UTF-8 (invalid bytes
/// replaced), without a byte order mark, with `\n` for line ends.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    let raw = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    Ok(text.replace("\r\n", "\n"))
}

/// Checks `text` (read from `path`) with `rules`.
pub fn check(path: &str, text: &str, rules: &Rules) -> Report {
    let Some(input) = input_for(path, text) else {
        return Report {
            findings: Vec::new(),
        };
    };
    let findings = crate::findings(&input, rules)
        .into_iter()
        .map(|finding| {
            let at = rules
                .rules
                .iter()
                .find(|r| r.id == finding.rule && r.event == EVENT)
                .map(|r| matching_lines(&r.all, text))
                .unwrap_or_default();
            (finding, at)
        })
        .collect();
    Report { findings }
}

/// The numbers (from 1) of the lines of `text` that any of `patterns`
/// matches. The patterns are matched against the whole text, without the
/// rule's `fields`, `transform` or `also`, so for a rule that reads another
/// field the lines may not be where it matched.
fn matching_lines(patterns: &[String], text: &str) -> Vec<usize> {
    let res: Vec<Regex> = patterns.iter().filter_map(|p| Regex::new(p).ok()).collect();
    if res.is_empty() {
        return Vec::new();
    }
    lines(text)
        .enumerate()
        .filter(|(_, line)| res.iter().any(|re| re.is_match(line)))
        .map(|(i, _)| i + 1)
        .collect()
}

/// The report as it is printed, one finding a paragraph: `path:2,5: [rule]`
/// (`path: [rule]` without line numbers), then the message.
pub fn format(path: &str, report: &Report) -> String {
    let mut out = String::new();
    for (finding, at) in &report.findings {
        let place = if at.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = at.iter().map(usize::to_string).collect();
            format!(":{}", list.join(","))
        };
        out.push_str(&format!(
            "{path}{place}: [{}]\n{}\n\n",
            finding.rule, finding.message
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::RuleDef;

    fn rule(id: &str, all: &[&str]) -> RuleDef {
        toml::from_str(&format!(
            "id = \"{id}\"\nevent = \"TextLint\"\nfields = [\"tool_input.content\"]\nall = [{}]\naction = \"context\"\nmessage = \"m\"",
            all.iter().map(|p| format!("'{p}'")).collect::<Vec<_>>().join(", ")
        ))
        .unwrap()
    }

    #[test]
    fn a_rule_naming_the_event_meets_the_text_with_its_lines() {
        let rules = Rules {
            rules: vec![rule("space", &["[ぁ-ん] [A-Za-z]"])],
            ..Default::default()
        };
        let report = check("draft.md", "一行目\nこれは AI の話\n三行目はAI時代", &rules);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].0.rule, "space");
        assert_eq!(report.findings[0].1, vec![2]);
    }

    #[test]
    fn a_rule_of_another_event_does_not_meet_it() {
        let mut other = rule("space", &["[ぁ-ん] [A-Za-z]"]);
        other.event = "PreToolUse".into();
        let rules = Rules {
            rules: vec![other],
            ..Default::default()
        };
        assert!(
            check("draft.md", "これは AI の話", &rules)
                .findings
                .is_empty()
        );
    }

    #[test]
    fn the_input_carries_the_path_the_text_and_this_runs_session() {
        let input = input_for("C:/x/draft.md", "本文").unwrap();
        assert_eq!(input.event(), EVENT);
        assert_eq!(input.text("tool_input.file_path"), "C:/x/draft.md");
        assert_eq!(input.text("tool_input.content"), "本文");
        assert!(input.text("session_id").starts_with("text-lint-"));
        assert_eq!(
            input.text("session_id"),
            input_for("b.md", "x").unwrap().text("session_id")
        );
    }

    #[test]
    fn the_report_names_the_file_the_lines_and_the_rule() {
        let report = Report {
            findings: vec![
                (
                    Finding::new("space", crate::output::Kind::Context, "msg"),
                    vec![2, 5],
                ),
                (
                    Finding::new("words", crate::output::Kind::Context, "w"),
                    vec![],
                ),
            ],
        };
        assert_eq!(
            format("a.md", &report),
            "a.md:2,5: [space]\nmsg\n\na.md: [words]\nw\n\n"
        );
    }
}
