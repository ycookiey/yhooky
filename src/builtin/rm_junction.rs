//! rm-junction-guard (PreToolUse, Bash).
//!
//! pnpm's node_modules holds junctions (Windows links), and Git Bash's
//! `rm -r` can follow them and delete what they point to (the checkout a
//! `link:` dependency names). A recursive rm whose target is, or holds
//! within three levels, a node_modules folder is refused, pointing to
//! `cmd //c "rmdir /s /q ..."`, which removes only the link. The commands
//! and the folder each runs in are those src/shell.rs and src/repo.rs read,
//! so an rm in a commit message is none, and a target is looked for where
//! the `cd` before it leads. Targets whose place cannot be read (variables,
//! globs, backquotes) are let through. Text that `eval`, `trap` or a shell
//! at the end of a pipe runs is read as well; text given to another program
//! (`ssh`, `python -c`) is not.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::git_add_own::names_program;
use crate::docs;
use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::repo::{parts_with_dirs, resolve};
use crate::shell::{Dialect, split_words, unquoted_in, without_redirects};
use crate::text::windows_path;

const ID: &str = "rm-junction-guard";

/// Whether `dir` is, or holds within `depth` levels, a folder named
/// node_modules. Links are not followed, as `find` does not follow them.
fn holds_node_modules(dir: &Path, depth: usize) -> bool {
    if dir.file_name().is_some_and(|n| n == "node_modules") {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let is_dir = entry
            .file_type()
            .is_ok_and(|t| t.is_dir() && !t.is_symlink());
        is_dir && holds_node_modules(&entry.path(), depth - 1)
    })
}

fn is_real_dir(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_dir())
}

/// What a recursive `rm` removes, as named; nothing for another command or
/// an rm that is not recursive.
fn removed(head: &str) -> Vec<String> {
    let words = split_words(&without_redirects(head, Dialect::Bash), " ()&;'\"");
    let mut words = words.into_iter();
    // `\rm` and `/bin/rm` are rm too.
    if !words.next().is_some_and(|word| names_program(&word, "rm")) {
        return Vec::new();
    }
    let mut is_recursive = false;
    let mut options_end = false;
    let mut targets = Vec::new();
    for word in words {
        if options_end || !word.starts_with('-') {
            targets.push(word);
        } else if word == "--" {
            options_end = true;
        } else if word == "--recursive" {
            is_recursive = true;
        } else if !word.starts_with("--") {
            is_recursive |= word.contains(['r', 'R']);
        }
    }
    if is_recursive { targets } else { Vec::new() }
}

/// `word` and, when it lists names in braces (`app/{dist,node_modules}`),
/// what they stand for. The word itself stays, as it may have been quoted.
fn expanded(word: &str) -> Vec<String> {
    /// More words than this are not looked at.
    const MOST: usize = 64;
    let mut words = vec![word.to_string()];
    let mut at = 0;
    while at < words.len() && words.len() < MOST {
        let named = in_first_braces(&words[at]);
        words.extend(named);
        at += 1;
    }
    words
}

