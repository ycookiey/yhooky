//! stage-own-edit-reminder (PreToolUse, Edit|Write|Bash; PostToolUse,
//! Edit|Write|MultiEdit|Bash). What a Bash call changes is in `shell_edits`.
//!
//! Editing a file that already has uncommitted changes (another session's
//! or tool's) leaves no way to commit only this edit later, unless a copy
//! was kept first with `git stage-own-edit begin <file>`. The first edit of
//! a tracked file that differs from HEAD and has no such copy is stopped,
//! once per session and file; the same edit sent again goes through. A file
//! this session first edits while it matches HEAD is remembered too: its
//! later changes are this session's own, so its next edits are not stopped
//! (2026-10-12: a second Edit of the same file in one reply was stopped by the
//! changes the first had just made, and the stop went unnoticed). As a
//! note added to the context, the reminder arrived with the edit's result,
//! after the file had changed, and copies were not kept (2026-10-11). The
//! copy is where git-stage-own-edit keeps it:
//! `<git-path stage-own-edit>/<sha1 of the repo-relative path>.<session id>`,
//! or without the session id (the name every session shares: used by a
//! `begin` that knows no session, and by older versions of
//! git-stage-own-edit). The session's own copy is looked for first.
//!
//! A copy stays behind
//! when `stage` fails or the file is committed another way. A copy counts
//! only while it matches the file byte for byte, as it does right after
//! `begin`; the edit that passes on it is remembered, so the edits after it
//! pass on the mark (2026-10-15: a copy left by a failed `stage` four days
//! earlier let another session's first edit through, and its commit took
//! the other session's lines along).
//!
//! After each Edit, Write or MultiEdit of a file with a mark (PostToolUse),
//! the mark records a hash of the file as the edit left it. git-add-own-check
//! trusts the mark only while the file still has that hash: a file changed
//! after this session's last edit (from the shell, or by another session)
//! may hold lines that are not this session's. An edit that
//! begins on a file changed since the hash was recorded would record those
//! changes as this session's: the mark notes instead that the file changed,
//! and keeps that for the rest of the session. The mark of a file whose
//! first edit was stopped for changes already in it, or went through on a
//! `begin` copy, is written that way from the start: the edits go through,
//! but the changes in the file before them may be another session's.
//!
//! Apart from the marks, this check records which session changed which
//! file, for `yhooky commit-check` (src/changed.rs): after an Edit, Write,
//! MultiEdit or Bash call that changed a file's content, whatever the file
//! held before and whether git tracks it or not.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use super::shell_edits;
use crate::changed;
use crate::docs;
use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::text::{comparable_path, windows_path};

const ID: &str = "stage-own-edit-reminder";

/// What `git -C <dir> <args>` printed, trimmed, when it succeeded.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The key a file is kept under, here and by git-stage-own-edit: the sha1
/// of its path from the repository's top.
pub(crate) fn path_hash(rel: &str) -> String {
    sha1_smol::Sha1::from(rel.as_bytes()).digest().to_string()
}

/// The key a file's own mark is kept under: the sha1 of the repository's
/// top and the file's path from it. Not the path alone (as the copy is
/// kept, in the repository itself): the marks of a session are all in one
/// folder, and a file of the same path in another repository is not this
/// one.
pub fn mark_key(top: &Path, rel: &str) -> String {
    path_hash(&format!(
        "{}\n{rel}",
        comparable_path(&top.to_string_lossy())
    ))
}

/// The session's id, or "none" when the hook was not given one.
pub(crate) fn session(input: &Input) -> String {
    match input.text("session_id") {
        s if s.is_empty() => "none".to_string(),
        s => s,
    }
}

/// Where this check notes that the session's changes to a file are its
/// own. git-add-own-check reads the same mark.
pub(crate) fn own_mark(input: &Input, hash: &str) -> PathBuf {
    std::env::temp_dir()
        .join("claude-stage-own-edit-reminder")
        .join(session(input))
        .join(hash)
}

/// The path of `path` from its repository's top, when git tracks it. The
/// keys of the file's mark and copy are made from it.
///
/// Read with `-z`: without it git prints a path that has a character
/// outside ASCII in quotes with escapes (`"a/\346\227\245.md"`,
/// `core.quotepath`), which names no file, so such a file would count as
/// unchanged, and its key would differ from the one git-stage-own-edit
/// makes.
pub(crate) fn tracked_rel(path: &Path) -> Option<String> {
    let (dir, name) = (path.parent()?, path.file_name()?.to_string_lossy());
    git(
        dir,
        &[
            "ls-files",
            "-z",
            "--full-name",
            "--error-unmatch",
            "--",
            &name,
        ],
    )
    .map(|rel| rel.trim_end_matches('\0').to_string())
    .filter(|rel| !rel.is_empty())
}

