//! other-repo-rules (PreToolUse on Read, Edit, Write, MultiEdit,
//! NotebookEdit, Bash and PowerShell; SessionStart).
//!
//! Claude Code reads the CLAUDE.md of the folder a session starts in, of
//! the folders above it, and of those below it once a file there is read.
//! A session that works on another repository never sees that repository's.
//! This check hands them over as a note, the first time the session (or one
//! of its subagents, each for itself) reads or edits a file there or runs a
//! command there. It stops nothing: the note comes with the result of that
//! first call.
//!
//! What a CLAUDE.md says is taken as instructions, so only folders named in
//! a list count: `$OTHER_REPO_RULES_FILE`, else
//! `~/.claude/hooks/other-repo-rules.toml`. Without the list nothing is done.
//!
//! ```toml
//! folders = ["~/work"]      # the folders that hold your repositories
//! owners = ["your-name"]    # if set, leaves out repositories whose origin is
//!                           # not one of these GitHub owners'
//! skip = ["~/work/big"]     # folders to leave out
//! ```
//!
//! What was handed over is kept as empty files in
//! `$OTHER_REPO_RULES_STATE_DIR`, else `<temp>/claude-other-repo-rules`, a
//! folder for each session. Compacting a conversation drops the notes, so
//! SessionStart with the source `compact` forgets them, and they are handed
//! over again when they are next needed.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::input::Input;
use crate::once::state_dir;
use crate::output::{Finding, Kind};
use crate::public_repo::{git_config, github_repo, origin_url, real_path};
use crate::repo::parts_with_dirs_in;
use crate::shell::Dialect;
use crate::text::{comparable_path, windows_path};

const ID: &str = "other-repo-rules";
/// The files Claude Code reads in a folder.
const NAMES: [&str; 3] = ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"];
/// Characters handed over in one note. Claude Code keeps 10,000 for all the
/// notes of one call and cuts a longer text down to its start.
const LIMIT: usize = 8000;
/// Headings named for a file that is too long.
const HEADINGS: usize = 40;

#[derive(Deserialize, Default)]
struct List {
    #[serde(default)]
    folders: Vec<String>,
    #[serde(default)]
    owners: Vec<String>,
    #[serde(default)]
    skip: Vec<String>,
}

fn list() -> Option<List> {
    let file = match std::env::var("OTHER_REPO_RULES_FILE") {
        Ok(file) if !file.is_empty() => PathBuf::from(windows_path(&file)),
        _ => crate::home()?
            .join(".claude")
            .join("hooks")
            .join("other-repo-rules.toml"),
    };
    let text = fs::read_to_string(&file).ok()?;
    match toml::from_str(&text) {
        Ok(list) => Some(list),
        Err(e) => {
            crate::log(&format!("{ID}: {}: {e}", file.display()));
            None
        }
    }
}

fn comparable(path: &Path) -> String {
    comparable_path(&path.to_string_lossy())
}

/// Whether `path` is `folder` or lies in it (both as `comparable_path`).
fn within(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `~` and `~/x` as the user's own folder and a path in it; other paths as
/// given.
fn from_home(path: &str) -> PathBuf {
    match (path.strip_prefix('~'), crate::home()) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with(['/', '\\']) => home.join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

/// What the call works on: the file, or the folders its commands run in.
fn places(input: &Input) -> Vec<PathBuf> {
    let dialect = match input.tool().as_str() {
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let file = input.first_text(&[
                "tool_input.file_path".to_string(),
                "tool_input.notebook_path".to_string(),
            ]);
            let file = PathBuf::from(windows_path(&file));
            return if file.is_absolute() {
                vec![file]
            } else {
                Vec::new()
            };
        }
        "Bash" => Dialect::Bash,
        "PowerShell" => Dialect::PowerShell,
        _ => return Vec::new(),
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    for (dir, _) in parts_with_dirs_in(&input.command(), &input.cwd(), dialect) {
        let dir = PathBuf::from(windows_path(&dir));
        // A folder that is not there (one held in a variable) says nothing.
        if dir.is_absolute() && !dirs.contains(&dir) && dir.is_dir() {
            dirs.push(dir);
        }
    }
    dirs
}

/// The main checkout's folder, from the config of a git repository.
fn main_checkout(config: &Path) -> Option<&Path> {
    let git = config.parent()?;
    if git.file_name()? == ".git" {
        git.parent()
    } else {
        None
    }
}

/// The rule files for `place` that Claude Code has not read itself, from the
/// outermost folder in. `start` is the folder the session started in. The
/// folders above `place` are those of the path as given.
fn rule_files(place: &Path, start: &Path, list: &List) -> Vec<PathBuf> {
    let start = real_path(start);
    let start_name = comparable(&start);
    if within(&comparable(&real_path(place)), &start_name) {
        return Vec::new();
    }
    let git = |at: &Path| git_config(at).map(|config| real_path(&config));
    let config = git(place);
    // Another worktree of the repository the session started in holds the
    // rules it already has.
    if config.is_some() && config == git(&start) {
        return Vec::new();
    }
    if !list.owners.is_empty()
        && let Some(url) = config
            .as_deref()
            .and_then(|c| fs::read_to_string(c).ok())
            .and_then(|c| origin_url(&c))
    {
        let repo = github_repo(&url).unwrap_or_default();
        let owner = repo.split('/').next().unwrap_or_default();
        if !list.owners.iter().any(|o| o.eq_ignore_ascii_case(owner)) {
            return Vec::new();
        }
    }
    // Each folder as written and where it leads, as a place read through a
    // link is taken as given.
    let named = |paths: &[String]| -> Vec<String> {
        paths
            .iter()
            .map(|p| from_home(&windows_path(p)))
            .flat_map(|p| [comparable(&p), comparable(&real_path(&p))])
            .collect()
    };
    let (folders, skip) = (named(&list.folders), named(&list.skip));
    // The user's own CLAUDE.md is read in every session, wherever the link
    // to it leads.
    let own = crate::home().map(|h| comparable(&real_path(&h.join(".claude").join("CLAUDE.md"))));
    let rules_in = |dir: &Path| -> Vec<PathBuf> {
        let at = comparable(dir);
        let listed = folders.iter().any(|f| within(&at, f) && at != *f);
        if !listed || skip.iter().any(|s| within(&at, s)) || within(&start_name, &at) {
            return Vec::new();
        }
        NAMES
            .iter()
            .map(|name| dir.join(name))
            .filter(|file| file.is_file() && Some(comparable(&real_path(file))) != own)
            .collect()
    };
    let mut files = Vec::new();
    for dir in place.ancestors().filter(|dir| dir.is_dir()) {
        let mut here = rules_in(dir);
        // A CLAUDE.md that git ignores is in the main checkout only.
        if here.is_empty()
            && dir.join(".git").is_file()
            && let Some(main) = config.as_deref().and_then(main_checkout)
        {
            here = rules_in(main);
        }
        files.splice(0..0, here);
    }
    files
}

fn short_hash(text: &str) -> String {
    sha1_smol::Sha1::from(text.as_bytes()).digest().to_string()[..16].to_string()
}

/// `<state>/<session>/<agent>`: what one conversation was handed.
fn seen_dir(input: &Input) -> PathBuf {
    state_dir("OTHER_REPO_RULES_STATE_DIR", "claude-other-repo-rules")
        .join(short_hash(&input.text("session_id")))
        .join(short_hash(&input.text("agent_id")))
}

/// Whether `file` is met for the first time; remembers it. Calls sent side
/// by side run at once, so only one of them may make the mark.
fn first(dir: &Path, file: &Path) -> bool {
    fs::create_dir_all(dir).is_ok()
        && fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(short_hash(&comparable(file))))
            .is_ok()
}

/// The headings of a file too long to hand over, code blocks left out.
fn headings(text: &str) -> String {
    let mut in_code = false;
    let found: Vec<&str> = text
        .lines()
        .filter(|line| {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
            }
            !in_code && line.starts_with('#')
        })
        .collect();
    let more = found.len().saturating_sub(HEADINGS);
    let mut out = found[..found.len() - more].join("\n");
    if more > 0 {
        out.push_str(&format!("\n(ほか {more} 個)"));
    }
    out
}

