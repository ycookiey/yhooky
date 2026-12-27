//! git-add-own-check (PreToolUse, Bash).
//!
//! stage-own-edit-reminder stops the first Edit or Write of a file that
//! already has uncommitted changes, but a file rewritten from the shell
//! (a script, `sed -i`, a redirect) never meets it, and `git add <file>`
//! would put it into the index whole, with another session's uncommitted
//! lines. So before `git add` takes a tracked file that differs from HEAD:
//!
//! - a file that was as in HEAD when this session first edited it with
//!   Edit or Write (stage-own-edit-reminder's mark), and which is still as this
//!   session's last Edit, Write or MultiEdit left it (the hash the mark
//!   recorded), goes through;
//! - a file with a copy kept by `git stage-own-edit begin` is stopped each
//!   time: its own lines are staged with `git stage-own-edit stage`;
//! - any other file, including a file whose first edit was stopped for
//!   changes already in it, and a marked file that changed after one of
//!   this session's edits (from the shell, or by another session), is
//!   stopped once per session and file, to look at its diff first; the same
//!   command sent again goes through.
//!
//! Only files named one by one are checked; `-A`, `.`, folders and globs
//! are not.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};

use super::stage_own_edit::{
    Home, as_last_edited, copy_in, home_of, mark_key, own_mark, path_hash, session, tracked_rel,
    unchanged,
};
use crate::docs;
use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::repo::{parts_with_dirs, resolve};
use crate::text::windows_path;

const ID: &str = "git-add-own-check";

/// The words of a command, split at spaces outside quotes, quotes taken off.
pub(crate) fn words(head: &str) -> Vec<String> {
    crate::shell::split_words(head, "")
}

/// Whether the first word of a command names the program `name`, also by
/// its path or with `.exe` (`/usr/bin/git`, `git.exe`).
pub(crate) fn names_program(word: &str, name: &str) -> bool {
    let file = word.rsplit(['/', '\\']).next().unwrap_or(word);
    file.strip_suffix(".exe").unwrap_or(file) == name
}

/// The paths a `git … add …` part names (`git stage` is the same command),
/// or nothing when the part is not one. Options before `add` (`-C <dir>`,
/// `-c <key=value>`) and after it are passed over; after `--` every word is
/// a path.
pub(super) fn added_paths(head: &str) -> Vec<String> {
    let words = words(head);
    let mut rest = words.iter();
    if !rest.next().is_some_and(|word| names_program(word, "git")) {
        return Vec::new();
    }
    loop {
        match rest.next().map(String::as_str) {
            Some("-C" | "-c") => {
                rest.next();
            }
            Some(w) if w.starts_with('-') => {}
            Some("add" | "stage") => break,
            _ => return Vec::new(),
        }
    }
    let mut paths = Vec::new();
    let mut options_end = false;
    for w in rest {
        if !options_end && w == "--" {
            options_end = true;
        } else if options_end || !w.starts_with('-') {
            paths.push(w.clone());
        }
    }
    paths
}

/// A file a `git add` names, as a full path. None for a folder, a glob or
/// a path that is no file. A name with `[` is a glob only when there is no
/// such file (`app/[id]/page.tsx`).
pub(crate) fn named_file(dir: &str, path: &str) -> Option<PathBuf> {
    if path.contains(['*', '?']) {
        return None;
    }
    let full = PathBuf::from(windows_path(&resolve(dir, path).replace('\\', "/")));
    full.is_file().then_some(full)
}

/// The repository `dir` is in. Folders that share their nearest folder with
/// a `.git` entry are in the same repository, so git is asked once for them
/// (`homes` keeps the answers).
fn known_home(dir: &Path, homes: &mut HashMap<PathBuf, Option<Home>>) -> Option<Home> {
    let key = dir
        .ancestors()
        .find(|folder| folder.join(".git").exists())
        .unwrap_or(dir)
        .to_path_buf();
    homes.entry(key).or_insert_with(|| home_of(dir)).clone()
}

