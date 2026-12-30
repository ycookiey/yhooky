//! `yhooky commit-check`, run by git's pre-commit hook: stops a commit that
//! takes a file another session changed and has not committed.
//!
//! Sessions that share a working tree can put each other's lines into a
//! commit (`git commit -a`, `git add <folder>`, `git commit -- <path>`). A
//! command's text does not say for sure what it commits; inside pre-commit,
//! the index is what will be committed.
//!
//! A file of the commit is stopped when another session has a record of
//! changing it (src/changed.rs) from after the last commit of the file.
//! Commit times are in whole seconds, so a change in the second of the
//! commit counts as committed with it: a command that changes a file and
//! commits it often does both within one. The same session committing the
//! same tree again goes through. A
//! file no session has a record of is named and let through: by hand, or a
//! change the records miss.
//!
//! Does nothing without `CLAUDE_CODE_SESSION_ID` (a commit of the user's
//! own), with `YHOOKY_OWN_LINES_ONLY=1` (set by what commits a session's own
//! lines alone) and while a merge or a cherry-pick is being committed.
//!
//! When git fails or the check takes more than [`LIMIT`]
//! (`YHOOKY_COMMIT_CHECK_LIMIT_MS` sets another, in milliseconds), the
//! commit is stopped once, saying that it was not checked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::{changed, docs, once, text::windows_path};

const LIMIT: Duration = Duration::from_secs(4);
/// How many files a message names.
const SHOWN: usize = 10;

/// What git prints for `args`, run where the hook runs, with its
/// environment: `GIT_INDEX_FILE` names the index being committed.
fn git(args: &[&str]) -> Result<Vec<u8>, String> {
    let name = args.iter().find(|arg| !arg.starts_with('-')).unwrap_or(&"");
    let mut command = Command::new("git");
    // A commit made with these settings hands them on, and they change what
    // the paths given here would name.
    for name in [
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|why| format!("git {name}: {why}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let why = why.lines().next().unwrap_or_default();
        return Err(format!("git {name}: {why}"));
    }
    Ok(out.stdout)
}

fn nul_separated(out: &[u8]) -> impl Iterator<Item = String> {
    out.split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
}

/// What the check found.
enum Found {
    /// A merge or a cherry-pick: nothing to check.
    Skip,
    Checked {
        /// Files another session changed since their last commit.
        others: Vec<String>,
        /// Files no session has a record of changing.
        unknown: Vec<String>,
    },
}

/// The time of the last commit of each of `files` that was committed at
/// `since` or later.
fn committed_since(files: &[&str], since: u64) -> Result<HashMap<String, u64>, String> {
    let mut times = HashMap::new();
    let max_age = format!("--max-age={since}");
    // In groups, so that no command line grows past what Windows takes.
    for group in files.chunks(50) {
        let mut args = vec![
            "--literal-pathspecs",
            "log",
            &max_age,
            "--format=%x01%ct",
            "--name-only",
            "-z",
            "-c",
            "--no-renames",
            "--no-relative",
            "--no-show-signature",
            "--",
        ];
        args.extend(group);
        let out = match git(&args) {
            Ok(out) => out,
            // Before the first commit there is nothing to list.
            Err(why) => match git(&["rev-parse", "-q", "--verify", "HEAD"]) {
                Ok(_) => return Err(why),
                Err(_) => break,
            },
        };
        for commit in out.split(|byte| *byte == 1).filter(|c| !c.is_empty()) {
            let mut parts = commit.split(|byte| matches!(byte, 0 | b'\n'));
            let time = parts
                .next()
                .and_then(|t| String::from_utf8_lossy(t).parse::<u64>().ok())
                .ok_or("git log: no time")?;
            for name in parts.filter(|part| !part.is_empty()) {
                let name = String::from_utf8_lossy(name).into_owned();
                let last = times.entry(name).or_insert(time);
                *last = time.max(*last);
            }
        }
    }
    Ok(times)
}

fn check(session: &str) -> Result<Found, String> {
    // Side by side: each start of git takes a good part of the time. Without
    // a HEAD, git compares with the empty tree.
    let (out, staged) = std::thread::scope(|scope| {
        let staged = scope.spawn(|| {
            git(&[
                "diff",
                "--cached",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-relative",
                "--ignore-submodules=none",
            ])
        });
        let out = git(&[
            "rev-parse",
            "--show-toplevel",
            "--git-path",
            "MERGE_HEAD",
            "--git-path",
            "CHERRY_PICK_HEAD",
        ]);
        (out, staged.join())
    });
    let out = out?;
    let out = String::from_utf8_lossy(&out);
    let mut lines = out.lines().map(|line| PathBuf::from(windows_path(line)));
    let top = lines.next().ok_or("git rev-parse: no top")?;
    if lines.any(|head| head.exists()) {
        return Ok(Found::Skip);
    }
    let top = changed::real(&top).ok_or("the top of the repository cannot be read")?;
    let staged = staged.map_err(|_| "git diff failed")??;
    let root = changed::root();
    let mut theirs: Vec<(String, u64)> = Vec::new();
    let mut unknown = Vec::new();
    for file in nul_separated(&staged) {
        let (other, own) = changed::changes_of(&root, &changed::key(&top, &file), session);
        match other {
            Some(at) => {
                let at = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
                theirs.push((file, at));
            }
            None if !own => unknown.push(file),
            None => {}
        }
    }
    let mut others = Vec::new();
    if let Some(oldest) = theirs.iter().map(|(_, at)| *at).min() {
        let files: Vec<&str> = theirs.iter().map(|(file, _)| file.as_str()).collect();
        // A file not listed was last committed before the oldest record.
        let committed = committed_since(&files, oldest)?;
        others = theirs
            .into_iter()
            .filter(|(file, at)| committed.get(file).is_none_or(|last| at > last))
            .map(|(file, _)| file)
            .collect();
    }
    Ok(Found::Checked { others, unknown })
}

fn listed(files: &[String]) -> String {
    let mut lines: Vec<String> = files
        .iter()
        .take(SHOWN)
        .map(|file| format!("  {file}"))
        .collect();
    if files.len() > SHOWN {
        lines.push(format!("  ほか {} 件", files.len() - SHOWN));
    }
    lines.join("\n")
}

fn once_dir() -> PathBuf {
    once::state_dir(
        "YHOOKY_COMMIT_CHECK_STATE_DIR",
        "claude-yhooky-commit-check",
    )
}

/// The key of a stop made when git did not tell the tree either.
fn untold(session: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    format!("untold\n{session}\n{}", cwd.display())
}

/// Stops a commit that could not be checked, once for each `tree`. Without
/// a tree (git does not tell it either), the next attempt goes through,
/// whether git tells the tree by then or not.
fn unchecked(why: &str, session: &str, tree: Option<&str>) -> ExitCode {
    let dir = once_dir();
    let stop = !once::forget(&dir, &untold(session))
        && match tree {
            Some(tree) => once::first_time(&dir, &format!("unchecked\n{session}\n{tree}")),
            None => once::first_time(&dir, &untold(session)),
        };
    if !stop {
        eprintln!("yhooky commit-check: 確認できないまま通した({why})");
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "yhooky commit-check: 他の session の変更が入るかを確認できなかったので、commit を一度止めた({why})。\n\
         `git diff --cached` で内容を確認し、同じ commit を再実行すれば通る。"
    );
    ExitCode::FAILURE
}

/// The id of the tree being committed, when git tells it within `left`.
/// Asked only when a stop needs it, and not at all without time left: a git
/// left running would hold the index's lock under the commit.
fn tree_within(left: Duration) -> Option<String> {
    if left.is_zero() {
        return None;
    }
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok(out) = git(&["write-tree"]) {
            let _ = tell.send(String::from_utf8_lossy(&out).trim().to_string());
        }
    });
    told.recv_timeout(left).ok()
}

