//! `yhooky commit-check`, run by git's pre-commit hook: stops a commit that
//! takes a file another session changed and has not committed. And `yhooky
//! commit-check settle`, run by git's post-commit hook: ends the records of
//! the files the commit left as they are in the working tree.
//!
//! Sessions that share a working tree can put each other's lines into a
//! commit (`git commit -a`, `git add <folder>`, `git commit -- <path>`). A
//! command's text does not say for sure what it commits; inside pre-commit,
//! the index is what will be committed.
//!
//! Whether a change is still uncommitted is told by content, not by time: a
//! record of a change (src/changed.rs) stands until the file in the working
//! tree is the same as in HEAD, however many commits take a part of it. A
//! file of the commit is stopped when another session has such a record of
//! it (one that tells what HEAD holds is at its end), or has a running call that found it holding something else than it
//! holds now. The same session committing the same change to the stopped
//! files again (the same content, on the same content in HEAD) goes through. A file no session has a record of, or
//! that changed after this session's record, is named and let through: by
//! hand, or a change the records miss. So is a file that already held
//! something HEAD does not when this session first changed it. Otherwise a
//! file this session's running call changed is its own.
//!
//! The check does nothing without `CLAUDE_CODE_SESSION_ID` (a commit of the
//! user's own) and with `YHOOKY_OWN_LINES_ONLY=1` (set by what commits a
//! session's own lines alone). While a merge or a cherry-pick is being
//! committed, only the files that differ from the other side too are looked
//! at. Ending the records needs no session.
//!
//! A stop exits with [`STOP`], which the hooks as the README gives them turn
//! into the failure of the commit.
//!
//! When git fails or the check takes more than [`LIMIT`]
//! (`YHOOKY_COMMIT_CHECK_LIMIT_MS` sets another, in milliseconds), the
//! commit is stopped once, saying that it was not checked. Ending the records
//! never fails and takes [`SETTLE_LIMIT`] (`YHOOKY_SETTLE_LIMIT_MS`) at the
//! most; what it does not get to stays on record.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{changed, docs, once, text::windows_path};

/// The exit status that says "do not commit". The hooks fail the commit on
/// this one alone, so that a yhooky that cannot start or does not know the
/// command (statuses 1, 101, 126, 127 and others) fails no commit.
const STOP: u8 = 79;
const LIMIT: Duration = Duration::from_secs(4);
const SETTLE_LIMIT: Duration = Duration::from_secs(2);
/// How many files a message names.
const SHOWN: usize = 10;
/// How many files are looked at side by side.
const THREADS: usize = 8;

/// `default`, or the milliseconds the variable `var` gives.
fn limit_of(var: &str, default: Duration) -> Duration {
    std::env::var(var)
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(default, Duration::from_millis)
}

/// Writes to standard error, and goes on when nobody reads: a reader that
/// left must not fail the commit.
macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

/// What git prints for `args`, run where the hook runs, with its environment
/// (`GIT_INDEX_FILE` names the index being committed) and `input` on its
/// standard input. None of the commands asked here writes the index, so one
/// left running holds no lock.
fn git_fed(args: &[&str], input: &str) -> Result<Vec<u8>, String> {
    let name = args.first().copied().unwrap_or_default();
    let failed = |why: std::io::Error| format!("git {name}: {why}");
    let mut child = Command::new("git")
        .args(args)
        .stdin(if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    // Written beside the reading: neither pipe may fill up and hold the other.
    let feeding = child.stdin.take().map(|mut stdin| {
        let input = input.to_string();
        std::thread::spawn(move || stdin.write_all(input.as_bytes()))
    });
    let out = child.wait_with_output().map_err(failed)?;
    if let Some(feeding) = feeding {
        let _ = feeding.join();
    }
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let why = why.lines().next().unwrap_or_default();
        return Err(format!("git {name}: {why}"));
    }
    Ok(out.stdout)
}

fn git(args: &[&str]) -> Result<Vec<u8>, String> {
    git_fed(args, "")
}

