//! Which session changed which file, for `yhooky commit-check`
//! (src/commit_check.rs). stage-own-edit-reminder writes it: after an Edit,
//! Write, MultiEdit, NotebookEdit or Bash call, for each file whose content
//! the call changed, tracked by git or not.
//!
//! Under `$YHOOKY_CHANGED_STATE_DIR`, else `claude-yhooky-changed` in the
//! temporary folder:
//!
//! - `<key of the repository's top and the path from it>/<session>`: a
//!   record. Four lines: what the file held as the session's last change left
//!   it, what it held before the session first changed it, and the ids git
//!   would give what it holds, as it is and with `\n` for `\r\n`. It stands
//!   until the file in the working tree is the same as in HEAD (`yhooky
//!   commit-check settle`, run after a commit), HEAD holds what the record
//!   tells (seen by the check), or the session puts back what was there
//!   before;
//! - `<key>/.settled`: what the file held when its records were ended that
//!   way while a call was running that had named it, so that a call that
//!   committed its own change records nothing when it ends;
//! - `.running/<session>/<tool_use_id>`: what the files a running Bash call
//!   may change held before it, from its start to its end. The same for an
//!   edit tool under `.editing`, which the check does not read: an edit
//!   commits nothing, and one that fails or is refused may end unseen.
//!
//! Unlike the own marks of stage-own-edit-reminder, which say that a file
//! holds no one else's changes, a record only says that the session changed
//! the file, whatever it held before.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::once::state_dir;
use crate::text::comparable_path;

/// Records older than this are removed.
const KEPT: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// A Bash call that has not ended after this long is no longer taken as
/// running: its end was not seen (interrupted, or refused at the permission
/// prompt). Claude Code stops one that runs for longer than ten minutes.
const RUNNING: Duration = Duration::from_secs(15 * 60);
/// A larger file is told apart by its length and time, not read.
pub(crate) const MAX_HASHED: u64 = 16 * 1024 * 1024;
/// How much is read for one call, all files together; past it a file is told
/// apart as a large one is.
pub(crate) const MAX_READ: u64 = 32 * 1024 * 1024;
/// How long one removal of old records may take; the next one goes on.
const PRUNE_FOR: Duration = Duration::from_millis(300);
/// What stands for a file that is not there.
pub(crate) const GONE: &str = "deleted";
/// What stands for a content before a change that was not seen.
const UNSEEN: &str = "?";

/// The folder the records are in.
pub(crate) fn root() -> PathBuf {
    state_dir("YHOOKY_CHANGED_STATE_DIR", "claude-yhooky-changed")
}

/// A session's id as a file name (cut down as git-stage-own-edit does);
/// None when nothing is left.
pub(crate) fn session_name(id: &str) -> Option<String> {
    let name: String = id
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The key of the file `rel` in the repository at `top` ([`real`]).
pub(crate) fn key(top: &Path, rel: &str) -> String {
    // The file system takes the name in any case there.
    let rel = if cfg!(any(windows, target_os = "macos")) {
        rel.to_lowercase()
    } else {
        rel.to_string()
    };
    let top = comparable_path(&top.to_string_lossy());
    sha1_smol::Sha1::from(format!("{top}\n{rel}").as_bytes())
        .digest()
        .to_string()
}

/// The folder `path` really is: links taken to where they lead.
pub(crate) fn real(path: &Path) -> Option<PathBuf> {
    let real = fs::canonicalize(path).ok()?;
    let text = real.to_string_lossy();
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    };
    Some(PathBuf::from(text.replace('\\', "/")))
}

/// Finds the keys of files, there or not. Keeps what it found of folders.
#[derive(Default)]
pub(crate) struct Keys(HashMap<PathBuf, Option<(PathBuf, Option<PathBuf>)>>);

impl Keys {
    /// The key of the file at `path` (an absolute path); None outside a
    /// repository and inside a `.git`.
    pub(crate) fn of(&mut self, path: &Path) -> Option<String> {
        let parent = path.parent()?;
        let (folder, top) = self
            .0
            .entry(parent.to_path_buf())
            .or_insert_with(|| folder_of(parent))
            .clone()?;
        let full = folder.join(path.file_name()?);
        let top = top?;
        let rel = full.strip_prefix(&top).ok()?.to_string_lossy();
        let rel = rel.replace('\\', "/");
        let inside_git = rel.split('/').any(|part| part.eq_ignore_ascii_case(".git"));
        (!inside_git).then(|| key(&top, &rel))
    }
}

