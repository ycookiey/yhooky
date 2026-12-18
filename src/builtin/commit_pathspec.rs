//! commit-pathspec-guard (PreToolUse, Bash and PowerShell).
//!
//! `git commit -- <path>` takes the file from the working tree, not from the
//! index, so lines staged on their own (`git stage-own-edit`) stop mattering,
//! and the uncommitted lines another session left in the same file go in
//! too. The call is let through when every path is one file, named as it is
//! (no folder, no glob, no pathspec magic) and each file is
//!
//! - as in HEAD,
//! - not tracked by git yet, or
//! - as this session's last edit left it (the own mark and hash of
//!   stage-own-edit-reminder, which also remembers what a Bash command
//!   changed),
//!
//! and none has a copy kept by `git stage-own-edit begin`. Anything else is
//! stopped once per session and command, as a rule with `deny-once` stops
//! it: the same command sent again goes through.

use std::collections::HashMap;
use std::path::PathBuf;

use super::git_add_own::{Tracked, named_file, states_of, words};
use super::stage_own_edit::{as_last_edited, copy_in, copy_store, mark_key, own_mark, path_hash};
use crate::input::Input;
use crate::once;
use crate::output::Finding;
use crate::repo::parts_with_dirs_in;
use crate::shell::Dialect;

const ID: &str = "commit-pathspec-guard";

/// The paths a `git … commit … -- <paths>` part names; None when the part
/// is not one (or names no path after `--`). Options before `commit`
/// (`-C <dir>`, `-c <key=value>`) are passed over.
fn pathspec(head: &str) -> Option<Vec<String>> {
    let words = words(head);
    let mut rest = words.iter();
    if !matches!(rest.next().map(String::as_str), Some("git" | "git.exe")) {
        return None;
    }
    loop {
        match rest.next().map(String::as_str) {
            Some("-C" | "-c") => {
                rest.next();
            }
            Some(w) if w.starts_with('-') => {}
            Some("commit") => break,
            _ => return None,
        }
    }
    let paths: Vec<String> = rest.skip_while(|w| *w != "--").skip(1).cloned().collect();
    (!paths.is_empty()).then_some(paths)
}

pub fn run(input: &Input) -> Vec<Finding> {
    let dialect = match input.tool().as_str() {
        "Bash" => Dialect::Bash,
        "PowerShell" => Dialect::PowerShell,
        _ => return Vec::new(),
    };
    if input.event() != "PreToolUse" {
        return Vec::new();
    }
    let command = input.command();
    if !command.contains("commit") || !command.contains("--") {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stop = false;
    for (dir, head) in parts_with_dirs_in(&command, &input.cwd(), dialect) {
        let Some(paths) = pathspec(&head) else {
            continue;
        };
        for path in paths {
            match named_file(&dir, &path) {
                Some(file) => files.push(file),
                None => stop = true,
            }
        }
    }
    if files.is_empty() && !stop {
        return Vec::new();
    }
    if !stop {
        // Where each repository keeps the copies, asked once.
        let mut stores: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        for (file, state) in files.iter().zip(states_of(&files)) {
            // Not tracked (or no repository): git takes a new file as it is.
            let Some(Tracked {
                top,
                rel,
                unchanged,
            }) = state
            else {
                continue;
            };
            let store = stores
                .entry(top.clone())
                .or_insert_with(|| copy_store(&top));
            let begun = store.as_ref().is_some_and(|store| {
                copy_in(store, &path_hash(&rel), &input.text("session_id")).is_file()
            });
            let own = unchanged || as_last_edited(&own_mark(input, &mark_key(&top, &rel)), file);
            if begun || !own {
                stop = true;
                break;
            }
        }
    }
    if !stop {
        return Vec::new();
    }
    vec![once::deny_once(input, ID, &command, MESSAGE)]
}

const MESSAGE: &str = "git commit -- <path> は index ではなく作業ツリーの内容を丸ごと commit する。部分 stage(git stage-own-edit)は無視され、同じ file の他の session の未コミットの行も含まれる。部分 stage したなら path の指定を削除し、git diff --cached --name-only で確認して git commit する。file の変更が全部自分のものなら同じコマンドを再実行すれば通る。";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_paths_after_the_double_dash() {
        let paths = |head: &str| pathspec(head);
        assert_eq!(
            paths("git commit -m 'a -- b' -- x.md 'y z.md'"),
            Some(vec!["x.md".to_string(), "y z.md".to_string()])
        );
        assert_eq!(
            paths("git -C d -c core.x=1 commit --amend -- x.md"),
            Some(vec!["x.md".to_string()])
        );
        assert_eq!(paths("git commit -m 'a -- b'"), None);
        assert_eq!(paths("git commit -m x --"), None);
        assert_eq!(paths("git log -- x.md"), None);
        assert_eq!(paths("echo git commit -- x.md"), None);
    }
}