/// `each` of `items`, in their order, several side by side when there are
/// many: what is done for a file is a few looks at small files, each of which
/// waits for the disk (and for what scans it).
fn side_by_side<T: Send, R: Send>(items: Vec<T>, each: impl Fn(T) -> R + Sync) -> Vec<R> {
    if items.len() < THREADS {
        return items.into_iter().map(each).collect();
    }
    let size = items.len().div_ceil(THREADS);
    let mut items = items.into_iter();
    let groups: Vec<Vec<T>> = std::iter::from_fn(|| {
        let group: Vec<T> = items.by_ref().take(size).collect();
        (!group.is_empty()).then_some(group)
    })
    .collect();
    let each = &each;
    std::thread::scope(|scope| {
        let working: Vec<_> = groups
            .into_iter()
            .map(|group| scope.spawn(move || group.into_iter().map(each).collect::<Vec<R>>()))
            .collect();
        working
            .into_iter()
            // A file must not drop out unseen: a failure goes on up.
            .flat_map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|why| std::panic::resume_unwind(why))
            })
            .collect()
    })
}

fn nul_separated(out: &[u8]) -> impl Iterator<Item = String> {
    out.split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
}

/// A file of a diff: its path from the top, its blob id on the old side, and
/// its mode and blob id on the new side.
struct Entry {
    name: String,
    was: String,
    mode: String,
    blob: String,
}

/// The entries of `git diff-index --raw -z` or `git diff-tree --raw -z`.
fn entries(out: &[u8]) -> Vec<Entry> {
    let mut parts = nul_separated(out);
    let mut entries = Vec::new();
    while let (Some(meta), Some(name)) = (parts.next(), parts.next()) {
        let mut fields = meta.split(' ').skip(1);
        let (Some(mode), Some(was), Some(blob)) = (fields.next(), fields.next(), fields.next())
        else {
            break;
        };
        entries.push(Entry {
            name,
            was: was.to_string(),
            mode: mode.to_string(),
            blob: blob.to_string(),
        });
    }
    entries
}

/// The top of the repository, and whether any of `states` (files of the git
/// folder) is there.
fn top_and(states: &[&str]) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let mut args = vec!["rev-parse", "--show-toplevel"];
    for state in states {
        args.extend(["--git-path", state]);
    }
    let out = git(&args)?;
    let out = String::from_utf8_lossy(&out);
    let mut lines = out.lines().map(|line| PathBuf::from(windows_path(line)));
    let top = lines.next().ok_or("git rev-parse: no top")?;
    let top = changed::real(&top).ok_or("the top of the repository cannot be read")?;
    Ok((top, lines.filter(|path| path.exists()).collect()))
}

/// The index against the tree `against`.
fn staged(against: &str) -> Result<Vec<u8>, String> {
    git(&[
        "diff-index",
        "--cached",
        "--raw",
        "-z",
        "--no-abbrev",
        "--ignore-submodules=none",
        against,
    ])
}

/// What the commit takes. Before the first commit there is no HEAD to compare
/// with, only the empty tree.
fn committing() -> Result<Vec<Entry>, String> {
    let out = staged("HEAD").or_else(|why| {
        if git(&["rev-parse", "-q", "--verify", "HEAD"]).is_ok() {
            return Err(why);
        }
        let empty = git(&["hash-object", "-t", "tree", "--stdin"])?;
        staged(String::from_utf8_lossy(&empty).trim())
    })?;
    Ok(entries(&out))
}

/// What the check found.
#[derive(Default)]
struct Found {
    top: PathBuf,
    /// Files another session changed and has not committed, with the change
    /// being committed: the blob ids before and after.
    others: Vec<(String, String)>,
    /// Files no session has a record of changing.
    unknown: Vec<String>,
    /// Files changed after this session's last record of them.
    since: Vec<String>,
    /// Files this session changed on top of something HEAD does not hold.
    under: Vec<String>,
}