/// The real path of the folder `dir`, which may be gone in part, and the top
/// of its repository.
fn folder_of(dir: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let there = dir.ancestors().find(|folder| folder.is_dir())?;
    let gone = dir.strip_prefix(there).ok()?;
    let there = real(there)?;
    let top = there
        .ancestors()
        .find(|folder| folder.join(".git").exists())
        .map(Path::to_path_buf);
    let folder = if gone.as_os_str().is_empty() {
        there
    } else {
        there.join(gone)
    };
    Some((folder, top))
}

fn hash(bytes: &[u8]) -> String {
    sha1_smol::Sha1::from(bytes).digest().to_string()
}

/// A file told apart without reading it.
fn by_size(found: &fs::Metadata) -> Option<String> {
    let at = found.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("big:{}:{}", found.len(), at.as_nanos()))
}

fn read_hash(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.read_to_end(&mut bytes).ok()?;
    Some(hash(&bytes))
}

/// What the file at `path` holds; None when there is no file. `left` is how
/// much may still be read.
pub(crate) fn fingerprint(path: &Path, left: &mut u64) -> Option<String> {
    let found = fs::symlink_metadata(path).ok()?;
    if found.is_symlink() {
        let to = fs::read_link(path).ok()?;
        return Some(format!("link:{}", to.to_string_lossy()));
    }
    if !found.is_file() {
        return None;
    }
    if found.len() > MAX_HASHED || found.len() > *left {
        return by_size(&found);
    }
    *left -= found.len();
    read_hash(path)
}

/// What the file at `path` holds now, told the way `was` tells it.
fn now_as(path: &Path, was: Option<&str>) -> String {
    let now = match fs::symlink_metadata(path) {
        Ok(found) if found.is_file() && was.is_some_and(|was| was.starts_with("big:")) => {
            by_size(&found)
        }
        // What was read before is read again, whatever its size.
        Ok(found) if found.is_file() && was.is_some_and(|was| was != GONE) => read_hash(path),
        _ => fingerprint(path, &mut MAX_READ.clone()),
    };
    now.unwrap_or_else(|| GONE.to_string())
}

/// Whether the file at `path` holds what `was` tells.
pub(crate) fn still(path: &Path, was: &str) -> bool {
    now_as(path, Some(was)) == was
}

/// The id of a git blob holding `bytes`, in a repository that names its
/// objects by SHA-1.
pub(crate) fn blob_id(bytes: &[u8]) -> String {
    let mut sha = sha1_smol::Sha1::from(format!("blob {}\0", bytes.len()).as_bytes());
    sha.update(bytes);
    sha.digest().to_string()
}

/// The ids git may give what the file at `path` holds: as it is, and with
/// the line ends it is stored with under `core.autocrlf`. None for a file
/// that is not there or too large to read.
fn blobs(path: &Path) -> Option<[String; 2]> {
    let found = fs::symlink_metadata(path).ok()?;
    if found.is_symlink() {
        let id = blob_id(fs::read_link(path).ok()?.to_string_lossy().as_bytes());
        return Some([id.clone(), id]);
    }
    if !found.is_file() || found.len() > MAX_HASHED {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let raw = blob_id(&bytes);
    if !bytes.windows(2).any(|pair| pair == b"\r\n") {
        return Some([raw.clone(), raw]);
    }
    let mut lf = Vec::with_capacity(bytes.len());
    for (at, byte) in bytes.iter().enumerate() {
        if *byte != b'\r' || bytes.get(at + 1) != Some(&b'\n') {
            lf.push(*byte);
        }
    }
    Some([raw, blob_id(&lf)])
}

/// A file as it was before a call.
#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct Watched {
    pub(crate) file: String,
    pub(crate) key: String,
    /// [`GONE`] when there was no file.
    pub(crate) content: String,
}