/// The path of `full` from `top`, when `full` is written as a path under
/// `top` with no part to work out (`.`, `..`, an empty part): the path git
/// prints for the file. None when the text does not say (a link on the
/// way, a drive written another way); git is then asked about the file on
/// its own.
fn rel_under(top: &Path, full: &Path) -> Option<String> {
    let top = top.to_string_lossy().replace('\\', "/");
    let top = top.trim_end_matches('/');
    let full = full.to_string_lossy().replace('\\', "/");
    let head = full.get(..top.len())?;
    let rest = full.get(top.len()..)?.strip_prefix('/')?;
    let plain = !rest.is_empty()
        && rest
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    (head.eq_ignore_ascii_case(top) && plain).then(|| rest.to_string())
}

/// The paths `git -C <top> <args> -- <rels>` prints, each ended by NUL
/// (`-z`), with `rels` taken as they are written (no globs). None when git
/// fails. Asked in groups, so that no command line grows past what Windows
/// takes.
fn listed(top: &Path, args: &[&str], rels: &[&str]) -> Option<HashSet<String>> {
    const GROUP_BYTES: usize = 8000;
    let mut found = HashSet::new();
    let mut rest = rels;
    while !rest.is_empty() {
        let mut bytes = 0;
        let count = rest
            .iter()
            .take_while(|rel| {
                bytes += rel.len() + 1;
                bytes <= GROUP_BYTES
            })
            .count()
            .max(1);
        let (group, later) = rest.split_at(count);
        rest = later;
        let out = Command::new("git")
            .arg("-C")
            .arg(top)
            .arg("--literal-pathspecs")
            .args(args)
            .arg("--")
            .args(group)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())?;
        found.extend(
            out.stdout
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .map(|path| String::from_utf8_lossy(path).into_owned()),
        );
    }
    Some(found)
}

/// A file git tracks: its repository, its path from the top, and whether it
/// is as in HEAD.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tracked {
    pub(crate) home: Home,
    pub(crate) rel: String,
    pub(crate) unchanged: bool,
}

/// What git says of `full` in the repository `home`, asked about this file
/// alone.
fn state_alone(home: &Home, full: &Path) -> Option<Tracked> {
    let rel = tracked_rel(full)?;
    let unchanged = unchanged(&home.top, &rel);
    Some(Tracked {
        home: home.clone(),
        rel,
        unchanged,
    })
}

/// What git answered about a file.
struct Answer {
    state: Option<Tracked>,
    /// Whether git said so, rather than failed at a part of it.
    sure: bool,
}

/// What git said of files while the checks ran on one input: more than one
/// check asks about the files a command names, and each start of git takes
/// a good part of the time the hook has.
#[derive(Default)]
pub(crate) struct Asked(Mutex<HashMap<PathBuf, Option<Tracked>>>);

impl Asked {
    /// The states of `files`, in their order, with `ask` asked about those
    /// not known yet.
    ///
    /// The lock is not held while git runs. A check that waits for a git
    /// that hangs would otherwise make the next check wait for the same
    /// one, and the hook would run out of time with the answers of neither;
    /// the next check asks on its own instead. An answer that is not sure
    /// is not kept, so that a git that failed once is asked again.
    fn states_of(
        &self,
        files: &[PathBuf],
        ask: impl FnOnce(&[PathBuf]) -> Vec<Answer>,
    ) -> Vec<Option<Tracked>> {
        let known = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut states: Vec<Option<Option<Tracked>>> = {
            let known = known();
            files.iter().map(|file| known.get(file).cloned()).collect()
        };
        let missing: Vec<PathBuf> = files
            .iter()
            .zip(&states)
            .filter(|(_, state)| state.is_none())
            .map(|(file, _)| file.clone())
            .collect();
        if !missing.is_empty() {
            let answers = ask(&missing);
            let mut known = known();
            let places = states.iter_mut().filter(|state| state.is_none());
            for ((place, file), answer) in places.zip(missing).zip(answers) {
                if answer.sure {
                    known.insert(file, answer.state.clone());
                }
                *place = Some(answer.state);
            }
        }
        states.into_iter().map(Option::flatten).collect()
    }
}

