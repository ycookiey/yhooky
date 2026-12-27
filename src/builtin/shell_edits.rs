//! What a shell command changed in the files it names, kept as this
//! session's own changes (a part of stage-own-edit-reminder, PreToolUse and
//! PostToolUse and PostToolUseFailure, Bash).
//!
//! stage-own-edit-reminder knows the files this session changed with Edit,
//! Write and MultiEdit: an own mark, with the hash of the file as the last
//! edit left it. A file changed from the shell (`sed -i`, `cp`, a
//! script) has no such mark, so `git add` of it and the next Edit stop for
//! changes that are this session's own.
//!
//! Before a Bash call that may write (not `ls`, `cat`, `grep`, `git diff`
//! and the like, which start no git), the tracked files its text names are
//! looked at, at most 20: those on the command line first (with the
//! variables the command sets itself filled in, src/vars.rs), then those
//! named in the scripts and code it runs (`script_files`). Each of them is
//! looked at: is the file as in HEAD, or as this session's
//! last edit left it (the mark's hash), or neither (the changes in it may be
//! another session's)? That is kept per `tool_use_id`. After the call, a
//! file whose content changed and that was one of the first two gets its
//! mark written with the new hash, as an Edit would; a file that was
//! neither gets nothing, and a mark that says `changed` stays.
//!
//! A call that ran longer than a minute (`duration_ms`) and a call that
//! ran in the background write nothing: the longer it ran, the likelier
//! another session changed the same file meanwhile. A file the command
//! changes without naming it, on the command line or in a script it can
//! read (a name put together from parts, a module the script imports), is
//! not looked at.
//!
//! Known weakness, accepted: a file the command names and does not change,
//! which another session changes while the call runs, gets this session's
//! mark. A script names more files than a command line, so more are exposed
//! to it, for as long as the call takes (at most a minute).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::git_add_own::{Tracked, named_file, states_of, words};
use super::script_files;
use super::stage_own_edit::{
    CHANGED, Home, as_last_edited, content_hash, mark_key, own_mark, session,
};
use crate::input::Input;
use crate::repo::runs_with_dirs;
use crate::shell::{self, Dialect};
use crate::vars;

/// How many files a call is looked at for.
const MAX_FILES: usize = 20;
/// A call that took longer than this many seconds is not trusted with a mark.
const LONG_SECS: u64 = 60;

/// What a file was before the call.
#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum Was {
    /// As in HEAD.
    Head,
    /// As this session's last edit left it.
    Own,
}

#[derive(Serialize, Deserialize)]
struct Seen {
    was: Was,
    /// The hash of the file's bytes before the call.
    content: String,
    file: String,
    /// The key of the file's own mark ([`mark_key`]).
    key: String,
}

#[derive(Serialize, Deserialize)]
struct Before {
    /// When the call was about to start, in seconds.
    at: u64,
    files: Vec<Seen>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Where what was seen before the call is kept, by the call's id; None
/// without an id.
fn kept(input: &Input) -> Option<PathBuf> {
    let id: String = input
        .text("tool_use_id")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    (!id.is_empty()).then(|| {
        std::env::temp_dir()
            .join("claude-shell-own-edit")
            .join(session(input))
            .join(id)
    })
}

/// Commands that read what they are given and write nothing, whatever the
/// arguments (a redirect is looked for apart).
const READ_ONLY: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "wc",
    "echo",
    "printf",
    "pwd",
    "cd",
    "test",
    "[",
    "stat",
    "file",
    "diff",
    "cmp",
    "which",
    "type",
    "tree",
    "sha1sum",
    "sha256sum",
    "md5sum",
    "date",
    "true",
    "false",
    "sleep",
    "jq",
    "realpath",
    "basename",
    "dirname",
    "du",
    "df",
    "whoami",
];

