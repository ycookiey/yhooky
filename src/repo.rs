//! Which repository a command works on, and where it is pushed.

use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;

use crate::input::Input;
use crate::shell::{Dialect, Run};
use crate::text::{matches, strip_quote, windows_path};

static GIT_C: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"git[[:space:]]+-C[[:space:]]+[^[:space:]]+").unwrap());
static GIT_C_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^git[[:space:]]+-C[[:space:]]+").unwrap());
static CD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[;&|[:space:]])cd[[:space:]]+[^;&|[:space:]]+").unwrap());
static CD_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^.*cd[[:space:]]+").unwrap());

/// Where to look first for the folder a command works in.
#[derive(Clone, Copy)]
pub enum First {
    /// The last `git -C <dir>`, then the last `cd <dir>`.
    GitC,
    /// The last `cd <dir>`, then the last `git -C <dir>`.
    Cd,
}

fn last_git_c(command: &str) -> Option<String> {
    let last = matches(&GIT_C, command).pop()?;
    Some(GIT_C_PREFIX.replace(last, "").into_owned())
}

fn last_cd(command: &str) -> Option<String> {
    let last = matches(&CD, command).pop()?;
    Some(CD_PREFIX.replace(last, "").into_owned())
}

/// The folder `input`'s command works in: from the command, else the
/// hook's cwd. Quotes around it are taken off.
pub fn dir(input: &Input, first: First) -> String {
    let command = input.command();
    let found = match first {
        First::GitC => last_git_c(&command).or_else(|| last_cd(&command)),
        First::Cd => last_cd(&command).or_else(|| last_git_c(&command)),
    };
    let dir = found
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| input.cwd());
    strip_quote(strip_quote(&dir, '"'), '\'').to_string()
}

/// One word, which may be quoted in part (`a/"b c"`) or hold escaped blanks.
const WORD: &str = r#"(?:"[^"]*"|'[^']*'|\\.|\\$|[^\s;&|<>"'\\])+"#;
/// A change of folder, its options (`-P`, `-Path`) passed over: the
/// command's name, and the folder if one is given. cmd's `cd /d C:\x`
/// changes the drive too; without a folder after it, `/d` is one itself.
static CD_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^(cd|pushd|popd|Set-Location)(?:\s+-\S+)*(?:(?:\s+/d)?\s+({WORD}))?(?:[\s;&|<>]|$)"
    ))
    .unwrap()
});
/// `git -C <dir>` at the start of a part, after git's other options
/// (`-c <key=value>` takes a word of its own). git may be named by its path
/// or with `.exe`.
static GIT_C_ARG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"^(?:"[^"]*[/\\]|'[^']*[/\\]|[^\s"']*[/\\])?git(?:\.exe)?["']?(?:\s+-c\s+{WORD}|\s+-[^Cc\s]\S*)*\s+-C\s+({WORD})"#
    ))
    .unwrap()
});

/// `word` as the shell hands it on: quotes taken off, and blanks escaped
/// with a backslash as blanks. Other backslashes stay, as they are the
/// separators of a Windows path.
fn unquoted_word(word: &str) -> String {
    crate::shell::split_words(word, " ").concat()
}

/// Where the reading of a command is: the folder reached, and the ones
/// `pushd` put aside.
#[derive(Clone)]
struct Place {
    dir: String,
    /// Whether `dir` may not be the folder reached (see [`lost_after`]).
    lost: bool,
    aside: Vec<(String, bool)>,
}

impl Place {
    fn new(dir: &str) -> Self {
        Self {
            dir: dir.to_string(),
            lost: false,
            aside: Vec::new(),
        }
    }