fn check(session: &str) -> Result<Found, String> {
    // Side by side: each start of git takes a good part of the time.
    let (place, staged) = std::thread::scope(|scope| {
        let staged = scope.spawn(committing);
        let place = top_and(&["MERGE_HEAD", "CHERRY_PICK_HEAD"]);
        (place, staged.join())
    });
    let (top, sides) = place?;
    let mut staged = staged.map_err(|_| "git diff-index failed")??;
    // While a merge or a cherry-pick is committed, what is as on the other
    // side came from there.
    for side in &sides {
        let heads = std::fs::read_to_string(side).map_err(|why| why.to_string())?;
        for head in heads.lines() {
            let differ = git(&["diff-index", "--cached", "--name-only", "-z", head])?;
            let differ: HashSet<String> = nul_separated(&differ).collect();
            staged.retain(|entry| differ.contains(&entry.name));
        }
    }
    let root = changed::root();
    // What each running call found: the content, and its ids.
    type Calls = HashMap<String, Vec<(String, [String; 2])>>;
    let mut own_calls = Calls::new();
    let mut their_calls = Calls::new();
    for (by, watched) in changed::running(&root) {
        for watched in watched {
            let calls = if by == session {
                &mut own_calls
            } else {
                &mut their_calls
            };
            let found = (watched.content, watched.ids);
            calls.entry(watched.key).or_default().push(found);
        }
    }
    enum Said {
        Nothing,
        Others(String, String),
        Since(String),
        Under(String),
        Unknown(String),
    }
    let said = side_by_side(staged, |entry: Entry| {
        let Entry {
            name, was, blob, ..
        } = entry;
        let key = changed::key(&top, &name);
        let file = top.join(&name);
        let (own, theirs) = changed::records(&root, &key, session, &was);
        // What the running calls of `calls` that changed the file found.
        let changed_by = |calls: &Calls| -> Vec<(String, [String; 2])> {
            let found = calls.get(&key).into_iter().flatten();
            found
                .filter(|(content, _)| !changed::still(&file, content))
                .cloned()
                .collect()
        };
        if theirs || !changed_by(&their_calls).is_empty() {
            return Said::Others(name, format!("{was} {blob}"));
        }
        // Something HEAD does not hold was there before this session changed
        // the file.
        if own.as_ref().is_some_and(|own| own.on_uncommitted(&was)) {
            return Said::Under(name);
        }
        // A call that only names the file (`git commit -- <path>`) says
        // nothing of who changed it.
        let by_own = changed_by(&own_calls);
        let last = own.map(|own| own.last);
        if !by_own.is_empty() {
            let under = by_own.iter().any(|(content, ids)| {
                changed::not_in_head(ids, &was) && last.as_ref() != Some(content)
            });
            if under {
                Said::Under(name)
            } else {
                Said::Nothing
            }
        } else if let Some(last) = last {
            if changed::still(&file, &last) {
                Said::Nothing
            } else {
                Said::Since(name)
            }
        } else {
            Said::Unknown(name)
        }
    });
    let mut found = Found::default();
    for said in said {
        match said {
            Said::Nothing => {}
            Said::Others(name, change) => found.others.push((name, change)),
            Said::Since(name) => found.since.push(name),
            Said::Under(name) => found.under.push(name),
            Said::Unknown(name) => found.unknown.push(name),
        }
    }
    found.top = top;
    Ok(found)
}

fn listed<'a>(files: impl ExactSizeIterator<Item = &'a String>) -> String {
    let count = files.len();
    let mut lines: Vec<String> = files.take(SHOWN).map(|file| format!("  {file}")).collect();
    if count > SHOWN {
        lines.push(format!("  ほか {} 件", count - SHOWN));
    }
    lines.join("\n")
}

fn once_dir() -> PathBuf {
    once::state_dir(
        "YHOOKY_COMMIT_CHECK_STATE_DIR",
        "claude-yhooky-commit-check",
    )
}

/// The key of a stop of a commit that was not checked.
fn untold(session: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    format!("untold\n{session}\n{}", cwd.display())
}

