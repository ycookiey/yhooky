//! One binary for Claude Code's hooks. It reads the hook's input once, runs
//! every rule for the event in this one process (rules written as data in
//! TOML files, and built-in checks), and prints one answer.
//!
//! The rules come from `~/.claude/hooks/rules` and, in a project, the
//! `.claude/hooks/rules` of `$CLAUDE_PROJECT_DIR` or of the nearest folder
//! above it, within its git repository, that has one.

use std::fs::OpenOptions;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod builtin;
pub mod cases;
mod changed;
pub mod commit_check;
pub mod docs;
pub mod explorer;
pub mod handles;
pub mod input;
pub mod needed;
pub mod once;
pub mod output;
pub mod pattern;
pub mod priority;
pub mod public_repo;
pub mod repo;
pub mod rules;
pub mod shell;
pub mod text;
pub mod text_lint;
mod vars;

use input::Input;
use output::Finding;
use rules::Rules;

/// Forgets what was kept of the files a call was to change (src/changed.rs),
/// for a call that will not run.
pub fn release_held(input: &input::Input) {
    if input.event() != "PreToolUse" {
        return;
    }
    if let (Some(session), Some(call)) = (
        changed::session_name(&input.text("session_id")),
        changed::session_name(&input.text("tool_use_id")),
    ) {
        changed::release(changed::Held::Bash, &session, &call);
        changed::release(changed::Held::Edit, &session, &call);
    }
}

/// Like `println!`, but ignores write errors instead of panicking: a reader
/// that stops early (`yhooky notices | head`) closes the pipe, and that is
/// not an error to report. Other write errors are ignored too.
#[macro_export]
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

/// The user's home: HOME (as Git Bash has it, or a Windows path), else
/// USERPROFILE.
pub fn home() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(text::windows_path(&h)))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
}

fn rules_in(dir: &Path) -> PathBuf {
    dir.join(".claude").join("hooks").join("rules")
}

/// The folder whose `.claude/hooks/rules` holds the project's rules: the
/// nearest of `start` and the folders above it that has one, looking no
/// higher than the top of the git repository `start` is in (the folder with
/// `.git`, a folder or, in a worktree or submodule, a file). A session
/// started in a subfolder of a repository thus gets the repository's rules,
/// and a repository inside another one does not get the outer one's.
pub fn find_project(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if rules_in(dir).is_dir() {
            return Some(dir.to_path_buf());
        }
        if dir.join(".git").exists() {
            return None;
        }
    }
    None
}

/// The project folder for `$CLAUDE_PROJECT_DIR` (see `find_project`).
pub fn project_dir() -> Option<PathBuf> {
    let start = std::env::var("CLAUDE_PROJECT_DIR").ok()?;
    find_project(&PathBuf::from(text::windows_path(&start)))
}

/// The folders rules are read from, in order: the user's, then the
/// project's (see `find_project`) when it is another folder.
pub fn rule_dirs() -> Vec<PathBuf> {
    rule_dirs_with(project_dir())
}

/// As `rule_dirs`, with `project` as the project folder.
pub fn rule_dirs_with(project: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home() {
        dirs.push(rules_in(&home));
    }
    if let Some(project) = project {
        let dir = rules_in(&project);
        let same = dirs.first().is_some_and(|d| {
            d.canonicalize()
                .ok()
                .zip(dir.canonicalize().ok())
                .is_some_and(|(a, b)| a == b)
        });
        if !same {
            dirs.push(dir);
        }
    }
    dirs
}

/// Appends a line to ~/.claude/logs/yhooky.log. Never fails the hook.
pub fn log(line: &str) {
    let Some(dir) = home().map(|h| h.join(".claude").join("logs")) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("yhooky.log"))
    {
        let _ = writeln!(file, "{secs} {line}");
    }
}

/// Everything the rules find for `input`: the data rules first, then the
/// built-in checks the rule files turn on, each in its order.
pub fn findings(input: &Input, rules: &Rules) -> Vec<Finding> {
    let mut found = rules.run(input);
    for name in &rules.builtins {
        match builtin::find(name) {
            Some(check) => found.extend(check(input)),
            None if builtin::RETIRED.contains(&name.as_str()) => {}
            None => log(&format!("unknown builtin {name}")),
        }
    }
    found
}