impl Watched {
    /// The file, and for a link to a file also the file it leads to, which
    /// is what an edit through the link changes.
    pub(crate) fn of(keys: &mut Keys, file: &Path, left: &mut u64) -> Vec<Self> {
        let linked = fs::symlink_metadata(file)
            .is_ok_and(|found| found.is_symlink())
            .then(|| real(file))
            .flatten()
            .filter(|to| to.is_file());
        std::iter::once(file.to_path_buf())
            .chain(linked)
            .filter_map(|file| {
                Some(Self {
                    key: keys.of(&file)?,
                    content: fingerprint(&file, left).unwrap_or_else(|| GONE.to_string()),
                    file: file.to_string_lossy().into_owned(),
                })
            })
            .collect()
    }
}

/// Where the calls of one kind are kept while they run.
#[derive(Clone, Copy)]
pub(crate) enum Held {
    Bash,
    Edit,
}

impl Held {
    fn folder(self) -> &'static str {
        match self {
            Held::Bash => ".running",
            Held::Edit => ".editing",
        }
    }
}

/// Keeps what a call found before it, while it runs.
pub(crate) fn hold(kind: Held, session: &str, call: &str, watched: &[Watched]) {
    let folder = root().join(kind.folder()).join(session);
    if let Ok(text) = serde_json::to_string(watched)
        && fs::create_dir_all(&folder).is_ok()
    {
        let _ = fs::write(folder.join(call), text);
    }
}

/// Takes back what [`hold`] kept for a call that has ended.
pub(crate) fn release(kind: Held, session: &str, call: &str) -> Option<Vec<Watched>> {
    let path = root().join(kind.folder()).join(session).join(call);
    let text = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    serde_json::from_str(&text).ok()
}

fn entries(dir: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
}

/// What the running Bash calls found, each with its session.
pub(crate) fn running(root: &Path) -> Vec<(String, Vec<Watched>)> {
    let mut running = Vec::new();
    for session in entries(&root.join(".running")) {
        let name = session.file_name().to_string_lossy().into_owned();
        for call in entries(&session.path()) {
            let fresh = age(&call.path()).is_none_or(|age| age < RUNNING);
            if fresh
                && let Ok(text) = fs::read_to_string(call.path())
                && let Ok(watched) = serde_json::from_str(&text)
            {
                running.push((name.clone(), watched));
            }
        }
    }
    running
}

/// Records for `session` each of `watched` that no longer holds what it did.
pub(crate) fn record_changes(session: &str, watched: &[Watched]) {
    for watched in watched {
        let now = now_as(Path::new(&watched.file), Some(&watched.content));
        if now != watched.content {
            let file = Path::new(&watched.file);
            record(&watched.key, session, file, Some(&watched.content), &now);
        }
    }
}

/// Records for `session` the file at `path`, changed by a call whose start
/// was not seen.
pub(crate) fn record_unseen(session: &str, path: &Path) {
    if let Some(key) = Keys::default().of(path) {
        record(&key, session, path, None, &now_as(path, None));
    }
}

/// Writes that `session` changed the file of `key` at `file`, which held
/// `before` and now holds `after`.
fn record(key: &str, session: &str, file: &Path, before: Option<&str>, after: &str) {
    let root = root();
    let folder = root.join(key);
    let own = folder.join(session);
    let settled = fs::read_to_string(folder.join(".settled")).unwrap_or_default();
    // Committed before the call that made the change ended.
    if settled.lines().any(|line| line == after) {
        let _ = fs::remove_file(own);
        return;
    }
    let first = fs::read_to_string(&own)
        .ok()
        .and_then(|text| text.lines().nth(1).map(str::to_string));
    let base = first.as_deref().or(before).unwrap_or(UNSEEN);
    // Put back as it was before the session came.
    if after == base {
        let _ = fs::remove_file(own);
        return;
    }
    let [raw, lf] = blobs(file).unwrap_or_default();
    let text = format!("{after}\n{base}\n{raw}\n{lf}\n");
    if fs::create_dir_all(&folder).is_err() || fs::write(&own, text).is_err() {
        return;
    }
    let _ = fs::remove_file(folder.join(".settled"));
    prune(&root);
}

/// Whether the record `text` tells what HEAD holds, `head` being the id of
/// the file there, all zeros when it is not there.
fn committed(text: &str, head: &str) -> bool {
    let mut lines = text.lines();
    let content = lines.next().unwrap_or_default();
    if head.bytes().all(|b| b == b'0') {
        return content == GONE;
    }
    lines.skip(1).any(|id| id == head)
}