fn note(files: &[(PathBuf, String)]) -> String {
    let mut room = LIMIT;
    let mut out = String::from(
        "会話を始めたフォルダの外にあり、自動では読み込まれない決まりを渡す(会話ごとに 1 回)。それぞれのファイルがあるフォルダの中の作業では、これに従う。",
    );
    for (file, text) in files {
        let path = file.to_string_lossy().replace('\\', "/");
        let text = text.trim();
        let size = text.chars().count();
        if size <= room {
            room -= size;
            out.push_str(&format!("\n\n=== {path}\n{text}\n=== 終わり: {path}"));
        } else {
            out.push_str(&format!(
                "\n\n=== {path}\n長い({size} 字)ので、見出しだけを渡す。このフォルダのファイルを変更する前に、Read で全体を読む。\n{}\n=== 終わり: {path}",
                headings(text)
            ));
        }
    }
    out
}

pub fn run(input: &Input) -> Vec<Finding> {
    match input.event().as_str() {
        "PreToolUse" => {}
        "SessionStart" => {
            if input.text("source") == "compact" {
                let _ = fs::remove_dir_all(seen_dir(input));
            }
            return Vec::new();
        }
        _ => return Vec::new(),
    }
    let Some(list) = list().filter(|l| !l.folders.is_empty()) else {
        return Vec::new();
    };
    let start = match std::env::var("CLAUDE_PROJECT_DIR") {
        Ok(dir) if !dir.is_empty() => dir,
        _ => input.cwd(),
    };
    let start = PathBuf::from(windows_path(&start));
    let seen = seen_dir(input);
    let mut files = Vec::new();
    for place in places(input) {
        // Reading a file through a link (a document of `~/.claude` kept in a
        // repository) is no work on the repository it leads to; changing it is.
        let place = match input.tool().as_str() {
            "Read" => place,
            _ => real_path(&place),
        };
        for file in rule_files(&place, &start, &list) {
            // A call that reads the whole file brings the text itself.
            let read = input.tool() == "Read"
                && comparable(&real_path(&place)) == comparable(&real_path(&file))
                && input.text("tool_input.limit").is_empty()
                && input.text("tool_input.offset").is_empty();
            if let Ok(text) = fs::read_to_string(&file)
                && !text.trim().is_empty()
                && first(&seen, &file)
                && !read
            {
                files.push((file, text));
            }
        }
    }
    if files.is_empty() {
        return Vec::new();
    }
    vec![Finding::new(ID, Kind::Context, note(&files))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_holds_itself_and_what_is_in_it() {
        assert!(within("c:/work/a", "c:/work/a"));
        assert!(within("c:/work/a/b.md", "c:/work/a"));
        assert!(!within("c:/work/ab", "c:/work/a"));
    }

    #[test]
    fn headings_leave_out_code() {
        assert_eq!(headings("# a\ntext\n```sh\n# no\n```\n## b"), "# a\n## b");
    }
}
