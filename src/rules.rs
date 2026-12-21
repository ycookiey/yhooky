//! Rules written as data: "when this field of the input matches these
//! patterns, add this note or refuse". Read from every `*.toml` in the rule
//! folders, in file name order.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Deserialize;

use crate::input::Input;
use crate::once;
use crate::output::{Edit, Finding, Kind, apply_edits};
use crate::repo;
use crate::shell::{self, Dialect};
use crate::text::{any_line, comparable_path};

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RuleFile {
    /// Built-in checks (src/builtin) to run, by name.
    #[serde(default)]
    pub builtins: Vec<String>,
    #[serde(default)]
    pub rule: Vec<RuleDef>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RuleDef {
    pub id: String,
    /// The hook event: PreToolUse, PostToolUse, Stop, ...
    pub event: String,
    /// A pattern the tool's name must match (PreToolUse, PostToolUse).
    pub tools: Option<String>,
    /// The fields to read, as dotted paths; the first that is not empty.
    pub fields: Vec<String>,
    /// Changes to the text before matching: `slashes` turns `\` into `/`,
    /// `squeeze-slashes` turns runs of `/` into one.
    #[serde(default)]
    pub transform: Vec<String>,
    /// Patterns that must each match some line.
    #[serde(default)]
    pub all: Vec<String>,
    /// Patterns none of which may match any line.
    #[serde(default)]
    pub none: Vec<String>,
    /// Fields that must have these values, compared as `jq -r` prints them.
    #[serde(default)]
    pub equals: BTreeMap<String, String>,
    /// Further conditions, each on fields of its own; all must hold.
    #[serde(default)]
    pub also: Vec<AlsoDef>,
    /// Folders the command must work in (repo::dir, `git -C` first).
    #[serde(default)]
    pub repo_dir_in: Vec<String>,
    /// An environment variable that, when set, replaces `repo_dir_in`: the
    /// folders separated by spaces.
    pub repo_dir_in_env: Option<String>,
    /// A pattern the `origin` URL of that folder must match.
    pub repo_remote: Option<String>,
    /// context, context-once, deny, deny-once, block or rewrite-command.
    ///
    /// `rewrite-command` changes the name of a command in place instead of
    /// stopping the call (see `rewrite`). Its `all` and `none` are matched
    /// against one command at a time, as the shell runs it (src/shell.rs),
    /// not against the whole text. A command the rule finds but that cannot
    /// be changed in place (in quotes, after `xargs`, `sudo`, `wsl`, ...,
    /// in a shell started inside, or in PowerShell) is treated as `deny-once`
    /// treats it, with this rule's `message`.
    pub action: String,
    /// For rewrite-command: the command's name and what it becomes.
    pub rewrite: Option<RewriteDef>,
    /// For context-once and deny-once, what counts as meeting the rule
    /// again: `value` (the default), the same session and text read from
    /// `fields`; `session`, the same session whatever the text.
    pub once_per: Option<String>,
    /// The text. `{repo_dir}` is the folder; `{repo_name}` the last part of
    /// its `origin` URL, without `.git`.
    pub message: String,
    /// Of the rules sharing a group, only the first that matches counts.
    pub group: Option<String>,
}

/// What a rewrite-command rule changes: the command word `from` becomes
/// `to`, nothing else in the command.
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RewriteDef {
    pub from: String,
    pub to: String,
    /// Added to the note that says the command was changed.
    pub note: Option<String>,
}

/// A condition on other fields than the rule's own `fields`: a rule that
/// reads the text written to a file can also look at the file's path.
/// A field that is missing reads as empty, so `none` holds and a pattern in
/// `all` does not.
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct AlsoDef {
    /// The fields to read, as dotted paths; the first that is not empty.
    pub fields: Vec<String>,
    /// As the rule's `transform`.
    #[serde(default)]
    pub transform: Vec<String>,
    /// Patterns that must each match some line.
    #[serde(default)]
    pub all: Vec<String>,
    /// Patterns none of which may match any line.
    #[serde(default)]
    pub none: Vec<String>,
}

#[derive(Default)]
pub struct Rules {
    pub builtins: Vec<String>,
    pub rules: Vec<RuleDef>,
    /// Files and rules that could not be read, with why.
    pub problems: Vec<String>,
}

impl Rules {
    /// A folder that does not exist is skipped: a project need not have
    /// rules. An empty path is a problem, though reading it fails the same
    /// way, and so is any other failure.
    pub fn load(dirs: &[PathBuf]) -> Self {
        let mut rules = Rules::default();
        for dir in dirs {
            if dir.as_os_str().is_empty() {
                rules.problems.push("a rule folder is an empty path".into());
                continue;
            }
            let entries = match fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    rules.problems.push(format!("{}: {e}", dir.display()));
                    continue;
                }
            };
            let mut files: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "toml"))
                .collect();
            files.sort();
            for file in files {
                rules.add_file(&file);
            }
        }
        rules
    }

    fn add_file(&mut self, file: &Path) {
        let mut problems = Vec::new();
        let parsed = fs::read_to_string(file)
            .map_err(|e| e.to_string())
            .and_then(|text| {
                toml::from_str::<RuleFile>(&text)
                    .or_else(|_| read_in_parts(&text, &mut problems))
                    .map_err(|e| e.to_string())
            });
        match parsed {
            Ok(parsed) => {
                for name in parsed.builtins {
                    if !self.builtins.contains(&name) {
                        self.builtins.push(name);
                    }
                }
                for rule in parsed.rule {
                    match check(&rule) {
                        Ok(()) => self.rules.push(rule),
                        Err(why) => problems.push(format!("{}: {why}", rule.id)),
                    }
                }
            }
            Err(why) => problems.push(why),
        }
        for why in problems {
            self.problems.push(format!("{}: {why}", file.display()));
        }
    }

    /// The rules that are read but cannot do what they say, for `yhooky
    /// check`: `problems`, for an action that has no effect at its event or
    /// an event written in another case, and `notes`, for an event not known
    /// here (Claude Code may have added it). Each line starts with the
    /// rule's id. A hook runs these rules as they are.
    pub fn doubts(&self) -> Doubts {
        let mut doubts = Doubts::default();
        for rule in &self.rules {
            let event = rule.event.as_str();
            if EVENTS.contains(&event) {
                if let Some(why) = without_effect(event, &rule.action) {
                    doubts.problems.push(format!("{}: {why}", rule.id));
                }
            } else if let Some(meant) = EVENTS.iter().find(|e| e.eq_ignore_ascii_case(event)) {
                doubts.problems.push(format!(
                    "{}: event {event} never comes; the event is {meant}",
                    rule.id
                ));
            } else {
                doubts
                    .notes
                    .push(format!("{}: event {event} is not one known here", rule.id));
            }
        }
        doubts
    }

    /// What the rules for `input`'s event find, in order.
    pub fn run(&self, input: &Input) -> Vec<Finding> {
        let event = input.event();
        let mut found = Vec::new();
        let mut groups_done: Vec<&str> = Vec::new();
        let repo = Repo::default();
        for rule in self.rules.iter().filter(|r| r.event == event) {
            if rule
                .group
                .as_deref()
                .is_some_and(|g| groups_done.contains(&g))
            {
                continue;
            }
            if let Some(finding) = evaluate(rule, input, &repo) {
                if let Some(group) = &rule.group {
                    groups_done.push(group);
                }
                found.push(finding);
            }
        }
        found
    }
}