/// The sha1 of the file's bytes, as an own mark records it.
pub(crate) fn content_hash(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| sha1_smol::Sha1::from(bytes).digest().to_string())
}

/// What an own mark holds, in place of a hash, once the file was found
/// changed since this session's last edit, as the next edit began, or
/// when the session's first edit of the file was stopped for changes
/// already in it or went through on a `begin` copy. The mark stays so for
/// the rest of the session.
pub(crate) const CHANGED: &str = "changed";

/// Whether the file at `path` is as this session's last Edit, Write or
/// MultiEdit left it, by the hash its own mark recorded. A mark without a
/// hash (written before the first edit finished, or by an earlier version),
/// or one that holds `CHANGED`, does not match.
pub(crate) fn as_last_edited(mark: &Path, path: &Path) -> bool {
    let Ok(recorded) = fs::read_to_string(mark) else {
        return false;
    };
    let recorded = recorded.trim();
    !recorded.is_empty() && content_hash(path).as_deref() == Some(recorded)
}

/// Whether `rel` in the repository at `top` is as in HEAD, byte for byte.
///
/// `--no-textconv`: with a text conversion set for the file (Git for
/// Windows sets one for PDF and Word files), `--quiet` compares the
/// converted text, and a file written again with the same text would count as
/// unchanged.
pub(crate) fn unchanged(top: &Path, rel: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(top)
        .args(["diff", "--quiet", "--no-textconv", "HEAD", "--", rel])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A repository: its top, and the folder where `git stage-own-edit begin`
/// keeps its copies.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Home {
    pub(crate) top: PathBuf,
    pub(crate) store: PathBuf,
}

/// What the disk says of the repository a folder is in.
enum OnDisk {
    In(Home),
    /// No folder above has a `.git`.
    None,
    /// Something the reading here does not follow: git is asked.
    Unsure,
}

/// Whether a repository's settings put its working tree elsewhere, or may:
/// `core.worktree`, `core.bare`, an include. `extensions.worktreeConfig` only
/// adds a `config.worktree` to read the same way, and a branch whose name
/// holds `worktree` moves nothing.
fn may_move_the_tree(config: &str) -> bool {
    config.to_lowercase().lines().any(|line| {
        let line = line.trim();
        if line.starts_with("[include") {
            return true;
        }
        // A key may follow its section on one line.
        let key = match line.strip_prefix('[') {
            Some(section) => section.rsplit_once(']').map_or("", |(_, key)| key.trim()),
            None => line,
        };
        let name = key.split(['=', ' ', '\t']).next().unwrap_or(key);
        name == "worktree" || (name == "bare" && key.ends_with("true"))
    })
}

/// The repository `dir` is in, read from the `.git` above the folder `dir`
/// really is (a link or a junction taken to where it leads), so that no git
/// is started for it: each start takes a good part of the time the hook has.
fn home_on_disk(dir: &Path) -> OnDisk {
    let moved = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    ];
    if moved.iter().any(|name| std::env::var_os(name).is_some()) {
        return OnDisk::Unsure;
    }
    let Ok(real) = fs::canonicalize(dir) else {
        return OnDisk::Unsure;
    };
    let real = real.to_string_lossy();
    let real = real.strip_prefix(r"\\?\").unwrap_or(&real);
    let real = Path::new(real);
    // A share is written otherwise than git writes it, and inside a `.git`
    // there is no working tree.
    if real.to_string_lossy().starts_with("UNC\\")
        || real.components().any(|part| part.as_os_str() == ".git")
    {
        return OnDisk::Unsure;
    }
    for folder in real.ancestors() {
        let dot = folder.join(".git");
        let Ok(found) = fs::metadata(&dot) else {
            continue;
        };
        let gitdir = if found.is_dir() {
            dot
        } else {
            // A linked worktree or a submodule: the file names its folder.
            let Some(named) = fs::read_to_string(&dot).ok().and_then(|text| {
                let named = text.strip_prefix("gitdir: ")?;
                Some(PathBuf::from(windows_path(named.trim_end())))
            }) else {
                return OnDisk::Unsure;
            };
            folder.join(named)
        };
        if !gitdir.join("HEAD").is_file() {
            return OnDisk::Unsure;
        }
        // A linked worktree's settings are with the repository it is of.
        let common = match fs::read_to_string(gitdir.join("commondir")) {
            Ok(to) => gitdir.join(windows_path(to.trim_end())),
            Err(_) => gitdir.clone(),
        };
        let Ok(config) = fs::read_to_string(common.join("config")) else {
            return OnDisk::Unsure;
        };
        // The settings of this worktree alone, where the repository has them.
        let own = fs::read_to_string(gitdir.join("config.worktree")).unwrap_or_default();
        if may_move_the_tree(&config) || may_move_the_tree(&own) {
            return OnDisk::Unsure;
        }
        let top = PathBuf::from(folder.to_string_lossy().replace('\\', "/"));
        let store = gitdir.join("stage-own-edit");
        return OnDisk::In(Home { top, store });
    }
    OnDisk::None
}

