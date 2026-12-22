//! commit-pathspec-guard (PreToolUse, Bash and PowerShell).
//!
//! `git commit -- <path>` takes the file from the working tree, not from the
//! index, so lines staged on their own (`git stage-own-edit`) stop mattering,
//! and the uncommitted lines another session left in the same file go in
//! too. The call is let through when every path is one file, named as it is
//! (no folder, no glob, no pathspec magic; a file whose name holds `[` counts
//! when git matches no other file with it) and each file is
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
use std::path::{Path, PathBuf};

use super::git_add_own::{Tracked, named_file, states_of, words};
use super::stage_own_edit::{
    as_last_edited, copy_in, copy_store, git, mark_key, own_mark, path_hash,
};
use crate::input::Input;
use crate::once;
use crate::output::Finding;
use crate::repo::parts_with_dirs_in;
use crate::shell::{Dialect, without_redirects};
use crate::text::windows_path;

const ID: &str = "commit-pathspec-guard";

/// The paths a `git … commit … -- <paths>` part names; None when the part
/// is not one (or names no path after `--`). Options before `commit`
/// (`-C <dir>`, `-c <key=value>`) are passed over, and a redirection
/// (`2>&1`, `<<'EOF'`) is no path.
fn pathspec(head: &str, dialect: Dialect) -> Option<Vec<String>> {
    let words = words(&without_redirects(head, dialect));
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

/// Whether git may take `path`, the name of a file, for other files too: as
/// a pattern, `app/[id]/page.tsx` also names `app/i/page.tsx`.
fn matches_more(dir: &str, path: &str) -> bool {
    path.contains('[')
        && git(
            Path::new(&windows_path(dir)),
            &["ls-files", "--", &windows_path(path)],
        )
        .is_none_or(|files| files.lines().count() > 1)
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
        let Some(paths) = pathspec(&head, dialect) else {
            continue;
        };
        for path in paths {
            match named_file(&dir, &path) {
                Some(file) if !matches_more(&dir, &path) => files.push(file),
                _ => stop = true,
            }
        }
    }
    if files.is_empty() && !stop {
        return Vec::new();
    }
    if !stop {
        // Where each repository keeps the copies, asked once.
        let mut stores: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        for (file, state) in files.iter().zip(states_of(input, &files)) {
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
        let paths = |head: &str| pathspec(head, Dialect::Bash);
        assert_eq!(
            paths("git commit -m 'a -- b' -- x.md 'y z.md'"),
            Some(vec!["x.md".to_string(), "y z.md".to_string()])
        );
        assert_eq!(
            paths("git -C d -c core.x=1 commit --amend -- x.md"),
            Some(vec!["x.md".to_string()])
        );
        for redirected in [
            "git commit -m x -- a.md 2>&1",
            "git commit -m x -- a.md > /dev/null",
            "git commit -m x -- a.md >/dev/null 2>&1",
            "git commit -m x -- a.md &> 'the log'",
            "git commit -m x -- 2> log a.md",
            "git commit -F - -- a.md <<'EOF'",
            "git commit -F - -- a.md < msg",
        ] {
            assert_eq!(paths(redirected), Some(vec!["a.md".to_string()]));
        }
        assert_eq!(
            paths("git commit -- 'a>b.md' part2>log"),
            Some(vec!["a>b.md".to_string(), "part2".to_string()])
        );
        assert_eq!(paths("git commit -m x -- 2>&1"), None);
        assert_eq!(
            pathspec("git commit -m x -- a.md *> $null", Dialect::PowerShell),
            Some(vec!["a.md".to_string()])
        );
        assert_eq!(paths("git commit -m 'a -- b'"), None);
        assert_eq!(paths("git commit -m x --"), None);
        assert_eq!(paths("git log -- x.md"), None);
        assert_eq!(paths("echo git commit -- x.md"), None);
    }
}