/// What `session`'s record of the file of `key` says the file held, and
/// whether another session has a record that stands. A record of another
/// session that tells what HEAD holds (`head`, as in [`committed`]) is at its
/// end, and is removed: the post-commit hook may be missing or cut off.
pub(crate) fn records(root: &Path, key: &str, session: &str, head: &str) -> (Option<String>, bool) {
    let mut own = None;
    let mut others = false;
    for entry in entries(&root.join(key)) {
        let name = entry.file_name();
        if name == ".settled" {
            continue;
        }
        let text = fs::read_to_string(entry.path()).unwrap_or_default();
        if name.to_string_lossy() == session {
            own = text.lines().next().map(str::to_string);
        } else if committed(&text, head) {
            let _ = fs::remove_file(entry.path());
        } else {
            others = true;
        }
    }
    (own, others)
}

/// Whether any session has a record of the file of `key`.
pub(crate) fn recorded(root: &Path, key: &str) -> bool {
    entries(&root.join(key)).any(|entry| entry.file_name() != ".settled")
}

/// Ends the records of the file of `key`, which is at `file` as in HEAD.
/// `running`: a call that has not ended named the file, and may yet record
/// it.
pub(crate) fn settle(root: &Path, key: &str, file: &Path, running: bool) {
    let folder = root.join(key);
    if !running {
        for entry in entries(&folder) {
            let _ = fs::remove_file(entry.path());
        }
        let _ = fs::remove_dir(&folder);
        return;
    }
    let mut held = Vec::new();
    match fs::symlink_metadata(file) {
        Err(_) => held.push(GONE.to_string()),
        Ok(found) => {
            // Both ways a later record may tell it.
            held.extend(fingerprint(file, &mut MAX_READ.clone()));
            if found.is_file() {
                held.extend(by_size(&found));
            }
        }
    }
    if fs::create_dir_all(&folder).is_err() {
        return;
    }
    for entry in entries(&folder) {
        let _ = fs::remove_file(entry.path());
    }
    let _ = fs::write(folder.join(".settled"), held.join("\n"));
}

fn age(path: &Path) -> Option<Duration> {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok())
}

/// Removes the files in `dir` older than `kept`, and `dir` when nothing is
/// left.
fn empty_old(dir: &Path, kept: Duration) {
    for entry in entries(dir) {
        if age(&entry.path()).is_some_and(|age| age > kept) {
            let _ = fs::remove_file(entry.path());
        }
    }
    // Fails while anything is left in it.
    let _ = fs::remove_dir(dir);
}

/// Removes old records, a pass a day. A pass that takes long is stopped, and
/// the next write goes on from where it was.
fn prune(root: &Path) {
    prune_for(root, PRUNE_FOR);
}

fn prune_for(root: &Path, time: Duration) {
    let done = root.join(".pruned");
    let reached = root.join(".pruning");
    let from = fs::read_to_string(&reached).ok();
    if from.is_none() && done.exists() && age(&done).is_none_or(|age| age < DAY) {
        return;
    }
    let started = Instant::now();
    if from.is_none() {
        // What running calls left, whose end no hook saw.
        for kind in [Held::Bash, Held::Edit] {
            for session in entries(&root.join(kind.folder())) {
                empty_old(&session.path(), DAY);
            }
        }
    }
    let mut names: Vec<String> = entries(root)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .filter(|name| from.as_ref().is_none_or(|from| name > from))
        .collect();
    names.sort_unstable();
    for name in names {
        empty_old(&root.join(&name), KEPT);
        if started.elapsed() >= time {
            let _ = fs::write(&reached, name);
            return;
        }
    }
    let _ = fs::remove_file(&reached);
    let _ = fs::write(&done, "");
}