/// What git says of each of `files`, in their order: None for a file git
/// does not track or one outside a repository. Asked once for all the
/// checks on `input`.
pub(crate) fn states_of(input: &Input, files: &[PathBuf]) -> Vec<Option<Tracked>> {
    input.asked.states_of(files, ask_git)
}

/// Asks git about each of `files`; the answers are in their order.
///
/// Git is asked once for all the files of a repository (which it tracks,
/// which differ from HEAD), not once for each file: one git process per
/// file can take the hook past its time limit on a busy machine, where each
/// start of a process waits its turn. A file the one answer does not cover
/// is asked about on its own.
fn ask_git(files: &[PathBuf]) -> Vec<Answer> {
    let mut homes = HashMap::new();
    let placed: Vec<Option<(Home, Option<String>)>> = files
        .iter()
        .map(|full| {
            let home = known_home(full.parent()?, &mut homes)?;
            let rel = rel_under(&home.top, full);
            Some((home, rel))
        })
        .collect();
    // For each repository, the files the text places in it.
    let mut asked: HashMap<&Path, Vec<&str>> = HashMap::new();
    for (home, rel) in placed.iter().flatten() {
        if let Some(rel) = rel {
            asked.entry(&home.top).or_default().push(rel);
        }
    }
    // For each repository, the files git tracks and, of those, the ones
    // that differ from HEAD. Without the second answer every file counts
    // as changed, as when `git diff` fails for one file.
    type Paths = (Option<HashSet<String>>, Option<HashSet<String>>);
    let answers: HashMap<&Path, Paths> = asked
        .into_iter()
        .map(|(top, rels)| {
            // Side by side, so that the two take the time of one. A file git
            // does not track is in neither answer that counts.
            let diff = ["diff", "--name-only", "-z", "--no-renames", "HEAD"];
            let (tracked, changed) = std::thread::scope(|scope| {
                let changed = scope.spawn(|| listed(top, &diff, &rels));
                let tracked = listed(top, &["ls-files", "-z", "--full-name"], &rels);
                (tracked, changed.join().ok().flatten())
            });
            (top, (tracked, changed))
        })
        .collect();
    files
        .iter()
        .zip(&placed)
        .map(|(full, placed)| {
            let unsure = |state| Answer { state, sure: false };
            let Some((home, rel)) = placed else {
                return unsure(None);
            };
            let (Some(rel), Some((Some(tracked), changed))) =
                (rel, answers.get(home.top.as_path()))
            else {
                return unsure(state_alone(home, full));
            };
            if !tracked.contains(rel) {
                return Answer {
                    state: None,
                    sure: true,
                };
            }
            Answer {
                state: Some(Tracked {
                    home: home.clone(),
                    rel: rel.clone(),
                    unchanged: changed
                        .as_ref()
                        .is_some_and(|changed| !changed.contains(rel)),
                }),
                sure: changed.is_some(),
            }
        })
        .collect()
}