    /// Follows `head` when it changes the folder; whether it is such a
    /// command. `cd -`, `cd` alone and the places `pushd +1` and `popd +1`
    /// name are not followed: the folder stays as it is.
    fn follow(&mut self, head: &str) -> bool {
        /// More folders put aside than this are not kept.
        const DEEPEST: usize = 32;
        let Some(c) = CD_HEAD.captures(head) else {
            return false;
        };
        let to = c.get(2).map(|to| to.as_str());
        match (c[1].to_lowercase().as_str(), to) {
            ("popd", None) => {
                if let Some((dir, lost)) = self.aside.pop() {
                    self.dir = dir;
                    self.lost = lost;
                }
            }
            ("pushd", None) => {
                if let Some((dir, lost)) = self.aside.last_mut() {
                    std::mem::swap(dir, &mut self.dir);
                    std::mem::swap(lost, &mut self.lost);
                }
            }
            // A move that is not followed: where it leads is unknown.
            ("popd", Some(_)) | (_, None | Some("-")) => self.lost = true,
            ("pushd", Some(to)) if to.starts_with('+') => self.lost = true,
            (name, Some(to)) => {
                let to = unquoted_word(to);
                let moved = change_dir(&self.dir, &to);
                let left = std::mem::replace(&mut self.dir, moved);
                let lost = self.lost;
                self.lost = lost_after(lost, &to);
                if name == "pushd" && self.aside.len() < DEEPEST {
                    self.aside.push((left, lost));
                }
            }
        }
        true
    }

    /// The folder `head` runs in: a `git -C <dir>` at its start counts.
    fn dir_of(&self, head: &str) -> String {
        match GIT_C_ARG.captures(head) {
            Some(c) => change_dir(&self.dir, &unquoted_word(&c[1])),
            None => self.dir.clone(),
        }
    }

    /// Whether the folder [`Place::dir_of`] gives for `head` may not be the
    /// one it runs in.
    fn lost_for(&self, head: &str) -> bool {
        match GIT_C_ARG.captures(head) {
            Some(c) => lost_after(self.lost, &unquoted_word(&c[1])),
            None => self.lost,
        }
    }
}

/// Whether the folder is unknown after going to `to`, from one that is
/// unknown when `lost`: where [`change_dir`] cannot tell (a variable, a
/// substitution, a path too long) makes it so, an absolute path ends it.
fn lost_after(lost: bool, to: &str) -> bool {
    let absolute = to.starts_with(['/', '\\', '~']) || to.as_bytes().get(1) == Some(&b':');
    to.contains(['$', '`']) || to.contains("{}") || to.len() > LONGEST_DIR || (lost && !absolute)
}

/// No folder's path is longer than this.
const LONGEST_DIR: usize = 4096;

/// `to` from the folder `from`: as it is when absolute (`/c/x`, `C:/x`,
/// `\\server\x`), from the home folder when it starts with `~`, else
/// joined to `from`. A folder named by a variable or a substitution
/// (`$dir`, `$(…)`) or filled in later (`xargs -I{} sh -c 'cd {}'`)
/// cannot be known here, so `from` is kept, and so is it past a length no
/// folder has (`cd a` many times), so that following stays in proportion.
fn change_dir(from: &str, to: &str) -> String {
    if from.len() + to.len() > LONGEST_DIR {
        return from.to_string();
    }
    let to = strip_quote(strip_quote(to, '"'), '\'');
    if to.contains('$') || to.contains("{}") {
        return from.to_string();
    }
    let bytes = to.as_bytes();
    if to.starts_with('/')
        || to.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return to.to_string();
    }
    if let Some(rest) = to.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\'))
        && let Some(home) = crate::home()
    {
        return format!("{}{rest}", home.to_string_lossy());
    }
    format!("{}/{to}", from.trim_end_matches(['/', '\\']))
}

/// The folder the first command of `command` (Bash) that `is_target`
/// accepts (`git push`, `gh pr create`) runs in; see [`work_dir_in`].
pub fn work_dir(command: &str, cwd: &str, is_target: impl Fn(&str) -> bool) -> String {
    work_dir_in(command, cwd, Dialect::Bash, is_target)
}