/// How long a hook's checks may take before the answer is given without
/// those still running: `YHOOKY_TIME_LIMIT_MS`, else 7 s. None (`0`) sets
/// no limit. Claude Code stops a hook at its own limit (10 s in the
/// README's sample settings, 15 s for Stop) and then uses nothing of its
/// answer, so the limit here has to end sooner, with room for a slow start.
pub fn time_limit() -> Option<Duration> {
    let millis = std::env::var("YHOOKY_TIME_LIMIT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(7000);
    (millis > 0).then(|| Duration::from_millis(millis))
}

/// What the checks found, and the checks still running when the time was
/// up.
pub struct Found {
    pub findings: Vec<Finding>,
    pub unfinished: Vec<String>,
}

type Job = Box<dyn FnOnce() -> Vec<Finding> + Send>;

/// What `jobs` find within `limit`, in their order.
///
/// The jobs run one after another on one thread, as without a limit. When
/// one takes longer than `patience`, it is left running and a new
/// thread goes on from the next job; what the slow one finds by `limit` is
/// placed in its order, else its name is returned. One slow check thus
/// costs its own findings, not those of the others.
///
/// One thread for all the jobs, not one for each: on a machine whose
/// processors are all in use, each start of a thread waits its turn, so
/// a thread for each job is several times slower there.
fn within(jobs: Vec<(String, Job)>, limit: Duration, patience: Duration) -> Found {
    let start = Instant::now();
    let left = || limit.saturating_sub(start.elapsed());
    let (names, jobs): (Vec<String>, Vec<Mutex<Option<Job>>>) = jobs
        .into_iter()
        .map(|(name, job)| (name, Mutex::new(Some(job))))
        .unzip();
    let jobs = Arc::new(jobs);
    let (sender, receiver) = mpsc::channel::<(usize, Vec<Finding>)>();
    // Starts a thread on the jobs from `from` on, each taken by one thread
    // only; once told to leave, the thread ends after its current job.
    let work = |from: usize| {
        let leave = Arc::new(AtomicBool::new(false));
        let (jobs, sender, told) = (Arc::clone(&jobs), sender.clone(), Arc::clone(&leave));
        std::thread::spawn(move || {
            // After the last job, the ones before `from` that no thread
            // took: a thread told to leave before it began its job (it
            // started late, or was between two jobs) has left that job.
            for place in (from..jobs.len()).chain(0..from) {
                if told.load(Ordering::Relaxed) {
                    break;
                }
                let Some(job) = jobs[place].lock().ok().and_then(|mut job| job.take()) else {
                    continue;
                };
                // A check that panics finds nothing; the panic hook logs it.
                let found = std::panic::catch_unwind(AssertUnwindSafe(job)).unwrap_or_default();
                if sender.send((place, found)).is_err() {
                    break;
                }
            }
        });
        leave
    };
    let mut found: Vec<Option<Vec<Finding>>> = names.iter().map(|_| None).collect();
    // The first job without findings: the one the newest thread is at.
    let mut at = 0;
    let mut leave = work(0);
    while found.iter().any(Option::is_none) {
        match receiver.recv_timeout(patience.min(left())) {
            Ok((place, findings)) => {
                found[place] = Some(findings);
                while found.get(at).is_some_and(Option::is_some) {
                    at += 1;
                }
            }
            Err(_) if left().is_zero() => break,
            Err(_) => {
                // The job at `at` is slow: go on without it. (Past the last
                // job, only slow ones are left to wait for.)
                leave.store(true, Ordering::Relaxed);
                at = (at + 1).min(found.len());
                while found.get(at).is_some_and(Option::is_some) {
                    at += 1;
                }
                if at < found.len() {
                    leave = work(at);
                }
            }
        }
    }
    let unfinished = names
        .into_iter()
        .zip(&found)
        .filter(|(_, found)| found.is_none())
        .map(|(name, _)| name)
        .collect();
    Found {
        findings: found.into_iter().flatten().flatten().collect(),
        unfinished,
    }
}

/// The name [`findings_within`] gives the data rules as one check.
pub const DATA_RULES: &str = "rules";

/// [`findings`] within `limit`: the data rules, as one check named
/// [`DATA_RULES`], then each built-in check (see `within`).
pub fn findings_within(input: &Arc<Input>, rules: &Arc<Rules>, limit: Duration) -> Found {
    // Well above what a check that starts git a few times needs; the others
    // take milliseconds.
    const PATIENCE: Duration = Duration::from_secs(2);
    let mut jobs: Vec<(String, Job)> = Vec::new();
    {
        let (input, rules) = (Arc::clone(input), Arc::clone(rules));
        jobs.push((DATA_RULES.to_string(), Box::new(move || rules.run(&input))));
    }
    for name in &rules.builtins {
        match builtin::find(name) {
            Some(check) => {
                let input = Arc::clone(input);
                jobs.push((name.clone(), Box::new(move || check(&input))));
            }
            None if builtin::RETIRED.contains(&name.as_str()) => {}
            None => log(&format!("unknown builtin {name}")),
        }
    }
    // Under a short limit, soon enough for the checks after a slow one.
    within(jobs, limit, PATIENCE.min(limit / 3))
}

/// The note that says which checks did not finish within `limit`, for the
/// answer of `event`. None for Stop and SubagentStop, where a note would be
/// sent as a reason to keep going; the log has it.
pub fn unfinished_note(event: &str, unfinished: &[String], limit: Duration) -> Option<Finding> {
    if unfinished.is_empty() || event == "Stop" || event == "SubagentStop" {
        return None;
    }
    let names: Vec<&str> = unfinished
        .iter()
        .map(|name| match name.as_str() {
            DATA_RULES => "規則ファイルの規則",
            name => name,
        })
        .collect();
    Some(Finding::new(
        "time-limit",
        output::Kind::Context,
        format!(
            "yhooky の次の判定は {} 秒以内に終わらず、結果を待たずに進めた: {}。この判定が止める・知らせる内容は、今回は出ていない(PC の負荷が高いときに起きる)。",
            limit.as_secs_f32(),
            names.join("、")
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn job(name: &str, millis: u64) -> (String, Job) {
        let found = vec![Finding::new(name, output::Kind::Context, name)];
        (
            name.to_string(),
            Box::new(move || {
                std::thread::sleep(Duration::from_millis(millis));
                found
            }),
        )
    }

    fn names(found: &Found) -> Vec<&str> {
        found.findings.iter().map(|f| f.rule.as_str()).collect()
    }

    #[test]
    fn a_check_past_the_limit_costs_only_its_own_findings() {
        // The times leave room for a machine whose processors are all in
        // use, where a thread may take a few hundred milliseconds to start.
        let jobs = vec![job("a", 0), job("slow", 60_000), job("b", 0)];
        let start = Instant::now();
        let found = within(
            jobs,
            Duration::from_millis(3000),
            Duration::from_millis(300),
        );
        assert_eq!(names(&found), ["a", "b"]);
        assert_eq!(found.unfinished, ["slow"]);
        assert!(start.elapsed() < Duration::from_millis(20_000));
    }

    #[test]
    fn a_slow_check_that_ends_within_the_limit_keeps_its_place() {
        let jobs = vec![job("a", 0), job("slow", 400), job("b", 0)];
        let found = within(
            jobs,
            Duration::from_millis(5000),
            Duration::from_millis(100),
        );
        assert_eq!(names(&found), ["a", "slow", "b"]);
        assert!(found.unfinished.is_empty());
    }

    #[test]
    fn a_check_that_panics_finds_nothing_and_is_not_waited_for() {
        let jobs: Vec<(String, Job)> = vec![
            job("a", 0),
            ("broken".to_string(), Box::new(|| panic!("broken check"))),
            job("b", 0),
        ];
        let start = Instant::now();
        let found = within(
            jobs,
            Duration::from_millis(30_000),
            Duration::from_millis(15_000),
        );
        assert_eq!(names(&found), ["a", "b"]);
        assert!(found.unfinished.is_empty());
        assert!(start.elapsed() < Duration::from_millis(10_000));
    }

    #[test]
    fn the_note_names_the_unfinished_checks_but_not_at_a_stop() {
        let unfinished = [DATA_RULES.to_string(), "git-add-own-check".to_string()];
        let limit = Duration::from_millis(7000);
        let note = unfinished_note("PreToolUse", &unfinished, limit).unwrap();
        assert_eq!(note.kind, output::Kind::Context);
        assert!(note.message.contains("7 秒"));
        assert!(
            note.message
                .contains("規則ファイルの規則、git-add-own-check")
        );
        assert!(unfinished_note("Stop", &unfinished, limit).is_none());
        assert!(unfinished_note("SubagentStop", &unfinished, limit).is_none());
        assert!(unfinished_note("PreToolUse", &[], limit).is_none());
    }

    #[test]
    fn the_checks_after_each_slow_one_still_run() {
        let jobs = vec![
            job("slow", 60_000),
            job("a", 0),
            job("slower", 60_000),
            job("b", 0),
        ];
        let found = within(
            jobs,
            Duration::from_millis(3000),
            Duration::from_millis(300),
        );
        assert_eq!(names(&found), ["a", "b"]);
        assert_eq!(found.unfinished, ["slow", "slower"]);
    }

    #[test]
    fn every_check_runs_once() {
        static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let counted = |name: &str, millis: u64| -> (String, Job) {
            let (name, job) = job(name, millis);
            (
                name,
                Box::new(move || {
                    RUNS.fetch_add(1, Ordering::Relaxed);
                    job()
                }),
            )
        };
        let jobs = vec![
            counted("a", 0),
            counted("slow", 300),
            counted("b", 0),
            counted("c", 0),
        ];
        let found = within(
            jobs,
            Duration::from_millis(5000),
            Duration::from_millis(100),
        );
        assert_eq!(names(&found), ["a", "slow", "b", "c"]);
        assert_eq!(RUNS.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn finds_the_rules_of_a_folder_above_within_the_repository() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let sub = repo.join("a").join("b");
        fs::create_dir_all(rules_in(&repo)).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(find_project(&repo), Some(repo.clone()));
        assert_eq!(find_project(&sub), Some(repo.clone()));
    }

    #[test]
    fn prefers_the_nearest_folder_with_rules() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let sub = repo.join("sub");
        fs::create_dir_all(rules_in(&repo)).unwrap();
        fs::create_dir_all(rules_in(&sub)).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(find_project(&sub.join("x")), Some(sub.clone()));
    }

    #[test]
    fn stops_at_the_top_of_an_inner_repository() {
        let root = tempfile::tempdir().unwrap();
        let outer = root.path().join("outer");
        let inner = outer.join("inner");
        fs::create_dir_all(rules_in(&outer)).unwrap();
        fs::create_dir_all(outer.join(".git")).unwrap();
        fs::create_dir_all(inner.join("src")).unwrap();
        // A worktree or submodule has a `.git` file, not a folder.
        fs::write(inner.join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(find_project(&inner.join("src")), None);
    }
}