/// `git` subcommands that change no file in the working tree.
pub(super) const GIT_READ_ONLY: &[&str] = &[
    "diff",
    "log",
    "status",
    "show",
    "rev-parse",
    "ls-files",
    "blame",
    "shortlog",
    "describe",
    "cat-file",
    "ls-tree",
    "grep",
    "remote",
    "branch",
    "fetch",
    "merge-base",
    "rev-list",
    "show-ref",
    "config",
];

/// Whether one command (as [`runs_with_dirs`] gives it) only reads. A
/// wrong "no" costs one more look with git; a wrong "yes" leaves a change
/// unremembered, so that `git add` of it stops; what is not known to read
/// only counts as writing.
fn reads_only(head: &str) -> bool {
    static HARMLESS_REDIRECT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9]*>&[0-9-]|[0-9]*>>?\s*/dev/null").unwrap());
    let blanked = shell::unquoted(head);
    if HARMLESS_REDIRECT.replace_all(&blanked, " ").contains('>') {
        return false;
    }
    let words = words(head);
    let Some(first) = words.first() else {
        return true;
    };
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first);
    match name {
        "git" => {
            let mut rest = words[1..].iter();
            let sub = loop {
                match rest.next().map(String::as_str) {
                    Some("-C" | "-c") => {
                        rest.next();
                    }
                    Some(w) if w.starts_with('-') => {}
                    other => break other,
                }
            };
            sub.is_some_and(|sub| GIT_READ_ONLY.contains(&sub))
                && !words.iter().any(|w| w.starts_with("--output"))
        }
        // Without in-place editing, `sed` prints.
        "sed" => !words[1..].iter().any(|w| {
            w.starts_with("--in-place")
                || (w.starts_with('-') && !w.starts_with("--") && w.contains('i'))
        }),
        name => READ_ONLY.contains(&name),
    }
}

/// The path an argument names: after a redirect (`>f`, `2>>f`) and after
/// `=` in an option (`--file=f`).
fn operand(word: &str) -> &str {
    static REDIRECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]*[<>]+&?").unwrap());
    let word = REDIRECT.find(word).map_or(word, |m| &word[m.end()..]);
    match word.strip_prefix('-').and_then(|_| word.split_once('=')) {
        Some((_, value)) => value,
        None => word,
    }
}

/// Removes what was kept for a call more than a day ago: a call whose end
/// no hook saw (the session was closed, or the settings send only a
/// success to the hook) leaves it.
fn forget_old(dir: Option<&Path>) {
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let Some(entries) = dir.and_then(|dir| fs::read_dir(dir).ok()) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > DAY);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Before a Bash call: what the files it names were.
pub(super) fn before(input: &Input) {
    if input
        .get("tool_input.run_in_background")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return;
    }
    let (Some(record), command) = (kept(input), input.command()) else {
        return;
    };
    forget_old(record.parent());
    let command = vars::expand(&command);
    let parts = runs_with_dirs(&command, &input.cwd(), Dialect::Bash);
    let mut files: Vec<PathBuf> = Vec::new();
    let mut writes = false;
    'parts: for part in &parts {
        if reads_only(&part.run.text) {
            continue;
        }
        writes = true;
        for word in words(&part.run.text) {
            let Some(file) = named_file(&part.dir, operand(&word)) else {
                continue;
            };
            if !files.contains(&file) {
                files.push(file);
            }
            if files.len() >= MAX_FILES {
                break 'parts;
            }
        }
    }
    if writes && files.len() < MAX_FILES {
        for file in script_files::named(&parts) {
            if !files.contains(&file) {
                files.push(file);
            }
        }
    }
    if files.is_empty() {
        return;
    }
    let mut seen = Vec::new();
    for (file, state) in files.iter().zip(states_of(input, &files)) {
        let Some(Tracked {
            home: Home { top, .. },
            rel,
            unchanged,
        }) = state
        else {
            continue;
        };
        let key = mark_key(&top, &rel);
        let mark = own_mark(input, &key);
        if fs::read_to_string(&mark).is_ok_and(|recorded| recorded.trim() == CHANGED) {
            continue;
        }
        let was = if unchanged {
            Was::Head
        } else if as_last_edited(&mark, file) {
            Was::Own
        } else {
            continue;
        };
        let Some(content) = content_hash(file) else {
            continue;
        };
        seen.push(Seen {
            was,
            content,
            file: file.to_string_lossy().into_owned(),
            key,
        });
        if seen.len() >= MAX_FILES {
            break;
        }
    }
    if seen.is_empty() {
        return;
    }
    let before = Before {
        at: now(),
        files: seen,
    };
    if let (Some(parent), Ok(text)) = (record.parent(), serde_json::to_string(&before))
        && fs::create_dir_all(parent).is_ok()
    {
        let _ = fs::write(&record, text);
    }
}