/// The folder the first command of `command` that `is_target` accepts runs
/// in. Starting from `cwd`, the `cd`s run before it that reach it (in its
/// list, or one holding it: a `cd` in a subshell or `$(…)` stays there)
/// are followed in order, a relative one from the folder reached so far,
/// then a `git -C <dir>` at the start of the command itself. The commands
/// are those src/shell.rs reads, so a `cd` written in a PR body or a
/// commit message does not count. When none is accepted (the target is
/// found only by the plain match, [`crate::shell::as_text_finds`]), the
/// `cd`s before it in the parts [`crate::shell::as_text_parts`] gives,
/// outside heredoc bodies.
pub fn work_dir_in(
    command: &str,
    cwd: &str,
    dialect: Dialect,
    is_target: impl Fn(&str) -> bool,
) -> String {
    let runs = crate::shell::runs_of(command, dialect);
    let mut place = Place::new(cwd);
    match runs.iter().position(|run| is_target(&run.text)) {
        Some(at) => {
            let target = &runs[at];
            for run in runs[..at].iter().filter(|run| run.reaches(target)) {
                place.follow(&run.text);
            }
            place.dir_of(&target.text)
        }
        // Found only by the plain match: its folder from the plainly split
        // parts outside heredoc bodies, up to the target or to the end.
        None => {
            let kept = match dialect {
                Dialect::Bash => crate::shell::split_heredocs(command).0,
                Dialect::PowerShell => command.to_string(),
            };
            for head in crate::shell::as_text_parts(&kept) {
                if crate::shell::as_text_finds(head, &is_target) {
                    return place.dir_of(head);
                }
                place.follow(head);
            }
            place.dir
        }
    }
}

/// Every command `command` (Bash) runs but a `cd`, as `(folder, command)`,
/// read by src/shell.rs (text in quotes or heredoc bodies is not a command;
/// what a shell is handed is): the folder follows the `cd`s run before it
/// that reach it, from `cwd`, as in [`work_dir_in`], then a `git -C <dir>`
/// at the start of the command itself.
pub fn parts_with_dirs(command: &str, cwd: &str) -> Vec<(String, String)> {
    parts_with_dirs_in(command, cwd, Dialect::Bash)
}

/// [`parts_with_dirs`] for a command of `dialect`.
pub fn parts_with_dirs_in(command: &str, cwd: &str, dialect: Dialect) -> Vec<(String, String)> {
    runs_with_dirs(command, cwd, dialect)
        .into_iter()
        .map(|part| (part.dir, part.run.text))
        .collect()
}

/// A command [`parts_with_dirs`] gives, with the rest of what is read of it.
pub(crate) struct Part {
    pub(crate) dir: String,
    pub(crate) run: Run,
    /// Whether `dir` may not be the folder it runs in: that one is named by
    /// a variable or a substitution, or reached by a move not followed.
    pub(crate) lost: bool,
}

/// [`parts_with_dirs_in`], each command whole.
pub(crate) fn runs_with_dirs(command: &str, cwd: &str, dialect: Dialect) -> Vec<Part> {
    let runs = crate::shell::runs_of(command, dialect);
    // The place each open list has reached, outermost first: a list the
    // reading has left is not entered again, so it is dropped.
    let mut reached: Vec<(&Run, Place)> = Vec::new();
    let start = Place::new(cwd);
    let mut parts = Vec::new();
    for run in &runs {
        while reached
            .last()
            .is_some_and(|(cd, _)| !cd.reaches_scope(run.scope()))
        {
            reached.pop();
        }
        let place = reached.last().map_or(&start, |(_, place)| place);
        if !CD_HEAD.is_match(&run.text) {
            parts.push(Part {
                dir: place.dir_of(&run.text),
                lost: place.lost_for(&run.text),
                run: run.clone(),
            });
            continue;
        }
        let mut place = place.clone();
        place.follow(&run.text);
        match reached.last_mut() {
            Some((cd, last)) if cd.scope() == run.scope() => *last = place,
            _ => reached.push((run, place)),
        }
    }
    parts
}

/// `path` as seen from the folder `dir` (see `change_dir`).
pub fn resolve(dir: &str, path: &str) -> String {
    change_dir(dir, path)
}