/// Removes the files in `dir` older than the records are kept, once a day.
pub(crate) fn prune_marks(dir: &Path) {
    let done = dir.join(".pruned");
    if done.exists() && age(&done).is_none_or(|age| age < DAY) {
        return;
    }
    let started = Instant::now();
    for entry in entries(dir) {
        if age(&entry.path()).is_some_and(|age| age > KEPT) {
            let _ = fs::remove_file(entry.path());
        }
        if started.elapsed() >= PRUNE_FOR {
            return;
        }
    }
    let _ = fs::write(&done, "");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(root: &Path, name: &str, days: u32) -> PathBuf {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        let at = SystemTime::now() - DAY * days;
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(at)
            .unwrap();
        path
    }

    #[test]
    fn removes_old_records_once_a_day() {
        let root = tempfile::tempdir().unwrap();
        let old = made(root.path(), "k1/s", 15);
        let kept = made(root.path(), "k2/s", 13);
        let held = made(root.path(), ".running/s/toolu", 2);
        let edit = made(root.path(), ".editing/s/toolu", 2);
        prune(root.path());
        assert!(!old.parent().unwrap().exists());
        assert!(kept.exists() && !held.exists() && !edit.exists());
        let old = made(root.path(), "k3/s", 15);
        prune(root.path());
        assert!(old.exists(), "not again within a day");
    }

    #[test]
    fn a_pass_out_of_time_is_gone_on_with() {
        let root = tempfile::tempdir().unwrap();
        let old: Vec<PathBuf> = (0..3)
            .map(|n| made(root.path(), &format!("k{n}/s"), 15))
            .collect();
        for gone in 1..=3 {
            assert!(!root.path().join(".pruned").exists());
            prune_for(root.path(), Duration::ZERO);
            assert_eq!(old.iter().filter(|path| !path.exists()).count(), gone);
        }
        prune_for(root.path(), Duration::ZERO);
        assert!(root.path().join(".pruned").exists());
    }

    #[test]
    fn reads_no_more_than_it_may() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a");
        fs::write(&file, "0123456789").unwrap();
        let mut left = 15;
        let read = fingerprint(&file, &mut left).unwrap();
        let sized = fingerprint(&file, &mut left).unwrap();
        assert!(!read.starts_with("big:") && sized.starts_with("big:10:"));
        // Each is compared the way it was told.
        assert!(still(&file, &read) && still(&file, &sized));
        fs::write(&file, "9876543210x").unwrap();
        assert!(!still(&file, &read) && !still(&file, &sized));
    }

    #[test]
    fn a_link_to_a_file_is_watched_with_the_file() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("r/.git")).unwrap();
        fs::write(root.path().join("r/a.md"), "one").unwrap();
        let link = root.path().join("link.md");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(root.path().join("r/a.md"), &link);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(root.path().join("r/a.md"), &link);
        // Making a link needs a right that not every Windows account has.
        if made.is_err() {
            return;
        }
        let watched = Watched::of(&mut Keys::default(), &link, &mut MAX_READ.clone());
        assert_eq!(watched.len(), 1, "the link itself is in no repository");
        assert!(watched[0].file.ends_with("a.md"));
    }

    #[test]
    fn names_a_content_as_git_does() {
        // `git hash-object` of an empty file, and of "a\n".
        assert_eq!(blob_id(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(blob_id(b"a\n"), "78981922613b2afb6025042ff6bd878ac1994e85");
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a");
        fs::write(&file, "a\r\n").unwrap();
        let [raw, lf] = blobs(&file).unwrap();
        assert_eq!((raw, lf), (blob_id(b"a\r\n"), blob_id(b"a\n")));
    }

    #[test]
    fn cuts_a_session_id_down_to_a_name() {
        assert_eq!(session_name("a-1_b"), Some("a-1_b".to_string()));
        assert_eq!(session_name("../x y"), Some("xy".to_string()));
        assert_eq!(session_name("./"), None);
    }

    #[test]
    fn a_file_has_one_key_there_or_not() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("r/.git")).unwrap();
        fs::create_dir_all(root.path().join("r/d")).unwrap();
        let file = root.path().join("r/d/a.md");
        fs::write(&file, "one").unwrap();
        let there = Keys::default().of(&file).unwrap();
        fs::remove_dir_all(root.path().join("r/d")).unwrap();
        assert_eq!(Keys::default().of(&file), Some(there));
        assert_eq!(Keys::default().of(&root.path().join("r/.git/x")), None);
        assert_eq!(Keys::default().of(&root.path().join("a.md")), None);
    }
}