/// What [`Rules::doubts`] finds.
#[derive(Default)]
pub struct Doubts {
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

/// The events Claude Code gives hooks (<https://code.claude.com/docs/en/hooks>),
/// and the one `yhooky text-lint` gives.
const EVENTS: [&str; 36] = [
    "SessionStart",
    "Setup",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "PreSkillShellCommand",
    "PreToolUse",
    "PermissionRequest",
    "PermissionDenied",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "Notification",
    "MessageDisplay",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
    "Stop",
    "StopFailure",
    "Interrupt",
    "TeammateIdle",
    "InstructionsLoaded",
    "ConfigChange",
    "CwdChanged",
    "DirectoryAdded",
    "FileChanged",
    "WorktreeCreate",
    "WorktreeRemove",
    "PreCompact",
    "PostCompact",
    "PreModelSwitch",
    "PostModelSwitch",
    "Elicitation",
    "ElicitationResult",
    "SessionEnd",
    crate::text_lint::EVENT,
];

/// Why a rule with `action` cannot do what it says at `event`, going by the
/// answer given there ([`crate::output::answer`]): a call is refused only
/// before it runs, and only a Stop is blocked.
fn without_effect(event: &str, action: &str) -> Option<String> {
    let takes = match event {
        crate::text_lint::EVENT => return None,
        "PreToolUse" => "context, context-once, deny, deny-once or rewrite-command",
        "Stop" | "SubagentStop" => "block, context or context-once",
        _ => "context or context-once",
    };
    let taken = takes.split([',', ' ']).any(|word| word == action);
    (!taken).then(|| format!("action {action} does not work at {event}, which takes {takes}"))
}

/// A rule file that does not read as a whole, read one rule at a time: what
/// cannot be read (a key that is not known, one that is missing) is left
/// out with a line in `problems`, and the rest still counts. An error when
/// the text is not TOML.
fn read_in_parts(text: &str, problems: &mut Vec<String>) -> Result<RuleFile, toml::de::Error> {
    let mut read = RuleFile::default();
    for (key, value) in toml::from_str::<toml::Table>(text)? {
        let items = match value {
            toml::Value::Array(items) if key == "builtins" || key == "rule" => items,
            _ if key == "builtins" || key == "rule" => {
                problems.push(format!("{key} is not an array"));
                continue;
            }
            _ => {
                problems.push(format!("unknown field `{key}`"));
                continue;
            }
        };
        for (at, item) in items.into_iter().enumerate() {
            if key == "builtins" {
                match item {
                    toml::Value::String(name) => read.builtins.push(name),
                    other => problems.push(format!("builtins: {other} is not a name")),
                }
                continue;
            }
            let name = match item.get("id").and_then(toml::Value::as_str) {
                Some(id) => id.to_string(),
                None => format!("rule {}", at + 1),
            };
            match item.try_into::<RuleDef>() {
                Ok(rule) => read.rule.push(rule),
                Err(why) => problems.push(format!("{name}: {}", why.to_string().trim_end())),
            }
        }
    }
    Ok(read)
}

/// A rule's patterns compile and its action is known.
fn check(rule: &RuleDef) -> Result<(), String> {
    for pattern in rule
        .tools
        .iter()
        .chain(&rule.all)
        .chain(&rule.none)
        .chain(rule.repo_remote.iter())
        .chain(rule.also.iter().flat_map(|a| a.all.iter().chain(&a.none)))
    {
        Regex::new(pattern).map_err(|e| e.to_string())?;
    }
    kind(&rule.action).ok_or_else(|| format!("unknown action {}", rule.action))?;
    for t in rule
        .transform
        .iter()
        .chain(rule.also.iter().flat_map(|a| &a.transform))
    {
        if t != "slashes" && t != "squeeze-slashes" {
            return Err(format!("unknown transform {t}"));
        }
    }
    if rule.fields.is_empty() {
        return Err("no fields".into());
    }
    for also in &rule.also {
        if also.fields.is_empty() {
            return Err("also: no fields".into());
        }
        if also.all.is_empty() && also.none.is_empty() {
            return Err("also: no patterns (all or none)".into());
        }
    }
    if let Some(per) = &rule.once_per {
        if per != "value" && per != "session" {
            return Err(format!("unknown once_per {per}"));
        }
        if !rule.action.ends_with("-once") && rule.action != REWRITE {
            return Err(format!(
                "once_per needs action context-once, deny-once or rewrite-command (got {})",
                rule.action
            ));
        }
    }
    match (&rule.rewrite, rule.action == REWRITE) {
        (Some(rewrite), true) => {
            let word = |w: &str| {
                !w.is_empty()
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))
                    && !w.starts_with('-')
            };
            if !word(&rewrite.from) || !word(&rewrite.to) {
                return Err("rewrite: from and to must each be one command name".into());
            }
            if rule.all.is_empty() {
                return Err("rewrite-command needs patterns in all".into());
            }
            if rule.fields != ["tool_input.command"] || !rule.transform.is_empty() {
                return Err(
                    "rewrite-command reads the command only: fields = [\"tool_input.command\"], no transform"
                        .into(),
                );
            }
        }
        (None, true) => return Err("rewrite-command needs rewrite = { from, to }".into()),
        (Some(_), false) => return Err("rewrite needs action rewrite-command".into()),
        (None, false) => {}
    }
    Ok(())
}