/// Stops a commit that could not be checked; the next attempt goes through.
fn unchecked(why: &str, session: &str) -> ExitCode {
    let dir = once_dir();
    let key = untold(session);
    if once::forget(&dir, &key) || !once::first_time(&dir, &key) {
        say!("yhooky commit-check: 確認できないまま通した({why})");
        return ExitCode::SUCCESS;
    }
    say!(
        "yhooky commit-check: 他の session の変更が入るかを確認できなかったので、commit を一度止めた({why})。\n\
         `git diff --cached` で内容を確認し、同じ commit を再実行すれば通る。"
    );
    ExitCode::from(STOP)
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
    let limit = limit_of("YHOOKY_COMMIT_CHECK_LIMIT_MS", LIMIT);
    let (tell, told) = mpsc::channel();
    let own = session.clone();
    std::thread::spawn(move || {
        let _ = tell.send(check(&own));
    });
    let found = match told.recv_timeout(limit.saturating_sub(started.elapsed())) {
        Ok(found) => found,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(format!("{} 秒以内に終わらない", limit.as_secs()))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("内部の失敗".to_string()),
    };
    let found = match found {
        Ok(found) => found,
        Err(why) => {
            crate::log(&format!("commit-check: {why}"));
            return unchecked(&why, &session);
        }
    };
    // Checked after all: a later failure stops again.
    once::forget(&once_dir(), &untold(&session));
    if !found.unknown.is_empty() {
        say!(
            "yhooky commit-check: どの session にも変更の記録が無い file が commit に含まれる(手作業か、記録に残らない方法での変更)。\n{}",
            listed(found.unknown.iter())
        );
    }
    if !found.since.is_empty() {
        say!(
            "yhooky commit-check: この session の記録の後に、記録に残らない方法で変わった file が commit に含まれる。\n{}",
            listed(found.since.iter())
        );
    }
    if !found.under.is_empty() {
        say!(
            "yhooky commit-check: この session が変える前から HEAD に無い内容があった file が commit に含まれる(記録に残らない変更の上に変えた)。\n{}",
            listed(found.under.iter())
        );
    }
    if found.others.is_empty() {
        return ExitCode::SUCCESS;
    }
    let mut what: Vec<String> = found
        .others
        .iter()
        .map(|(name, change)| format!("{name}\t{change}"))
        .collect();
    what.sort_unstable();
    let key = format!(
        "others\n{session}\n{}\n{}",
        found.top.display(),
        what.join("\n")
    );
    let dir = once_dir();
    let files = listed(found.others.iter().map(|(name, _)| name));
    if !once::first_time(&dir, &key) {
        say!(
            "yhooky commit-check: 次の file は、他の session の未 commit の変更が入っている可能性があるまま commit する。\n{files}"
        );
        return ExitCode::SUCCESS;
    }
    changed::prune_marks(&dir);
    let see = docs::pointer("。", "git.md", "");
    say!(
        "yhooky commit-check: commit を止めた。次の file には、他の session が変更して、まだ commit していない内容がありうる。\n{files}\n\
         `git diff --cached -- <file>` で確認する。他の session の行があれば、自分の行だけを commit する\
         (`git stage-own-edit begin` のコピーがある file は `git stage-own-edit commit -m <message> <file>`、\
         無い file は `git apply --cached` で自分の行だけを index に入れて、path を指定せずに commit する{see})。\n\
         内容を確認したうえで、もう一度実行すれば通る(自分の行だけにして commit の内容が変わった場合は、もう一度だけ止まる)。"
    );
    ExitCode::from(STOP)
}

/// The files of the last commit against what was before it.
fn last_commit() -> Result<Vec<u8>, String> {
    const DIFF: [&str; 5] = ["diff-tree", "-r", "--raw", "-z", "--no-abbrev"];
    git(&[&DIFF[..], &["HEAD^", "HEAD"]].concat())
        // The first commit has nothing before it.
        .or_else(|_| git(&[&DIFF[..], &["--root", "--no-commit-id", "HEAD"]].concat()))
}

/// Whether the attributes in the file at `path` may have git store a file
/// otherwise than its bytes or those with `\n` for `\r\n`. Any mention
/// counts, whatever files it is for.
fn converting(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|bytes| {
        let text = String::from_utf8_lossy(&bytes);
        ["filter", "working-tree-encoding", "ident"]
            .iter()
            .any(|word| text.contains(word))
    })
}

/// The attribute file the user's settings name, or git's own place for it.
fn attributes_file() -> Option<PathBuf> {
    if let Ok(out) = git(&["config", "--path", "--get", "core.attributesFile"]) {
        let named = String::from_utf8_lossy(&out);
        return Some(PathBuf::from(windows_path(named.trim_end())));
    }
    let settings = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::home().map(|home| home.join(".config")))?;
    Some(settings.join("git").join("attributes"))
}