/// The repository `dir` is in.
pub(crate) fn home_of(dir: &Path) -> Option<Home> {
    match home_on_disk(dir) {
        OnDisk::In(home) => Some(home),
        OnDisk::None => None,
        OnDisk::Unsure => home_by_git(dir),
    }
}

/// [`home_of`], asked of one git.
fn home_by_git(dir: &Path) -> Option<Home> {
    let said = git(
        dir,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-path",
            "stage-own-edit",
        ],
    )?;
    let (top, store) = said.split_once('\n')?;
    let top = PathBuf::from(windows_path(top.trim_end()));
    let store = PathBuf::from(windows_path(store));
    let store = if store.is_absolute() {
        store
    } else {
        // Printed as seen from `dir` (`../.git/stage-own-edit`). Taken from
        // the top instead: `..` after a `dir` that is a link would lead to
        // where the link is, not to the folder it names.
        let from_top: PathBuf = store
            .components()
            .skip_while(|part| *part == Component::ParentDir)
            .collect();
        top.join(from_top)
    };
    Some(Home { top, store })
}

/// Where `store` holds the copy of the file `hash` names for the session
/// `session_id`: under the session's own name when there is such a copy,
/// else under the name every session shares. The session id is cut down
/// as git-stage-own-edit does (letters, digits, `-` and `_`).
pub(crate) fn copy_in(store: &Path, hash: &str, session_id: &str) -> PathBuf {
    let session: String = session_id
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    let own = store.join(format!("{hash}.{session}"));
    if !session.is_empty() && own.is_file() {
        own
    } else {
        store.join(hash)
    }
}

/// The file an Edit, Write or MultiEdit names, when it exists.
fn edited_file(input: &Input) -> Option<PathBuf> {
    let path = input.text("tool_input.file_path");
    if path.is_empty() {
        return None;
    }
    let path = PathBuf::from(windows_path(&path.replace('\\', "/")));
    path.is_file().then_some(path)
}

/// Where what an Edit, Write or MultiEdit found before it is kept, by the
/// call's id; None without an id or a session.
fn edit_record(input: &Input) -> Option<PathBuf> {
    let id = changed::session_name(&input.text("tool_use_id"))?;
    let session = changed::session_name(&input.text("session_id"))?;
    Some(changed::root().join(".before").join(session).join(id))
}

/// The path an Edit, Write or MultiEdit names, whether there is a file or
/// not.
fn named_path(input: &Input) -> Option<PathBuf> {
    let path = input.text("tool_input.file_path");
    (!path.is_empty()).then(|| PathBuf::from(windows_path(&path.replace('\\', "/"))))
}

