//! Which session changed which file, for `yhooky commit-check`
//! (src/commit_check.rs). stage-own-edit-reminder writes it: after an Edit,
//! Write, MultiEdit or Bash call, for each file whose content the call
//! changed, tracked by git or not.
//!
//! One file per changed file and session,
//! `<root>/<key of the repository's top and the path from it>/<session>`,
//! where the root is `$YHOOKY_CHANGED_STATE_DIR`, else `claude-yhooky-changed`
//! in the temporary folder. It holds a hash of the content as the change left
//! it (`deleted` for a file that is gone), and its modification time is when
//! the file was changed: the file's own modification time, kept within the
//! call. Not the time of the writing, which comes after a `git commit` in the
//! same command.
//!
//! Unlike the own marks of stage-own-edit-reminder, which say that a file
//! holds no one else's changes, a record only says that the session changed
//! the file, whatever it held before.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::once::state_dir;
use crate::text::comparable_path;

/// Records older than this are removed.
const KEPT: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// A larger file is told apart by its length and time, not read.
const MAX_HASHED: u64 = 16 * 1024 * 1024;
const DELETED: &str = "deleted";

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

/// What the file at `path` holds; None when there is no file.
pub(crate) fn fingerprint(path: &Path) -> Option<String> {
    let found = fs::symlink_metadata(path).ok()?;
    if found.is_symlink() {
        let to = fs::read_link(path).ok()?;
        return Some(format!("link:{}", to.to_string_lossy()));
    }
    if !found.is_file() {
        return None;
    }
    if found.len() > MAX_HASHED {
        let at = found.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        return Some(format!("big:{}:{}", found.len(), at.as_nanos()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.read_to_end(&mut bytes).ok()?;
    Some(sha1_smol::Sha1::from(bytes).digest().to_string())
}

/// A file as it was before a call.
#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct Watched {
    pub(crate) file: String,
    pub(crate) key: String,
    /// None when there was no file.
    pub(crate) content: Option<String>,
}

impl Watched {
    pub(crate) fn new(keys: &mut Keys, file: &Path) -> Option<Self> {
        Some(Self {
            key: keys.of(file)?,
            content: fingerprint(file),
            file: file.to_string_lossy().into_owned(),
        })
    }

    /// Records the file for `session` when its content is no longer what it
    /// was. `since` is when the call started.
    pub(crate) fn record_change(&self, session: &str, since: Option<SystemTime>) {
        let file = Path::new(&self.file);
        let now = fingerprint(file);
        if now == self.content {
            return;
        }
        record(&self.key, session, file, now.as_deref(), since);
    }
}

/// Writes that `session` changed the file of `key`, now holding `content`.
fn record(key: &str, session: &str, file: &Path, content: Option<&str>, since: Option<SystemTime>) {
    let now = SystemTime::now();
    let at = match fs::symlink_metadata(file).and_then(|m| m.modified()) {
        // A copy may keep the time of what it was made from.
        Ok(modified) => modified.max(since.unwrap_or(modified)).min(now),
        // Gone: at some time after the call started.
        Err(_) => since.unwrap_or(now),
    };
    let root = root();
    let folder = root.join(key);
    if fs::create_dir_all(&folder).is_err() {
        return;
    }
    let path = folder.join(session);
    if fs::write(&path, content.unwrap_or(DELETED)).is_err() {
        return;
    }
    if let Ok(written) = fs::File::options().write(true).open(&path) {
        let _ = written.set_modified(at);
    }
    prune(&root);
}

/// Removes old records, at most once a day.
fn prune(root: &Path) {
    let age = |path: &Path| {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
    };
    let stamp = root.join(".pruned");
    if stamp.exists() && age(&stamp).is_none_or(|age| age < DAY) {
        return;
    }
    if fs::write(&stamp, "").is_err() {
        return;
    }
    let entries = |dir: &Path| {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
    };
    // What an edit found before it, left by a call whose end no hook saw.
    for folder in entries(&root.join(".before")) {
        for path in entries(&folder) {
            if age(&path).is_some_and(|age| age > DAY) {
                let _ = fs::remove_file(&path);
            }
        }
        let _ = fs::remove_dir(&folder);
    }
    for folder in entries(root).filter(|path| path.is_dir()) {
        for path in entries(&folder) {
            if age(&path).is_some_and(|age| age > KEPT) {
                let _ = fs::remove_file(&path);
            }
        }
        // Fails while anything is left in it.
        let _ = fs::remove_dir(&folder);
    }
}

/// When each session other than `own` changed the file of `key`, the latest
/// first, and whether `own` has a record of it.
pub(crate) fn changes_of(root: &Path, key: &str, own: &str) -> (Option<SystemTime>, bool) {
    let mut others = None;
    let mut mine = false;
    for entry in fs::read_dir(root.join(key))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
    {
        if entry.file_name().to_string_lossy() == own {
            mine = true;
        } else if let Ok(at) = entry.metadata().and_then(|m| m.modified()) {
            others = others.max(Some(at));
        }
    }
    (others, mine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_old_records_once_a_day() {
        let root = tempfile::tempdir().unwrap();
        let file = |name: &str, days: u64| {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            let at = SystemTime::now() - DAY * days as u32;
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(at)
                .unwrap();
            path
        };
        let old = file("k1/s", 15);
        let kept = file("k2/s", 13);
        let edit = file(".before/s/toolu", 2);
        prune(root.path());
        assert!(!old.parent().unwrap().exists());
        assert!(kept.exists() && !edit.exists());
        let old = file("k3/s", 15);
        prune(root.path());
        assert!(old.exists(), "not again within a day");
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
