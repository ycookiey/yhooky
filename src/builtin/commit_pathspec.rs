//! commit-pathspec-guard (PreToolUse, Bash and PowerShell).
//!
//! `git commit -- <path>` takes the file from the working tree, not from the
//! index, so lines staged on their own (`git stage-own-edit`) stop mattering,
//! and the uncommitted lines another session left in the same file go in
//! too. The call is let through when every file the paths take is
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
//!
//! A path may name a file, a folder or a glob. For a folder or a glob, git is
//! asked which files under it differ from HEAD (once for each folder the
//! command commits from), and each of them is judged. An unquoted glob, which
//! bash expands itself, is given to git together with `<glob>/*`, for the
//! folders it may expand to. In Bash, a variable the command sets itself is
//! filled in first (src/vars.rs). Stopped as something that cannot be known:
//! pathspec magic (`:(…)`, `:!`, `:/`), a path with `$`, backquotes, braces
//! or a glob with a backslash, a path that is neither a file nor a folder nor
//! a glob, a file that differs from HEAD and is gone or no longer in the
//! index, a git that fails, a folder or a glob that would take a new file
//! after a `git add` of more than files named one by one earlier in the same
//! command (`git add new && git commit -m x -- .`: the hook runs before the
//! add, and whose the untracked files are is not known), a folder or a glob
//! after another git command earlier in the same command that may change the
//! index or the files (`git stash pop`, `git apply`, `git checkout`; any but
//! one that only reads, `add`, `commit` and `push`), and a folder to
//! commit from that cannot be known:
//! named by a variable that is not filled in or by `$(…)` (`cd $R`, `git -C
//! "$(…)"`), or reached by `cd -`, `cd` alone or `popd +1` (in PowerShell,
//! only for a folder or a glob).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::git_add_own::{Tracked, added_paths, named_file, names_program, states_of, words};
use super::shell_edits::GIT_READ_ONLY;
use super::stage_own_edit::{Home, as_last_edited, copy_in, mark_key, own_mark, path_hash};
use crate::input::Input;
use crate::once;
use crate::output::Finding;
use crate::repo::{resolve, runs_with_dirs};
use crate::shell::{Dialect, without_redirects};
use crate::text::windows_path;
use crate::vars;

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

/// What git is asked about for `path`, a folder or a glob (also a file whose
/// name holds `[`, which git takes as a glob too). None for anything else,
/// and for what git would not read as the shell hands it on.
fn patterns(dir: &str, path: &str) -> Option<Vec<String>> {
    if path.starts_with(':') || path.contains(['$', '`', '{', '}']) {
        return None;
    }
    let path = if path.starts_with('~') {
        resolve(dir, path)
    } else {
        path.to_string()
    };
    let slashed = path.replace('\\', "/");
    if Path::new(&windows_path(&resolve(dir, &slashed).replace('\\', "/"))).is_dir() {
        return Some(vec![windows_path(&slashed)]);
    }
    // A backslash escapes for bash and for git, not the same way; extended
    // globs (`@(a|b)`) are bash's alone.
    if !path.contains(['*', '?', '[']) || path.contains(['\\', '(']) {
        return None;
    }
    let glob = windows_path(path.trim_end_matches('/'));
    let under = format!("{glob}/*");
    Some(vec![glob, under])
}

/// What a part may add to the index beyond files named one by one.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Adds {
    /// Nothing that was not tracked.
    Named,
    /// New files git does not ignore.
    New,
    /// New files, also ignored ones (`add -f`).
    Any,
    /// Anything: the part may change the index or the files in other ways.
    Unknown,
}

/// What the part `head`, run in `dir`, adds (see [`Adds`]).
fn adds(dir: &str, head: &str) -> Adds {
    let words = words(head);
    let Some(git) = words.iter().position(|word| names_program(word, "git")) else {
        return Adds::Named;
    };
    let mut rest = words[git + 1..].iter().map(String::as_str);
    let subcommand = loop {
        match rest.next() {
            Some("-C" | "-c") => {
                rest.next();
            }
            Some(w) if w.starts_with('-') => {}
            other => break other,
        }
    };
    let Some(subcommand) = subcommand else {
        return Adds::Named;
    };
    if !matches!(subcommand, "add" | "stage") {
        // Only where git is the command: `grep git notes` runs no git.
        let kept = matches!(subcommand, "commit" | "push") || GIT_READ_ONLY.contains(&subcommand);
        return if git == 0 && !kept {
            Adds::Unknown
        } else {
            Adds::Named
        };
    }
    let options: Vec<&str> = rest
        .take_while(|w| *w != "--")
        .filter(|w| w.starts_with('-'))
        .collect();
    let has = |long: &str, short: char| {
        options
            .iter()
            .any(|w| *w == long || (!w.starts_with("--") && w.contains(short)))
    };
    // `added_paths` reads a part that starts with git; another (`xargs git
    // add`) names what is not known here.
    let paths = added_paths(head);
    let one_by_one = git == 0
        && !has("--all", 'A')
        && !options
            .iter()
            .any(|w| w.starts_with("--pathspec-from-file"))
        && paths.iter().all(|path| named_file(dir, path).is_some());
    // `-u` takes tracked files alone, whatever it is given.
    if one_by_one || has("--update", 'u') {
        Adds::Named
    } else if has("--force", 'f') {
        Adds::Any
    } else {
        Adds::New
    }
}