/// Which of the files of the last commit are in the working tree as they are
/// in HEAD, and have records or a running call: their records end. Those
/// that hold more than HEAD keep their records, moved onto what HEAD holds.
fn settle_committed() -> Result<(), String> {
    let (place, committed, settings) = std::thread::scope(|scope| {
        let committed = scope.spawn(last_commit);
        let settings = scope.spawn(attributes_file);
        // A commit of a rebase, or of a merge that put changes aside, is
        // made while those changes are not in the working tree.
        let place = top_and(&[
            "rebase-merge",
            "rebase-apply",
            "MERGE_AUTOSTASH",
            "info/attributes",
        ]);
        (place, committed.join(), settings.join())
    });
    let (top, there) = place?;
    let (attributes, aside): (Vec<PathBuf>, Vec<PathBuf>) = there
        .into_iter()
        .partition(|path| path.ends_with("info/attributes"));
    if !aside.is_empty() {
        return Ok(());
    }
    let everywhere = attributes
        .into_iter()
        .chain(settings.unwrap_or_default())
        .any(|path| converting(&path));
    let committed = committed.map_err(|_| "git diff-tree failed")??;
    let root = changed::root();
    let held: HashSet<String> = changed::running(&root)
        .into_iter()
        .flat_map(|(_, watched)| watched)
        .map(|watched| watched.key)
        .collect();
    let end = |name: &str, key: &str| {
        changed::settle(&root, key, &top.join(name), held.contains(key));
    };
    let keep = |entry: &Entry, key: &str| changed::rebase(&root, key, &entry.was, &entry.blob);
    // Whether git may convert the file `name` on the way in.
    let converts = |name: &str| {
        everywhere
            || top
                .join(name)
                .ancestors()
                .skip(1)
                .take_while(|folder| folder.starts_with(&top))
                .any(|folder| converting(&folder.join(".gitattributes")))
    };
    // Each file is told here from its bytes; those git may store otherwise
    // are left to ask git about.
    let asked = side_by_side(entries(&committed), |entry: Entry| {
        let key = changed::key(&top, &entry.name);
        // A submodule has no records.
        if entry.mode == "160000" || !(held.contains(&key) || changed::recorded(&root, &key)) {
            return None;
        }
        let file = top.join(&entry.name);
        let gone = entry.mode == "000000";
        match std::fs::symlink_metadata(&file) {
            // Gone here and in HEAD.
            Err(_) if gone => end(&entry.name, &key),
            Ok(found) if found.is_symlink() => {
                let to = std::fs::read_link(&file).ok()?;
                if changed::blob_id(to.to_string_lossy().as_bytes()) == entry.blob {
                    end(&entry.name, &key);
                } else {
                    keep(&entry, &key);
                }
            }
            Ok(found) if found.is_file() && !gone => {
                // A name with a line end cannot be given to git by lines.
                let ask = !entry.name.contains('\n')
                    && (found.len() > changed::MAX_HASHED
                        || entry.blob.len() != 40
                        || converts(&entry.name));
                if ask {
                    return Some((entry, key));
                }
                let same = std::fs::read(&file)
                    .is_ok_and(|bytes| changed::ids_of(&bytes).contains(&entry.blob));
                if same {
                    end(&entry.name, &key);
                } else {
                    keep(&entry, &key);
                }
            }
            _ => keep(&entry, &key),
        }
        None
    });
    let files: Vec<(Entry, String)> = asked.into_iter().flatten().collect();
    if files.is_empty() {
        return Ok(());
    }
    // From the top, where the hook runs.
    let names: String = files
        .iter()
        .map(|(entry, _)| format!("{}\n", entry.name))
        .collect();
    let out = git_fed(&["hash-object", "--stdin-paths"], &names)?;
    let out = String::from_utf8_lossy(&out);
    let mut blobs = out.lines();
    let told: Vec<(Entry, String, bool)> = files
        .into_iter()
        .map(|(entry, key)| {
            let same = blobs.next() == Some(entry.blob.as_str());
            (entry, key, same)
        })
        .collect();
    side_by_side(told, |(entry, key, same)| {
        if same {
            end(&entry.name, &key);
        } else {
            keep(&entry, &key);
        }
    });
    Ok(())
}

/// Runs after a commit, whoever made it. Never fails.
pub fn settle() -> ExitCode {
    crate::handles::keep_from_children();
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tell.send(settle_committed());
    });
    match told.recv_timeout(limit_of("YHOOKY_SETTLE_LIMIT_MS", SETTLE_LIMIT)) {
        Ok(Ok(())) => {}
        Ok(Err(why)) => crate::log(&format!("commit-check settle: {why}")),
        Err(_) => crate::log("commit-check settle: not finished in time"),
    }
    ExitCode::SUCCESS
}