/// Before an Edit, Write or MultiEdit: what the file was, for the record of
/// the change (src/changed.rs).
fn watch_edit(input: &Input) {
    let (Some(record), Some(path)) = (edit_record(input), named_path(input)) else {
        return;
    };
    let Some(watched) = changed::Watched::new(&mut changed::Keys::default(), &path) else {
        return;
    };
    let before = EditBefore {
        at: std::time::SystemTime::now(),
        watched,
    };
    if let (Some(parent), Ok(text)) = (record.parent(), serde_json::to_string(&before))
        && fs::create_dir_all(parent).is_ok()
    {
        let _ = fs::write(&record, text);
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct EditBefore {
    at: std::time::SystemTime,
    watched: changed::Watched,
}

/// After an Edit, Write or MultiEdit: records that the session changed the
/// file, unless it holds what it held before. Without what was kept before
/// (no hook ran then), the call that succeeded counts as a change.
fn record_change(input: &Input) {
    let (Some(session), Some(path)) = (
        changed::session_name(&input.text("session_id")),
        named_path(input),
    ) else {
        return;
    };
    let kept = edit_record(input).and_then(|record| {
        let text = fs::read_to_string(&record).ok()?;
        let _ = fs::remove_file(&record);
        serde_json::from_str::<EditBefore>(&text).ok()
    });
    match kept {
        Some(before) => before.watched.record_change(&session, Some(before.at)),
        None => {
            if let Some(key) = changed::Keys::default().of(&path) {
                let file = path.to_string_lossy().into_owned();
                let watched = changed::Watched {
                    file,
                    key,
                    content: None,
                };
                watched.record_change(&session, None);
            }
        }
    }
}

/// After an edit of a file with an own mark, records in the mark the hash
/// of the file as the edit left it.
fn record_edit(input: &Input) {
    // Without any mark in this session there is nothing to record, and no
    // git to start.
    if !own_mark(input, "").is_dir() {
        return;
    }
    let Some(path) = edited_file(input) else {
        return;
    };
    let Some(rel) = tracked_rel(&path) else {
        return;
    };
    let Some(top) = path
        .parent()
        .and_then(|dir| git(dir, &["rev-parse", "--show-toplevel"]))
    else {
        return;
    };
    let mark = own_mark(input, &mark_key(Path::new(&top), &rel));
    if !mark.is_file() {
        return;
    }
    if fs::read_to_string(&mark).is_ok_and(|recorded| recorded.trim() == CHANGED) {
        return;
    }
    if let Some(hash) = content_hash(&path) {
        let _ = fs::write(&mark, hash);
    }
}

pub fn run(input: &Input) -> Vec<Finding> {
    let tool = input.tool();
    match input.event().as_str() {
        "PostToolUse" if matches!(tool.as_str(), "Edit" | "Write" | "MultiEdit") => {
            record_change(input);
            record_edit(input);
            return Vec::new();
        }
        "PreToolUse" if tool == "Bash" => {
            shell_edits::before(input);
            return Vec::new();
        }
        "PostToolUse" | "PostToolUseFailure" if tool == "Bash" => {
            shell_edits::after(input);
            return Vec::new();
        }
        "PreToolUse" if tool == "Edit" || tool == "Write" => watch_edit(input),
        "PreToolUse" if tool == "MultiEdit" => {
            watch_edit(input);
            return Vec::new();
        }
        _ => return Vec::new(),
    }
    let Some(path) = edited_file(input) else {
        return Vec::new();
    };
    let Some(Home { top, store }) = path.parent().and_then(home_of) else {
        return Vec::new();
    };
    let Some(rel) = tracked_rel(&path) else {
        return Vec::new();
    };
    let hash = path_hash(&rel);
    let mark = own_mark(input, &mark_key(&top, &rel));
    let remember = |content: &str| {
        mark.parent()
            .is_some_and(|parent| fs::create_dir_all(parent).is_ok())
            && fs::write(&mark, content).is_ok()
    };
    if mark.exists() {
        // Changed since this session's last edit: this edit's hash would
        // take those changes in as its own.
        let recorded = fs::read_to_string(&mark).unwrap_or_default();
        let recorded = recorded.trim();
        if !recorded.is_empty()
            && recorded != CHANGED
            && content_hash(&path).as_deref() != Some(recorded)
        {
            let _ = fs::write(&mark, CHANGED);
        }
        return Vec::new();
    }
    if unchanged(&top, &rel) {
        // This session's edit is the first change: later ones are its own.
        let _ = remember("");
        return Vec::new();
    }
    let copy = copy_in(&store, &hash, &input.text("session_id"));
    let kept = fs::read(&copy).ok();
    if kept.is_some() && kept == fs::read(&path).ok() {
        // Kept by `begin` just now: the edit goes through, but the file
        // may hold another session's lines, so `git add` is not trusted
        // with it (git-add-own-check asks for `git stage-own-edit stage`).
        let _ = remember(CHANGED);
        return Vec::new();
    }
    // The file holds changes that may not be this session's: the edit sent
    // again goes through, but its hash is not recorded, so `git add` of the
    // file is stopped once too.
    if !remember(CHANGED) {
        // Without a place to remember it, a stop would come back every time.
        return Vec::new();
    }
    let stale = if kept.is_some() {
        "store にあるコピーは現在の file と異なる(以前の begin で残ったものか、他 session の begin の後に変更されたもの)。"
    } else {
        ""
    };
    let see = docs::pointer("。", "git.md", "");
    vec![Finding::new(
        ID,
        Kind::Deny,
        format!(
            "{rel} には HEAD からの未コミットの変更がある(他 session の作業かもしれない)。この file の初回の編集なので一度ブロックした。{stale}\
             今回の編集を後で単独で commit するなら、先に `git stage-own-edit begin {rel}` を repo の top で実行してから、\
             同じ編集を再実行する(commit 時は `git stage-own-edit stage {rel}` で自分の行だけを stage する{see})。\
             単独で commit しないなら、そのまま再実行すれば通る。"
        ),
    )]
}

#[cfg(test)]
mod tests {
    use super::may_move_the_tree;

    #[test]
    fn tells_the_settings_that_move_the_tree() {
        for config in [
            "[core]\n\tworktree = ../x",
            "[core] worktree = ../x",
            "[core]\n\tbare = true",
            "[include]\n\tpath = x",
            "[includeIf \"gitdir:x\"]\n\tpath = y",
        ] {
            assert!(may_move_the_tree(config), "{config}");
        }
        for config in [
            "[core]\n\tbare = false",
            "[extensions]\n\tworktreeConfig = true",
            "[branch \"worktree-a\"]\n\tremote = origin",
            "[remote \"o\"]\n\turl = x/worktree",
        ] {
            assert!(!may_move_the_tree(config), "{config}");
        }
    }
}