/// Whether there is no untracked file under `specs`, seen from `dir`, that
/// `adds` could have put in the index by the time of the commit.
fn nothing_new(dir: &str, specs: &[String], adds: Adds) -> bool {
    let ignored: &[&str] = match adds {
        Adds::Named => return true,
        Adds::Unknown => return false,
        Adds::New => &["--exclude-standard"],
        Adds::Any => &[],
    };
    Command::new("git")
        .arg("-C")
        .arg(windows_path(dir))
        .args(["ls-files", "-z", "--others"])
        .args(ignored)
        .arg("--")
        .args(specs)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.is_empty())
}

/// The files that differ from HEAD among those `specs` take, asked from the
/// folder `dir`. None when git cannot tell, or one of them is not a file that
/// is there (deleted, or a submodule).
fn differing(dir: &str, specs: &[String]) -> Option<Vec<PathBuf>> {
    let dir = windows_path(dir);
    // The top git prints paths from: the folder with `.git` above the one
    // `dir` really is (a link or a junction taken to where it leads).
    let real = fs::canonicalize(&dir).ok()?;
    let real = real.to_string_lossy();
    let real = Path::new(real.strip_prefix(r"\\?\").unwrap_or(&real));
    let top = real
        .ancestors()
        .find(|folder| folder.join(".git").exists())?;
    let out = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["diff", "--name-only", "-z", "--no-renames", "--no-relative"])
        .args(["--no-textconv", "HEAD", "--"])
        .args(specs)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let top = top.to_string_lossy().replace('\\', "/");
    let top = top.trim_end_matches('/');
    out.stdout
        .split(|byte| *byte == 0)
        .filter(|rel| !rel.is_empty())
        .map(|rel| {
            let file = PathBuf::from(format!("{top}/{}", std::str::from_utf8(rel).ok()?));
            file.is_file().then_some(file)
        })
        .collect()
}

/// What the `git commit -- <path>` parts of a command take.
#[derive(Default)]
struct Taken {
    /// Files named one by one.
    named: Vec<PathBuf>,
    /// For each folder committed from, the folders and globs named there,
    /// and what the command adds before.
    specs: Vec<(String, Vec<String>, Adds)>,
}

/// None when some path cannot be known.
fn taken(command: &str, cwd: &str, dialect: Dialect) -> Option<Taken> {
    let command = match dialect {
        Dialect::Bash => vars::expand(command),
        Dialect::PowerShell => command.into(),
    };
    let mut taken = Taken::default();
    let mut added = Adds::Named;
    for part in runs_with_dirs(&command, cwd, dialect) {
        let Some(paths) = pathspec(&part.run.text, dialect) else {
            let here = adds(&part.dir, &part.run.text);
            if here > added {
                added = here;
            }
            continue;
        };
        if part.lost && dialect == Dialect::Bash {
            return None;
        }
        // PowerShell judges a file named one by one as it did before; a
        // folder or a glob needs the folder to be known.
        for path in paths {
            let file = named_file(&part.dir, &path);
            let more = file.is_none() || path.contains('[');
            taken.named.extend(file);
            if !more {
                continue;
            }
            if part.lost {
                return None;
            }
            let found = patterns(&part.dir, &path)?;
            match taken
                .specs
                .iter_mut()
                .find(|(dir, _, before)| *dir == part.dir && *before == added)
            {
                Some((_, specs, _)) => specs.extend(found),
                None => taken.specs.push((part.dir.clone(), found, added)),
            }
        }
    }
    Some(taken)
}

/// Whether every file `taken` commits is surely as it may be committed.
fn all_own(input: &Input, taken: Taken) -> bool {
    let Taken { named, specs } = taken;
    let mut files = named;
    // Files that differ from HEAD: git has to tell what each of them is.
    let from = files.len();
    for (dir, specs, added) in specs {
        let Some(found) = differing(&dir, &specs) else {
            return false;
        };
        if !nothing_new(&dir, &specs, added) {
            return false;
        }
        files.extend(found);
    }
    let states = states_of(input, &files);
    files
        .iter()
        .zip(states)
        .enumerate()
        .all(|(n, (file, state))| {
            // Named, and not tracked (or no repository): git takes a new file
            // as it is. Among those that differ from HEAD, one git does not
            // track is one taken out of the index.
            let Some(Tracked {
                home: Home { top, store },
                rel,
                unchanged,
            }) = state
            else {
                return n < from;
            };
            let begun = copy_in(&store, &path_hash(&rel), &input.text("session_id")).is_file();
            !begun && (unchanged || as_last_edited(&own_mark(input, &mark_key(&top, &rel)), file))
        })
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
    if taken(&command, &input.cwd(), dialect).is_some_and(|taken| all_own(input, taken)) {
        return Vec::new();
    }
    vec![once::deny_once(input, ID, &command, MESSAGE)]
}

const MESSAGE: &str = "git commit -- <path> は index ではなく作業ツリーの内容全体を commit する。部分 stage(git stage-own-edit)は無視され、同じ file の他の session の未コミットの行も含まれる。部分 stage したなら path の指定を削除し、git diff --cached --name-only で確認して git commit する。file の変更がすべて自分のものなら同じコマンドを再実行すれば通る。";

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