const REWRITE: &str = "rewrite-command";

fn kind(action: &str) -> Option<Kind> {
    match action {
        // context-once adds the note only the first time (see `evaluate`).
        "context" | "context-once" => Some(Kind::Context),
        // Deny the first time, a note after (see `evaluate`). A command that
        // rewrite-command cannot change in place is treated so.
        "deny" | "deny-once" | REWRITE => Some(Kind::Deny),
        "block" => Some(Kind::Block),
        _ => None,
    }
}

/// For `deny-once` and `context-once`: whether this session meets this rule
/// for the first time, with this text unless `once_per` is `session`.
fn first_meeting(rule: &RuleDef, input: &Input, text: &str) -> bool {
    let dir = once::state_dir("RULE_ONCE_STATE_DIR", "claude-rule-once");
    let session = input.text("session_id");
    let key = if rule.once_per.as_deref() == Some("session") {
        // No line for the text, so no text can give the same key.
        format!("{session}\n{}", rule.id)
    } else {
        format!("{session}\n{}\n{text}", rule.id)
    };
    once::first_time(&dir, &key)
}

/// The folder and remote, found once and only when a rule needs them.
#[derive(Default)]
struct Repo {
    dir: OnceCell<String>,
    origin: OnceCell<String>,
}

impl Repo {
    fn dir(&self, input: &Input) -> &str {
        self.dir.get_or_init(|| repo::dir(input, repo::First::GitC))
    }