/// Notes that the file `hash` names was stopped in this session:
/// `Some(true)` the first time, `Some(false)` once noted, `None` when the
/// note cannot be written (then the file is not stopped, rather than
/// stopped every time).
fn note_stopped(input: &Input, hash: &str) -> Option<bool> {
    let mark = std::env::temp_dir()
        .join("claude-git-add-own-check")
        .join(session(input))
        .join(hash);
    if mark.exists() {
        return Some(false);
    }
    let written = mark
        .parent()
        .is_some_and(|parent| fs::create_dir_all(parent).is_ok())
        && fs::write(&mark, "").is_ok();
    written.then_some(true)
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "PreToolUse" || input.tool() != "Bash" {
        return Vec::new();
    }
    let files: Vec<PathBuf> = parts_with_dirs(&input.command(), &input.cwd())
        .iter()
        .flat_map(|(dir, head)| {
            added_paths(head)
                .into_iter()
                .filter_map(|path| named_file(dir, &path))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut kept = Vec::new();
    let mut unknown = Vec::new();
    for (full, state) in files.iter().zip(states_of(input, &files)) {
        let Some(Tracked {
            home: Home { top, store },
            rel,
            unchanged,
        }) = state
        else {
            continue;
        };
        if unchanged {
            continue;
        }
        let hash = path_hash(&rel);
        let key = mark_key(&top, &rel);
        if as_last_edited(&own_mark(input, &key), full) {
            continue;
        }
        if copy_in(&store, &hash, &input.text("session_id")).is_file() {
            kept.push(rel);
        } else if note_stopped(input, &key) == Some(true) {
            unknown.push(rel);
        }
    }
    if kept.is_empty() && unknown.is_empty() {
        return Vec::new();
    }
    let see = docs::pointer("、", "git.md", "");
    let mut parts = Vec::new();
    if !kept.is_empty() {
        let list = kept.join("・");
        parts.push(format!(
            "{list} は `git stage-own-edit begin` のコピーがある。`git add` ではなく `git stage-own-edit stage <file>` で自分の行だけを stage する。\
             コピーが前の作業で残ったものなら `git stage-own-edit abort <file>` で削除してから再実行する。"
        ));
    }
    if !unknown.is_empty() {
        let list = unknown.join("・");
        parts.push(format!(
            "{list} は HEAD との差分があり、この session の Edit/Write だけで変更した file と確認できない(最初の変更が Edit/Write ではないか、この session の Edit/Write の後に変更された。shell で書き換えたか、他 session の未コミットの変更がある)。\
             `git diff <file>` で、全部が自分の変更か確認する。他の変更が含まれるなら、自分の行だけを stage する(git stage-own-edit{see})。\
             全部が自分の変更なら、同じコマンドを再実行すれば通る(この file はこの session で一度だけブロックする)。"
        ));
    }
    vec![Finding::new(ID, Kind::Deny, parts.join(""))]
}

#[cfg(test)]
mod tests {
    use super::super::stage_own_edit::git;
    use super::*;

    #[test]
    fn reads_the_paths_added_after_if_and_not() {
        let added = |command: &str| -> Vec<String> {
            parts_with_dirs(command, "C:/here")
                .iter()
                .flat_map(|(_, head)| added_paths(head))
                .collect()
        };
        for command in [
            "git add a.md",
            "if git add a.md; then git commit -m x; fi",
            "! git add a.md",
            "if ! git add a.md; then exit 1; fi",
        ] {
            assert_eq!(added(command), ["a.md"], "{command}");
        }
        assert!(added("echo if git add a.md").is_empty());
    }

    #[test]
    fn reads_an_add_however_git_is_named() {
        for head in [
            "/usr/bin/git add a.md",
            "git.exe add a.md",
            "\"C:/Program Files/Git/cmd/git.exe\" add a.md",
            "git stage a.md",
            "/usr/bin/git -C d -c k=v stage -- a.md",
        ] {
            assert_eq!(added_paths(head), ["a.md"], "{head}");
        }
        for head in ["legit add a.md", "git-lfs add a.md", "git stash a.md"] {
            assert!(added_paths(head).is_empty(), "{head}");
        }
    }

    #[test]
    fn finds_the_paths_git_add_names() {
        assert_eq!(added_paths("git add a.md b.md"), ["a.md", "b.md"]);
        assert_eq!(added_paths("git -C /c/r add -- -x.md"), ["-x.md"]);
        assert_eq!(added_paths("git -c core.x=1 add -v 'a b.md'"), ["a b.md"]);
        assert!(added_paths("git commit -m add").is_empty());
        assert!(added_paths("git stage-own-edit stage a.md").is_empty());
        assert!(added_paths("echo git add a.md").is_empty());
    }

    #[test]
    fn reads_the_path_from_the_top_only_from_plain_text() {
        let top = Path::new("C:/r/top");
        let rel = |full: &str| rel_under(top, Path::new(full));
        assert_eq!(rel("C:/r/top/a/b.md").as_deref(), Some("a/b.md"));
        assert_eq!(rel("c:\\r\\top\\a b.md").as_deref(), Some("a b.md"));
        assert_eq!(rel("C:/r/top/a/メモ.md").as_deref(), Some("a/メモ.md"));
        assert_eq!(rel("C:/r/top/a/../b.md"), None);
        assert_eq!(rel("C:/r/top/./b.md"), None);
        assert_eq!(rel("C:/r/top//b.md"), None);
        assert_eq!(rel("C:/r/topper/b.md"), None);
        assert_eq!(rel("C:/r/other/b.md"), None);
        assert_eq!(rel("C:/r/top"), None);
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        assert!(ok, "git {args:?}");
    }

    /// A repository under `root` with `names` committed, and its top as
    /// git prints it.
    fn repo_with(root: &Path, name: &str, names: &[&str]) -> String {
        let repo = root.join(name);
        fs::create_dir_all(repo.join("sub dir")).unwrap();
        run_git(&repo, &["init", "-q"]);
        for name in names {
            fs::write(repo.join(name), "one\n").unwrap();
        }
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "first"]);
        windows_path(&git(&repo, &["rev-parse", "--show-toplevel"]).unwrap())
    }

    /// What git says of `files`, with nothing known before.
    fn asked_now(files: &[PathBuf]) -> Vec<Option<Tracked>> {
        Asked::default().states_of(files, ask_git)
    }

    fn home(top: &str) -> Home {
        Home {
            top: PathBuf::from(top),
            store: Path::new(top).join(".git").join("stage-own-edit"),
        }
    }

    fn answer(rel: &str, sure: bool) -> Answer {
        Answer {
            state: Some(Tracked {
                home: home("C:/r"),
                rel: rel.to_string(),
                unchanged: true,
            }),
            sure,
        }
    }

    #[test]
    fn asks_only_about_files_without_a_sure_answer() {
        let asked = Asked::default();
        let [a, b, c] = ["a", "b", "c"].map(PathBuf::from);
        let rels = |states: Vec<Option<Tracked>>| -> Vec<Option<String>> {
            states.into_iter().map(|s| s.map(|s| s.rel)).collect()
        };
        let first = asked.states_of(&[a.clone(), b.clone()], |files| {
            assert_eq!(files, [a.clone(), b.clone()]);
            vec![answer("a", true), answer("b", false)]
        });
        assert_eq!(rels(first), [Some("a".into()), Some("b".into())]);
        // One not tracked is an answer too.
        let second = asked.states_of(&[c.clone(), a.clone(), b.clone()], |files| {
            assert_eq!(files, [c.clone(), b.clone()]);
            vec![
                Answer {
                    state: None,
                    sure: true,
                },
                answer("b again", true),
            ]
        });
        assert_eq!(
            rels(second),
            [None, Some("a".into()), Some("b again".into())]
        );
        let third = asked.states_of(&[a, b, c], |_| unreachable!("all are known"));
        assert_eq!(
            rels(third),
            [Some("a".into()), Some("b again".into()), None]
        );
    }

    #[test]
    fn a_git_that_hangs_for_one_check_does_not_hold_up_the_next() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;
        const LONG: Duration = Duration::from_secs(20);
        let asked = Arc::new(Asked::default());
        let files = [PathBuf::from("a")];
        let (began, at_git) = mpsc::channel();
        let (let_go, hanging) = mpsc::channel::<()>();
        let first = std::thread::spawn({
            let (asked, files) = (Arc::clone(&asked), files.clone());
            move || {
                asked.states_of(&files, |_| {
                    began.send(()).unwrap();
                    hanging.recv_timeout(2 * LONG).unwrap();
                    vec![answer("late", true)]
                })
            }
        });
        at_git.recv_timeout(LONG).unwrap();
        // The first check is waiting for git: the second gets its own answer.
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn({
            let (asked, files) = (Arc::clone(&asked), files.clone());
            move || sender.send(asked.states_of(&files, |_| vec![answer("own", true)]))
        });
        let second = receiver
            .recv_timeout(LONG)
            .expect("the second check waited for the first");
        assert_eq!(second[0].as_ref().unwrap().rel, "own");
        let_go.send(()).unwrap();
        assert_eq!(first.join().unwrap()[0].as_ref().unwrap().rel, "late");
    }

    #[test]
    fn asking_once_for_a_repository_gives_the_answers_of_asking_for_each_file() {
        let root = tempfile::tempdir().unwrap();
        let top = repo_with(
            root.path(),
            "repo",
            &[
                "same.md",
                "changed.md",
                "sub dir/日本語 の名前.md",
                "sub dir/変更 あり.md",
                "sub dir/changed too.md",
            ],
        );
        let other = repo_with(root.path(), "other", &["same.md", "changed.md"]);
        for changed in [
            format!("{top}/changed.md"),
            format!("{top}/sub dir/変更 あり.md"),
            format!("{top}/sub dir/changed too.md"),
            format!("{other}/changed.md"),
        ] {
            fs::write(changed, "two\n").unwrap();
        }
        fs::write(format!("{top}/new.md"), "new\n").unwrap();
        fs::write(root.path().join("outside.md"), "out\n").unwrap();

        let tracked = |top: &str, rel: &str, unchanged: bool| {
            Some(Tracked {
                home: home(top),
                rel: rel.to_string(),
                unchanged,
            })
        };
        let cases = [
            (format!("{top}/same.md"), tracked(&top, "same.md", true)),
            (
                format!("{top}/changed.md"),
                tracked(&top, "changed.md", false),
            ),
            (
                format!("{top}/sub dir/changed too.md"),
                tracked(&top, "sub dir/changed too.md", false),
            ),
            (format!("{top}/new.md"), None),
            // A name outside ASCII, which git prints in quotes without `-z`.
            (
                format!("{top}/sub dir/日本語 の名前.md"),
                tracked(&top, "sub dir/日本語 の名前.md", true),
            ),
            (
                format!("{top}/sub dir/変更 あり.md"),
                tracked(&top, "sub dir/変更 あり.md", false),
            ),
            // Not plain text under the top: asked about on its own.
            (
                format!("{top}/sub dir/../changed.md"),
                tracked(&top, "changed.md", false),
            ),
            (
                format!("{top}/sub dir/../sub dir/変更 あり.md"),
                tracked(&top, "sub dir/変更 あり.md", false),
            ),
            (format!("{other}/same.md"), tracked(&other, "same.md", true)),
            (
                format!("{other}/changed.md"),
                tracked(&other, "changed.md", false),
            ),
            (
                root.path()
                    .join("outside.md")
                    .to_string_lossy()
                    .into_owned(),
                None,
            ),
        ];
        let files: Vec<PathBuf> = cases.iter().map(|(full, _)| PathBuf::from(full)).collect();
        let states = asked_now(&files);
        for ((full, expected), state) in cases.iter().zip(&states) {
            assert_eq!(state, expected, "{full}");
        }
        // The same as asking git about each file alone.
        for (file, state) in files.iter().zip(&states) {
            let alone = home_of(file.parent().unwrap()).and_then(|home| state_alone(&home, file));
            assert_eq!(state, &alone, "{}", file.display());
        }
    }

    #[test]
    fn a_file_with_a_text_conversion_is_compared_byte_for_byte() {
        let root = tempfile::tempdir().unwrap();
        let top = repo_with(root.path(), "repo", &["doc.bin"]);
        let repo = Path::new(&top);
        // A conversion that gives the same text whatever the file holds.
        run_git(repo, &["config", "diff.same.textconv", "true"]);
        fs::write(repo.join(".gitattributes"), "*.bin diff=same\n").unwrap();
        fs::write(repo.join("doc.bin"), "two\n").unwrap();
        assert!(!unchanged(repo, "doc.bin"));
        let states = asked_now(&[PathBuf::from(format!("{top}/doc.bin"))]);
        assert_eq!(states[0].as_ref().map(|state| state.unchanged), Some(false));
    }

    /// From any folder of a repository, also a second checkout of it and
    /// one reached by a link, as git says when asked at the top.
    #[test]
    fn finds_the_top_and_the_copies_from_any_folder() {
        let root = tempfile::tempdir().unwrap();
        let top = repo_with(root.path(), "repo", &["sub dir/a.md"]);
        let repo = Path::new(&top);
        let other = root.path().join("other");
        let more = ["worktree", "add", "-q", "-b", "other"];
        run_git(repo, &[&more[..], &[&other.to_string_lossy()]].concat());
        fs::create_dir_all(repo.join("sub dir/deep")).unwrap();
        let mut folders = vec![
            repo.to_path_buf(),
            repo.join("sub dir"),
            repo.join("sub dir/deep"),
            other.clone(),
            other.join("sub dir"),
        ];
        let link = root.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(repo.join("sub dir/deep"), &link).unwrap();
        // A junction, which needs no rights that a symbolic link does.
        #[cfg(windows)]
        {
            let made = Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(windows_path(&format!("{top}/sub dir/deep")).replace('/', "\\"))
                .stdout(Stdio::null())
                .status();
            assert!(made.is_ok_and(|status| status.success()));
        }
        folders.push(link);
        // A submodule, whose settings name its working tree.
        let inner = repo_with(root.path(), "inner", &["sub dir/b.md"]);
        let add = ["-c", "protocol.file.allow=always", "submodule", "add", "-q"];
        run_git(repo, &[&add[..], &[&inner, "vendor"]].concat());
        folders.push(repo.join("vendor/sub dir"));
        // Named in another case than on the disk.
        #[cfg(windows)]
        folders.push(repo.join("SUB DIR"));
        for folder in folders {
            let found = home_of(&folder).unwrap();
            let top = git(&folder, &["rev-parse", "--show-toplevel"]).unwrap();
            let top = PathBuf::from(windows_path(&top));
            let store = git(&top, &["rev-parse", "--git-path", "stage-own-edit"]).unwrap();
            let store = top.join(windows_path(&store));
            assert_eq!(found, Home { top, store }, "{}", folder.display());
        }
        assert_eq!(home_of(root.path()), None);
    }

    #[test]
    fn the_copy_of_the_session_is_found_before_the_shared_one() {
        let store = tempfile::tempdir().unwrap();
        let store = store.path();
        assert_eq!(copy_in(store, "abc", "s-1"), store.join("abc"));
        fs::write(store.join("abc.s-1"), "").unwrap();
        assert_eq!(copy_in(store, "abc", "s-1"), store.join("abc.s-1"));
        // Cut down as git-stage-own-edit cuts the session id down.
        assert_eq!(copy_in(store, "abc", "s/-1 "), store.join("abc.s-1"));
        assert_eq!(copy_in(store, "abc", "other"), store.join("abc"));
        assert_eq!(copy_in(store, "abc", ""), store.join("abc"));
    }

    #[test]
    fn counts_every_file_as_changed_in_a_repository_without_a_commit() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q"]);
        fs::write(repo.join("a.md"), "one\n").unwrap();
        run_git(&repo, &["add", "a.md"]);
        let top = windows_path(&git(&repo, &["rev-parse", "--show-toplevel"]).unwrap());
        let file = PathBuf::from(format!("{top}/a.md"));
        let states = asked_now(std::slice::from_ref(&file));
        assert_eq!(
            states,
            [Some(Tracked {
                home: home(&top),
                rel: "a.md".to_string(),
                unchanged: false,
            })]
        );
        assert_eq!(states[0], state_alone(&home(&top), &file));
    }
}