/// `word` with its first list in braces replaced by each name in it.
fn in_first_braces(word: &str) -> Vec<String> {
    for (open, _) in word.match_indices('{') {
        let mut depth = 0;
        let mut from = open + 1;
        let mut names = Vec::new();
        for (i, c) in word[open..].char_indices().map(|(i, c)| (open + i, c)) {
            match c {
                '{' => depth += 1,
                ',' if depth == 1 => {
                    names.push(&word[from..i]);
                    from = i + 1;
                }
                '}' if depth == 1 => {
                    if names.is_empty() {
                        break;
                    }
                    names.push(&word[from..i]);
                    return names
                        .iter()
                        .map(|name| format!("{}{name}{}", &word[..open], &word[i + 1..]))
                        .collect();
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
    }
    Vec::new()
}

/// The folder `target` names from `dir`, if it is one and its place can be
/// read. When `dir` is not there (`cd missing; rm …`), the shell stayed
/// where it was, so `cwd` is looked in.
fn folder(cwd: &str, dir: &str, target: &str) -> Option<PathBuf> {
    if target.is_empty() || target.contains(['$', '*', '`']) {
        return None;
    }
    let dir = if is_real_dir(Path::new(&windows_path(dir))) {
        dir
    } else {
        cwd
    };
    let path = resolve(dir, target);
    // `resolve` keeps the folder for a name it cannot place.
    if path == dir {
        return None;
    }
    let path = PathBuf::from(windows_path(&path));
    is_real_dir(&path).then_some(path)
}

/// What `head` gives the shell to run as text: the words of `eval`, the
/// first one of `trap`, and what `echo` or `printf` prints when a shell in
/// the same command reads its script from stdin (`is_piped`).
fn script_in(head: &str, is_piped: bool) -> Option<String> {
    let mut words = split_words(head, " ()&;'\"").into_iter();
    match words.next()?.as_str() {
        "eval" => Some(words.collect::<Vec<_>>().join(" ")),
        "trap" => words.next(),
        "echo" | "printf" if is_piped => {
            let text = words.collect::<Vec<_>>().join(" ");
            Some(text.replace("\\n", "\n"))
        }
        _ => None,
    }
}

/// The first target of a recursive `rm` in `command`, run in `cwd`, that
/// holds node_modules. `depth` is how far text that is run as a command
/// (`script_in`) is followed.
fn found_in(command: &str, cwd: &str, depth: usize) -> Option<String> {
    /// A shell that reads its script from stdin.
    static STDIN_SHELL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:\S*/)?(?:ba|z|da)?sh(?:\s+-s)?(?:\s|$)").unwrap());
    /// A move to a folder that src/repo.rs does not follow.
    static MOVE_BACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)\b(?:cd\s+-|pushd|(?:pushd|popd)\s+[+-]\d+)\s*(?:$|[;&|)}])").unwrap()
    });
    let parts = parts_with_dirs(command, cwd);
    let is_piped = parts.iter().any(|(_, head)| STDIN_SHELL.is_match(head));
    // With one, the folder the call started in is looked at too.
    let is_unsure = MOVE_BACK.is_match(&unquoted_in(command, Dialect::Bash));
    for (dir, head) in &parts {
        for target in removed(head).iter().flat_map(|word| expanded(word)) {
            let holds = |dir: &str| {
                folder(cwd, dir, &target).is_some_and(|path| holds_node_modules(&path, 3))
            };
            if holds(dir) || is_unsure && holds(cwd) {
                return Some(target);
            }
        }
        if depth > 0
            && let Some(script) = script_in(head, is_piped)
            && let Some(target) = found_in(&script, dir, depth - 1)
        {
            return Some(target);
        }
    }
    None
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "PreToolUse" || input.tool() != "Bash" {
        return Vec::new();
    }
    let command = input.command();
    if !command.contains("rm") {
        return Vec::new();
    }
    let cwd = match input.cwd() {
        cwd if cwd.is_empty() => ".".to_string(),
        cwd => cwd,
    };
    let Some(target) = found_in(&command, &cwd, 2) else {
        return Vec::new();
    };
    let see = docs::pointer(
        "詳細 ",
        "git.md",
        " の「部分 stage の単独検証と worktree の後片付け」",
    );
    let reason = format!(
        "rm -r の対象 {target} は node_modules を含む。pnpm の node_modules の junction を rm がたどると、\
         link: 依存先(同じ階層の checkout 等)まで削除しうる。cmd //c \"rmdir /s /q C:\\\\path\" で削除する\
         (junction はリンクだけが削除される)。{see}"
    );
    vec![Finding::new(ID, Kind::Deny, reason)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_a_recursive_rm_removes() {
        assert_eq!(removed("rm -rf a 'b c' d\\ e 2>&1"), ["a", "b c", "d e"]);
        assert_eq!(removed("/bin/rm a -r"), ["a"]);
        assert_eq!(removed("rm --recursive --force -- -a"), ["-a"]);
        assert_eq!(removed(r"rm -r C:\a\b"), [r"C:\a\b"]);
        assert!(removed("rm -f a").is_empty());
        assert!(removed("rm -- -r a").is_empty());
        assert!(removed("echo rm -r a").is_empty());
    }

    #[test]
    fn lists_what_braces_stand_for() {
        assert_eq!(expanded("a/{b,c}/d"), ["a/{b,c}/d", "a/b/d", "a/c/d"]);
        assert!(expanded("{a,{b,c}}").contains(&"c".to_string()));
        assert!(expanded("{a}{b,c}").contains(&"{a}c".to_string()));
        for word in ["a", "{}", "{a}", "{a,b", "a,b}"] {
            assert_eq!(expanded(word), [word]);
        }
        assert!(expanded(&"{a,b}".repeat(40)).len() <= 66);
    }
}