/// The URL of `dir`'s `origin`, or "" when there is none.
pub fn origin(dir: &str) -> String {
    Command::new("git")
        .args(["-C", &windows_path(dir), "remote", "get-url", "origin"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(command: &str) -> Input {
        let raw = serde_json::json!({ "cwd": "C:/here", "tool_input": { "command": command } });
        Input::parse(&raw.to_string()).unwrap()
    }

    #[test]
    fn finds_the_folder() {
        assert_eq!(
            dir(&input("cd /c/a && git -C /c/b push"), First::GitC),
            "/c/b"
        );
        assert_eq!(
            dir(&input("cd /c/a && git -C /c/b push"), First::Cd),
            "/c/a"
        );
        assert_eq!(dir(&input("cd \"/c/x y\" && ls"), First::Cd), "/c/x");
        assert_eq!(dir(&input("git push"), First::Cd), "C:/here");
        assert_eq!(dir(&input("cd '/c/q' && git push"), First::GitC), "/c/q");
    }

    #[test]
    fn follows_the_cds_before_the_target() {
        let push = |head: &str| head.starts_with("git push") || head.contains(" push");
        let at = |command: &str| work_dir(command, "C:/here", push);
        assert_eq!(at("git push"), "C:/here");
        assert_eq!(at("cd /c/a && git push"), "/c/a");
        assert_eq!(at("cd /c/a && cd sub && git push"), "/c/a/sub");
        assert_eq!(at("cd sub; git push"), "C:/here/sub");
        assert_eq!(at("cd \"C:/x y\" && git push"), "C:/x y");
        assert_eq!(at("cd /c/a && git -C ../b push"), "/c/a/../b");
        assert_eq!(at("git -C \"/c/q r\" push"), "/c/q r");
        assert_eq!(
            at("git push && cd /c/later"),
            "C:/here",
            "cd after the push"
        );
        assert_eq!(
            at(
                "r=$(git rev-parse --abbrev-ref HEAD); cd /c/wt && git push -u origin \"$r\" \
                && gh pr create --body \"$(cat <<'EOF'\ncd startpage && npm i\nEOF\n)\""
            ),
            "/c/wt",
            "cd in a heredoc body"
        );
        assert_eq!(
            at("cd /c/wt && git push && gh pr create --body 'run: cd x'"),
            "/c/wt",
            "cd in quotes"
        );
    }

    /// Both ways to follow the folder ([`work_dir`], [`parts_with_dirs`])
    /// give the folder of the push.
    #[test]
    fn follows_a_change_of_folder_however_it_is_written() {
        let push = |head: &str| head.starts_with("git") && head.contains(" push");
        for (command, want) in [
            // `/d` is cmd's option only when a folder follows it.
            ("cd /d/work/repo && git push", "/d/work/repo"),
            ("cd /data/x && git push", "/data/x"),
            ("cd /dev/x && git push", "/dev/x"),
            ("cd /d && git push", "/d"),
            ("cd /d C:/x && git push", "C:/x"),
            ("cd /D \"C:/x y\" && git push", "C:/x y"),
            ("cd -P /d/x && git push", "/d/x"),
            ("cd -P && git push", "C:/here"),
            // Blanks escaped or quoted in part.
            (r"cd /c/my\ dir && git push", "/c/my dir"),
            ("cd /c/'my dir'/x && git push", "/c/my dir/x"),
            (r"cd C:\Users\me && git push", r"C:\Users\me"),
            ("cd /c/x >/dev/null && git push", "/c/x"),
            ("cd /c/x>/dev/null && git push", "/c/x"),
            // git's own options before `-C`.
            ("git -c k=v -C /c/b push", "/c/b"),
            ("git -c user.name=\"a b\" -C /c/b push", "/c/b"),
            ("git --no-pager -c k=v -C '/c/b d' push", "/c/b d"),
            ("git -C /c/b -c k=v push", "/c/b"),
            ("git.exe -C /c/b push", "/c/b"),
            // popd goes back to where pushd left.
            ("pushd /c/a; ls; popd; git push", "C:/here"),
            ("cd /c/a; pushd b; popd; git push", "/c/a"),
            ("pushd /c/a; pushd /c/b; popd; git push", "/c/a"),
            ("pushd \"$x\"; popd; git push", "C:/here"),
            ("pushd /c/a; pushd; git push", "C:/here"),
            ("pushd /c/a; (popd); git push", "/c/a"),
            ("popd; git push", "C:/here"),
            ("cdk deploy; git push", "C:/here"),
            // `&` sends the whole of `a && b` to the background.
            ("cd /c/a && b & git push", "C:/here"),
            ("cd /c/a &&\n b &\ngit push", "C:/here"),
            ("cd /c/a && # why\n b & git push", "C:/here"),
            ("cd /c/a && (b) & git push", "C:/here"),
            ("cd /c/a && { b; c; } & git push", "C:/here"),
            ("if cd /c/a; then b; fi & git push", "C:/here"),
            ("if cd /c/a; then git push; fi", "/c/a"),
            ("! cd /c/a || git push", "/c/a"),
            ("cd /c/a && git push & cd /c/b", "/c/a"),
            ("cd /c/a; b & git push", "/c/a"),
            ("cd /c/a\nb & git push", "/c/a"),
            ("cd /c/a && { b & }; git push", "/c/a"),
            ("cd /c/a && if x; then b & fi; git push", "/c/a"),
            ("(cd /c/a) && git push &", "C:/here"),
            ("cd /c/a && f() { b & }; git push", "/c/a"),
            ("bash -c 'cd /c/a && git push' &", "/c/a"),
        ] {
            assert_eq!(work_dir(command, "C:/here", push), want, "{command}");
            let parts = parts_with_dirs(command, "C:/here");
            let found = parts.iter().find(|(_, c)| push(c)).map(|(d, _)| d.as_str());
            assert_eq!(found, Some(want), "{command}");
        }
        // PowerShell's `&` before a command calls it.
        assert_eq!(
            work_dir_in(
                "cd C:/a && & git push",
                "C:/here",
                Dialect::PowerShell,
                push
            ),
            "C:/a"
        );
    }

    #[test]
    fn finds_where_pushes_and_gh_run() {
        use crate::builtin::public_writing::gh_dir;
        use crate::builtin::push_check::push_dir;
        let here = "C:/here";
        for (command, want) in [
            ("cd /c/a && out=$(git push 2>&1)", "/c/a"),
            ("cd /c/a && bash <<'EOF'\ngit push\nEOF", "/c/a"),
            ("cd /c/a && git -C \"$d\" push", "/c/a"),
            ("cd /c/a && git -C sub push", "/c/a/sub"),
            ("Set-Location -Path C:/a; git push", "C:/a"),
            ("cd -P /c/a && git push", "/c/a"),
            ("cd /c/a && cd - && git push", "/c/a"),
        ] {
            assert_eq!(push_dir(command, here), want, "{command}");
        }
        for (command, want) in [
            (
                "cd /c/a && gh pr create --body \"see git -C sub push\"",
                "/c/a",
            ),
            ("cd /c/a && url=$(gh pr create --fill)", "/c/a"),
            ("cd /c/a && git push && gh release create v1", "/c/a"),
        ] {
            assert_eq!(gh_dir(command, here, Dialect::Bash), want, "{command}");
        }
    }

    #[test]
    fn gives_each_command_its_folder() {
        let parts = parts_with_dirs(
            "(cd /c/a && git add x); git add y; git -C /c/b add z; cat > m.md <<'EOF'\ngit add w\nEOF",
            "C:/here",
        );
        let of = |command: &str| {
            parts
                .iter()
                .find(|(_, c)| c == command)
                .map(|(d, _)| d.as_str())
        };
        assert_eq!(of("git add x"), Some("/c/a"));
        assert_eq!(of("git add y"), Some("C:/here"));
        assert_eq!(of("git -C /c/b add z"), Some("/c/b"));
        assert_eq!(of("git add w"), None, "a heredoc body is not a command");
    }
}