    fn origin(&self, input: &Input) -> &str {
        self.origin.get_or_init(|| repo::origin(self.dir(input)))
    }
}

fn is_match(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).is_ok_and(|re| any_line(&re, text))
}

/// The first of `fields` that is not empty, after the changes in `transform`.
fn read(input: &Input, fields: &[String], transform: &[String]) -> String {
    let mut text = input.first_text(fields);
    for t in transform {
        text = match t.as_str() {
            "slashes" => text.replace('\\', "/"),
            _ => squeeze_slashes(&text),
        };
    }
    text
}

/// Whether each pattern of `all` matches some line of `text` and none of
/// `none` matches any.
fn holds(all: &[String], none: &[String], text: &str) -> bool {
    all.iter().all(|p| is_match(p, text)) && !none.iter().any(|p| is_match(p, text))
}

fn evaluate(rule: &RuleDef, input: &Input, repo: &Repo) -> Option<Finding> {
    if let Some(tools) = &rule.tools
        && !Regex::new(tools).is_ok_and(|re| re.is_match(&input.tool()))
    {
        return None;
    }
    for (field, want) in &rule.equals {
        // `text` gives a `false` as "", which `equals = ""` goes by.
        let is_false = want == "false" && input.get(field) == Some(&serde_json::Value::Bool(false));
        if input.text(field) != *want && !is_false {
            return None;
        }
    }
    let text = read(input, &rule.fields, &rule.transform);
    let plan = rule
        .rewrite
        .as_ref()
        .map(|rewrite| plan_rewrite(rule, rewrite, input, &text));
    let found = match &plan {
        Some(plan) => *plan != Plan::Miss,
        None => holds(&rule.all, &rule.none, &text),
    };
    if !found {
        return None;
    }
    for also in &rule.also {
        let other = read(input, &also.fields, &also.transform);
        if !holds(&also.all, &also.none, &other) {
            return None;
        }
    }
    let from_env = rule
        .repo_dir_in_env
        .as_ref()
        .and_then(|name| std::env::var(name).ok());
    let dirs: Vec<String> = match &from_env {
        Some(list) => list.split_whitespace().map(String::from).collect(),
        None => rule.repo_dir_in.clone(),
    };
    if !dirs.is_empty() {
        let here = comparable_path(repo.dir(input));
        if !dirs.iter().any(|d| comparable_path(d) == here) {
            return None;
        }
    }
    let mut repo_name = String::new();
    if let Some(pattern) = &rule.repo_remote {
        let origin = repo.origin(input);
        if !Regex::new(pattern).is_ok_and(|re| re.is_match(origin)) {
            return None;
        }
        let last = origin.rsplit('/').next().unwrap_or(origin);
        repo_name = last.strip_suffix(".git").unwrap_or(last).to_string();
    }
    let mut message = rule.message.clone();
    if message.contains("{repo_dir}") {
        message = message.replace("{repo_dir}", repo.dir(input));
    }
    message = message.replace("{repo_name}", &repo_name);
    if let (Some(Plan::Edits(edits)), Some(rewrite)) = (plan, &rule.rewrite) {
        let note = format!(
            "コマンドの `{}` {} か所を `{}` に書き換えて実行した。{} [{}]",
            rewrite.from,
            edits.len(),
            rewrite.to,
            rewrite.note.as_deref().unwrap_or(""),
            rule.id
        );
        return Some(Finding::rewrite(&rule.id, note, edits));
    }
    if rule.action == "context-once" {
        // A reminder repeated on every matching call takes room in Claude's
        // context window each time; reading it once per session and text (or
        // once per session, see `once_per`) is enough.
        return first_meeting(rule, input, &text)
            .then(|| Finding::new(&rule.id, Kind::Context, message));
    }
    // A note reaches Claude only with the tool's result, so a rule about
    // something that cannot be taken back (a message sent) stops the first
    // call instead, and lets the same call through when sent again.
    if rule.action == "deny-once" || rule.action == REWRITE {
        let first = first_meeting(rule, input, &text);
        return Some(once::denied_once(&rule.id, first, &message));
    }
    Some(Finding::new(&rule.id, kind(&rule.action)?, message))
}