/// Runs the check of one commit.
pub fn run() -> ExitCode {
    let started = Instant::now();
    let session = std::env::var("CLAUDE_CODE_SESSION_ID").unwrap_or_default();
    let Some(session) = changed::session_name(&session) else {
        return ExitCode::SUCCESS;
    };
    if std::env::var("YHOOKY_OWN_LINES_ONLY").is_ok_and(|v| v == "1") {
        return ExitCode::SUCCESS;
    }
    // A git left running when the time is up must not hold the commit.
    crate::handles::keep_from_children();
    let (tell, told) = mpsc::channel();
    let own = session.clone();
    std::thread::spawn(move || {
        let _ = tell.send(check(&own));
    });
    let limit = std::env::var("YHOOKY_COMMIT_CHECK_LIMIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(LIMIT, Duration::from_millis);
    let left = || limit.saturating_sub(started.elapsed());
    let found = match told.recv_timeout(left()) {
        Ok(found) => found,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(format!("{} 秒以内に終わらない", limit.as_secs()))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("内部の失敗".to_string()),
    };
    let (others, unknown) = match found {
        Ok(Found::Skip) => return ExitCode::SUCCESS,
        Ok(Found::Checked { others, unknown }) => (others, unknown),
        Err(why) => {
            crate::log(&format!("commit-check: {why}"));
            return unchecked(&why, &session, tree_within(left()).as_deref());
        }
    };
    if !unknown.is_empty() {
        eprintln!(
            "yhooky commit-check: どの session にも変更の記録が無い file が commit に含まれる(手作業か、記録に残らない方法での変更)。\n{}",
            listed(&unknown)
        );
    }
    // Checked after all: a later failure stops again.
    let checked = || {
        once::forget(&once_dir(), &untold(&session));
    };
    if others.is_empty() {
        checked();
        return ExitCode::SUCCESS;
    }
    let Some(tree) = tree_within(left()) else {
        let why = format!(
            "git write-tree が終わらない。他の session が変更した file:\n{}",
            listed(&others)
        );
        return unchecked(&why, &session, None);
    };
    checked();
    let cwd = std::env::current_dir().unwrap_or_default();
    let key = format!("others\n{session}\n{}\n{tree}", cwd.display());
    if !once::first_time(&once_dir(), &key) {
        return ExitCode::SUCCESS;
    }
    let see = docs::pointer("。", "git.md", "");
    eprintln!(
        "yhooky commit-check: commit を止めた。次の file には、他の session が変更して、まだ commit していない内容がありうる。\n{}\n\
         `git diff --cached -- <file>` で確認する。他の session の行があれば、自分の行だけを commit する\
         (`git stage-own-edit begin` のコピーがある file は `git stage-own-edit commit -m <message> <file>`、\
         無い file は `git apply --cached` で自分の行だけを index に入れて、path を指定せずに commit する{see})。\n\
         全部を commit してよいと確認できたら、同じ commit を再実行すれば通る。",
        listed(&others)
    );
    ExitCode::FAILURE
}