/// After a Bash call: marks the files it changed that were not other
/// changes' (see the top). A call that failed (PostToolUseFailure, a command
/// that exits with an error) counts as one that ran: what it changed before
/// it failed is this session's change as much as what a command that went
/// on to succeed changed.
pub(super) fn after(input: &Input) {
    let Some(record) = kept(input) else {
        return;
    };
    let Ok(text) = fs::read_to_string(&record) else {
        return;
    };
    let _ = fs::remove_file(&record);
    let Ok(before) = serde_json::from_str::<Before>(&text) else {
        return;
    };
    // `duration_ms` leaves out the time of a permission prompt, which the
    // time between the two hooks does not.
    let long = match input.get("duration_ms").and_then(Value::as_u64) {
        Some(ms) => ms > LONG_SECS * 1000,
        None => now().saturating_sub(before.at) > LONG_SECS,
    };
    if long {
        return;
    }
    for seen in before.files {
        let file = Path::new(&seen.file);
        let Some(now) = content_hash(file) else {
            continue;
        };
        if now == seen.content {
            continue;
        }
        let mark = own_mark(input, &seen.key);
        let recorded = fs::read_to_string(&mark).ok();
        let recorded = recorded.as_deref().map(str::trim);
        let still = match seen.was {
            // The mark is the hash seen, or none or empty: this session's
            // edit began on the file as in HEAD.
            Was::Own => recorded == Some(seen.content.as_str()),
            Was::Head => recorded != Some(CHANGED),
        };
        if still
            && mark
                .parent()
                .is_some_and(|parent| fs::create_dir_all(parent).is_ok())
        {
            let _ = fs::write(&mark, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_what_only_reads() {
        for command in [
            "ls -la",
            "cat a.md b.md",
            "grep -rn x . 2>/dev/null",
            "git diff HEAD -- a.md",
            "git -C d log -3",
            "git -c core.x=1 status",
            "sed -n '1,5p' a.md",
            "echo hi 2>&1",
            "/usr/bin/cat a",
            "wc -l a.md",
        ] {
            assert!(reads_only(command), "{command}");
        }
        for command in [
            "sed -i s/a/b/ a.md",
            "sed -Ei s/a/b/ a.md",
            "sed --in-place=.bak s/a/b/ a.md",
            "sed-keep-eol s/a/b/ a.md",
            "cat a > b",
            "cat a >> b",
            "echo x >f",
            "git add a.md",
            "git checkout -- a.md",
            "git diff --output=out.txt",
            "cp a b",
            "python fix.py a.md",
            "tee a.md",
            "git",
        ] {
            assert!(!reads_only(command), "{command}");
        }
        // A `>` in quotes is text.
        assert!(reads_only("echo 'a > b'"));
    }

    #[test]
    fn reads_the_path_of_an_argument() {
        assert_eq!(operand("a.md"), "a.md");
        assert_eq!(operand(">a.md"), "a.md");
        assert_eq!(operand("2>>a.md"), "a.md");
        assert_eq!(operand("--file=a.md"), "a.md");
        assert_eq!(operand("-o=a.md"), "a.md");
        assert_eq!(operand("a=b.md"), "a=b.md");
    }
}