/// What a rewrite-command rule finds in a command.
#[derive(Debug, PartialEq)]
enum Plan {
    /// Nothing the rule is about.
    Miss,
    /// Found, but not where the command's name can be changed.
    Unchanged,
    /// Found, and these changes make it as the rule wants.
    Edits(Vec<Edit>),
}

/// Matches the rule's patterns against each command the shell runs in
/// `text`, and plans the change of each one found. Every doubt makes the
/// plan [`Plan::Unchanged`], which is stopped as `deny-once` stops: a
/// command found that is not the rule's own word at a place the shell
/// reads it (`xargs sed -i`, `wsl sed -i`, a quote, a shell started inside),
/// and a match left in the whole command once the changes are made.
fn plan_rewrite(rule: &RuleDef, rewrite: &RewriteDef, input: &Input, text: &str) -> Plan {
    let by_text = || {
        if holds(&rule.all, &rule.none, text) {
            Plan::Unchanged
        } else {
            Plan::Miss
        }
    };
    // PowerShell is read by other rules than the shell's, and its commands
    // are not renamed here.
    if input.tool() == "PowerShell" || !text.contains(&rewrite.from) {
        return by_text();
    }
    let runs = shell::runs_of(text, Dialect::Bash);
    let mut edits = Vec::new();
    for run in &runs {
        if !holds(&rule.all, &rule.none, &run.text) {
            continue;
        }
        match run.at() {
            Some(at) if run.text.split_whitespace().next() == Some(rewrite.from.as_str()) => edits
                .push(Edit {
                    start: at,
                    end: at + rewrite.from.len(),
                    expect: rewrite.from.clone(),
                    with: rewrite.to.clone(),
                }),
            _ => return Plan::Unchanged,
        }
    }
    if edits.is_empty() {
        return by_text();
    }
    match apply_edits(text, &edits) {
        Some(changed) if !holds(&rule.all, &rule.none, &changed) => Plan::Edits(edits),
        _ => Plan::Unchanged,
    }
}

fn squeeze_slashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !(c == '/' && out.ends_with('/')) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(action: &str, once_per: Option<&str>) -> RuleDef {
        RuleDef {
            id: "r".into(),
            event: "PreToolUse".into(),
            tools: None,
            fields: vec!["tool_input.text".into()],
            transform: vec![],
            all: vec![],
            none: vec![],
            equals: BTreeMap::new(),
            also: vec![],
            repo_dir_in: vec![],
            repo_dir_in_env: None,
            repo_remote: None,
            action: action.into(),
            rewrite: None,
            once_per: once_per.map(String::from),
            message: "m".into(),
            group: None,
        }
    }

    #[test]
    fn once_per_is_checked() {
        assert!(check(&rule("context-once", None)).is_ok());
        assert!(check(&rule("context-once", Some("value"))).is_ok());
        assert!(check(&rule("deny-once", Some("session"))).is_ok());
        assert!(check(&rule("deny-once", Some("turn"))).is_err());
        assert!(check(&rule("context", Some("session"))).is_err());
    }

    #[test]
    fn rewrite_is_checked() {
        fn with(from: &str, to: &str, edit: fn(&mut RuleDef)) -> Result<(), String> {
            let mut r = rule("rewrite-command", None);
            r.fields = vec!["tool_input.command".into()];
            r.all = vec!["sed".into()];
            r.rewrite = Some(RewriteDef {
                from: from.into(),
                to: to.into(),
                note: None,
            });
            edit(&mut r);
            check(&r)
        }
        assert!(with("sed", "sed-keep-eol", |_| {}).is_ok());
        assert!(
            with("sed", "sed-keep-eol", |r| r.once_per =
                Some("session".into()))
            .is_ok()
        );
        assert!(with("sed", "sed keep", |_| {}).is_err());
        assert!(with("", "x", |_| {}).is_err());
        assert!(with("-sed", "x", |_| {}).is_err());
        assert!(with("sed", "x", |r| r.rewrite = None).is_err());
        assert!(with("sed", "x", |r| r.fields = vec!["tool_input.text".into()]).is_err());
        assert!(with("sed", "x", |r| r.transform = vec!["slashes".into()]).is_err());
        assert!(with("sed", "x", |r| r.all.clear()).is_err());
        assert!(with("sed", "x", |r| r.action = "deny-once".into()).is_err());
    }

    #[test]
    fn equals_false_is_a_false_that_is_given() {
        let holds = |want: &str, json: &str| {
            let mut r = rule("context", None);
            r.equals = BTreeMap::from([("on".to_string(), want.to_string())]);
            evaluate(&r, &Input::parse(json).unwrap(), &Repo::default()).is_some()
        };
        assert!(holds("false", r#"{"on":false}"#));
        assert!(holds("false", r#"{"on":"false"}"#));
        assert!(!holds("false", r#"{"on":true}"#));
        assert!(!holds("false", r#"{"on":null}"#));
        assert!(!holds("false", "{}"));
        assert!(holds("true", r#"{"on":true}"#));
        // "" is still what is false or not there.
        for json in [r#"{"on":false}"#, r#"{"on":null}"#, "{}"] {
            assert!(holds("", json), "{json}");
        }
    }

    fn also(fields: &[&str], all: &[&str], none: &[&str], transform: &[&str]) -> AlsoDef {
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        AlsoDef {
            fields: strings(fields),
            transform: strings(transform),
            all: strings(all),
            none: strings(none),
        }
    }

    #[test]
    fn also_is_checked() {
        let with = |a: AlsoDef| {
            let mut r = rule("context", None);
            r.also = vec![a];
            check(&r)
        };
        assert!(
            with(also(
                &["tool_input.file_path"],
                &[],
                &["[.]md$"],
                &["slashes"]
            ))
            .is_ok()
        );
        assert!(with(also(&[], &[], &["[.]md$"], &[])).is_err());
        assert!(with(also(&["tool_input.file_path"], &[], &[], &[])).is_err());
        assert!(with(also(&["tool_input.file_path"], &["("], &[], &[])).is_err());
        assert!(with(also(&["tool_input.file_path"], &["x"], &[], &["upper"])).is_err());
    }

    #[test]
    fn also_reads_other_fields() {
        let mut r = rule("context", None);
        r.all = vec!["日本語".into()];
        r.also = vec![also(
            &["tool_input.file_path"],
            &[],
            &["/scratchpad/", "[.]md$"],
            &["slashes"],
        )];
        let found = |json: &str| {
            let input = Input::parse(json).unwrap();
            evaluate(&r, &input, &Repo::default()).is_some()
        };
        assert!(found(
            r#"{"tool_input":{"text":"日本語","file_path":"C:\\r\\src\\a.tsx"}}"#
        ));
        assert!(!found(
            r#"{"tool_input":{"text":"日本語","file_path":"C:\\r\\scratchpad\\a.py"}}"#
        ));
        assert!(!found(
            r#"{"tool_input":{"text":"日本語","file_path":"C:\\r\\docs\\a.md"}}"#
        ));
        // The rule's own patterns still decide first.
        assert!(!found(
            r#"{"tool_input":{"text":"English","file_path":"C:\\r\\src\\a.tsx"}}"#
        ));
        assert!(found(r#"{"tool_input":{"text":"日本語"}}"#));
        r.also = vec![also(&["tool_input.file_path"], &["[.]tsx$"], &[], &[])];
        let input = Input::parse(r#"{"tool_input":{"text":"日本語"}}"#).unwrap();
        assert!(evaluate(&r, &input, &Repo::default()).is_none());
    }
}
