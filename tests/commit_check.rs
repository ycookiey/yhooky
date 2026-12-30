//! `yhooky commit-check`, run by git as the pre-commit hook of real commits.
//! What each session changed is recorded as in use: by `yhooky hook`, given
//! the input of the call before and after it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

const EXE: &str = env!("CARGO_BIN_EXE_yhooky");
const STOPPED: &str = "commit を止めた";
const UNKNOWN: &str = "記録が無い";

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The bash that comes with the git in use (on Windows, `bash` alone may be
/// WSL's).
fn bash() -> PathBuf {
    let out = Command::new("git").arg("--exec-path").output().unwrap();
    let exec = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    exec.ancestors()
        .map(|folder| folder.join("bin/bash.exe"))
        .find(|bash| bash.is_file())
        .unwrap_or_else(|| "bash".into())
}

/// A temporary folder that holds the repository `r`, the settings, and
/// everything the checks keep.
struct World {
    dir: tempfile::TempDir,
    repo: PathBuf,
}

struct Done {
    ok: bool,
    /// What the command wrote, both streams.
    said: String,
    /// Standard output alone: the shell may warn on the other stream.
    out: String,
}

impl World {
    /// `r` with `files`, committed an hour ago, and the pre-commit hook.
    fn new(files: &[&str]) -> Self {
        let world = Self::unborn();
        for file in files {
            world.put(file, "one\n");
        }
        if !files.is_empty() {
            world.plain(
                "git add -A && GIT_COMMITTER_DATE=\"@$(($(date +%s)-3600)) +0000\" git commit -q -m first",
            );
        }
        world
    }

    fn unborn() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("r");
        let rules = dir.path().join("home/.claude/hooks/rules");
        for folder in [&repo, &rules, &dir.path().join("tmp")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(
            rules.join("r.toml"),
            "builtins = [\"stage-own-edit-reminder\"]\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("gitconfig"),
            "[user]\n\tname = t\n\temail = t@example.invalid\n[core]\n\tautocrlf = false\n\
             [init]\n\tdefaultBranch = main\n[protocol \"file\"]\n\tallow = always\n",
        )
        .unwrap();
        let world = Self { dir, repo };
        world.plain("git init -q");
        world.hook_of(&world.repo.join(".git"), "");
        world
    }

    /// Puts the pre-commit hook into the git folder `git_dir`, with `first`
    /// run before the check.
    fn hook_of(&self, git_dir: &Path, first: &str) {
        let hooks = git_dir.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let path = hooks.join("pre-commit");
        let exe = slashed(Path::new(EXE));
        std::fs::write(
            &path,
            format!("#!/bin/sh\n{first}\nexec \"{exe}\" commit-check\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn put(&self, file: &str, text: &str) {
        let path = self.repo.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn env(&self, command: &mut Command) {
        let dir = self.dir.path();
        for name in [
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_PROJECT_DIR",
            "YHOOKY_OWN_LINES_ONLY",
            "YHOOKY_DOCS_DIR",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
        ] {
            command.env_remove(name);
        }
        command
            .env("HOME", dir.join("home"))
            .env("USERPROFILE", dir.join("home"))
            .env("TEMP", dir.join("tmp"))
            .env("TMP", dir.join("tmp"))
            .env("TMPDIR", dir.join("tmp"))
            .env("GIT_CONFIG_GLOBAL", dir.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("YHOOKY_TIME_LIMIT_MS", "0")
            // A busy machine must not turn a test of what is stopped into
            // one of the time limit.
            .env("YHOOKY_COMMIT_CHECK_LIMIT_MS", "120000")
            .env("YHOOKY_CHANGED_STATE_DIR", dir.join("changed"))
            .env("YHOOKY_COMMIT_CHECK_STATE_DIR", dir.join("checked"))
            .env("YHOOKY_REFUSAL_NOTE_STATE_DIR", dir.join("note"));
    }

    fn run_in(&self, folder: &Path, command: &str, env: &[(&str, &str)]) -> Done {
        let mut bash = Command::new(bash());
        bash.args(["-c", command])
            .current_dir(folder)
            .stdin(Stdio::null());
        self.env(&mut bash);
        bash.envs(env.iter().copied());
        let Output {
            status,
            stdout,
            stderr,
        } = bash.output().unwrap();
        let out = String::from_utf8_lossy(&stdout).into_owned();
        let said = format!("{}{out}", String::from_utf8_lossy(&stderr));
        Done {
            ok: status.success(),
            said,
            out,
        }
    }

    /// Runs `command` as the user does (no session), and it must succeed.
    fn plain(&self, command: &str) -> String {
        let done = self.run_in(&self.repo, command, &[]);
        assert!(done.ok, "{command}: {}", done.said);
        done.out
    }

    fn head(&self) -> String {
        self.run_in(&self.repo, "git rev-parse -q --verify HEAD", &[])
            .out
    }

    /// The files the last commit changed.
    fn committed(&self) -> Vec<String> {
        self.plain("git -c core.quotepath=false show --name-only --no-renames --format= HEAD")
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn session<'a>(&'a self, name: &'a str) -> Session<'a> {
        Session { world: self, name }
    }
}

struct Session<'a> {
    world: &'a World,
    name: &'a str,
}

impl Session<'_> {
    fn run(&self, command: &str) -> Done {
        self.world.run_in(
            &self.world.repo,
            command,
            &[("CLAUDE_CODE_SESSION_ID", self.name)],
        )
    }

    fn hook(&self, event: &str, tool: &str, tool_input: &Value) {
        use std::io::Write;
        let input = json!({
            "hook_event_name": event,
            "tool_name": tool,
            "session_id": self.name,
            "tool_use_id": format!("toolu_{}", self.name),
            "cwd": slashed(&self.world.repo),
            "tool_input": tool_input,
            "duration_ms": 100,
        });
        let mut command = Command::new(EXE);
        command.arg("hook").current_dir(&self.world.repo);
        self.world.env(&mut command);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.to_string().as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
    }

    /// An Edit, Write or MultiEdit that leaves `file` holding `text`.
    fn tool(&self, tool: &str, file: &str, text: &str) {
        let path = self.world.repo.join(file);
        let input = json!({ "file_path": path.to_string_lossy() });
        self.hook("PreToolUse", tool, &input);
        self.world.put(file, text);
        self.hook("PostToolUse", tool, &input);
    }

    fn edit(&self, file: &str, text: &str) {
        self.tool("Edit", file, text);
    }

    /// A Bash call that really runs `command`.
    fn bash(&self, command: &str) -> Done {
        let input = json!({ "command": command });
        self.hook("PreToolUse", "Bash", &input);
        let done = self.run(command);
        self.hook("PostToolUse", "Bash", &input);
        done
    }
}

/// `command`, a commit that takes `file`, is stopped with nothing
/// committed; sent again, it commits the file.
fn stops_once(world: &World, me: &Session, command: &str, file: &str) {
    let before = world.head();
    let first = me.run(command);
    assert!(!first.ok, "{command}: went through: {}", first.said);
    assert!(first.said.contains(STOPPED), "{command}: {}", first.said);
    assert!(first.said.contains(file), "{command}: {}", first.said);
    assert_eq!(world.head(), before, "{command}");
    let again = me.run(command);
    assert!(again.ok, "{command}: {}", again.said);
    assert!(
        world.committed().iter().any(|f| f == file),
        "{command}: {:?}",
        world.committed()
    );
}

/// `command` commits without a word from the check.
fn passes(world: &World, me: &Session, command: &str) {
    let before = world.head();
    let done = me.run(command);
    assert!(done.ok, "{command}: {}", done.said);
    assert!(!done.said.contains("yhooky"), "{command}: {}", done.said);
    assert_ne!(world.head(), before, "{command}");
}

const FILES: [&str; 4] = ["own/a.md", "theirs/a.md", "clean/c.md", "r.md"];

/// `me` changed own/a.md, `them` changed theirs/a.md; neither committed.
fn shared() -> World {
    let world = World::new(&FILES);
    world.session("me").edit("own/a.md", "one\nmine\n");
    world.session("them").edit("theirs/a.md", "one\nforeign\n");
    world
}

#[test]
fn another_sessions_change_is_stopped_however_the_commit_is_written() {
    for command in [
        "git commit -q -m x -- theirs",
        "git commit -q -m x -- .",
        "git commit -q -a -m x",
        "git add -A && git commit -q -m x",
        "git add theirs/a.md; git commit -q -m x",
        "git add theirs/a.md; git commit -q -i -m x -- own",
        "git commit -q -m x theirs/a.md -- own/a.md",
        "eval 'git commit -q -a -m x'",
        "echo theirs/a.md | xargs git commit -q -m x -- own/a.md",
        "git -C own -C ../theirs commit -q -m x -- .",
        "false && cd own; git commit -q -m x -- .",
        "cd own && git -C .. commit -q -m x -- theirs",
        "command cd theirs; git commit -q -m x -- .",
        "D=theirs; git commit -q -m x -- $D/a.md",
        "git commit -q -m x -- 'theirs*'",
        "cp .git/index .git/i2; GIT_INDEX_FILE=.git/i2 git commit -q -a -m x",
        "GIT_DIR=.git git commit -q -a -m x",
        "GIT_ICASE_PATHSPECS=1 git commit -q -a -m x",
        "git --icase-pathspecs commit -q -m x -- THEIRS",
    ] {
        let world = shared();
        stops_once(&world, &world.session("me"), command, "theirs/a.md");
    }
}

#[test]
fn a_commit_of_other_content_is_stopped_again() {
    let world = shared();
    let me = world.session("me");
    assert!(!me.run("git commit -q -a -m x").ok);
    me.edit("own/a.md", "one\nmine\nmore\n");
    let second = me.run("git commit -q -a -m x");
    assert!(
        !second.ok && second.said.contains(STOPPED),
        "{}",
        second.said
    );
    assert!(me.run("git commit -q -a -m x").ok);
    // What passed once for a session does not pass another.
    let world = World::new(&FILES);
    world.session("them").edit("r.md", "one\nforeign\n");
    assert!(!world.session("me").run("git commit -q -a -m x").ok);
    assert!(!world.session("you").run("git commit -q -a -m x").ok);
}

#[test]
fn new_files_and_deletions_of_another_session_are_stopped() {
    // Made by Write, a redirect, cp into a folder, a script; and removals.
    for (change, file, command) in [
        ("", "theirs/new.md", "git add theirs && git commit -q -m x"),
        (
            "echo n > theirs/new.md",
            "theirs/new.md",
            "git add theirs && git commit -q -m x",
        ),
        (
            "cp r.md theirs/",
            "theirs/r.md",
            "git add theirs && git commit -q -m x",
        ),
        (
            "bash ../make.sh",
            "theirs/made.md",
            "git add theirs && git commit -q -m x",
        ),
        ("rm theirs/a.md", "theirs/a.md", "git commit -q -a -m x"),
        (
            "git mv theirs/a.md clean/",
            "clean/a.md",
            "git commit -q -m x",
        ),
    ] {
        let world = World::new(&FILES);
        let them = world.session("them");
        world.put("../make.sh", "echo n > theirs/made.md\n");
        if change.is_empty() {
            them.tool("Write", file, "new\n");
        } else {
            let done = them.bash(change);
            assert!(done.ok, "{change}: {}", done.said);
        }
        stops_once(&world, &world.session("me"), command, file);
    }
}

#[test]
fn a_change_the_other_session_committed_does_not_stop() {
    let world = World::new(&FILES);
    let (me, them) = (world.session("me"), world.session("them"));
    them.edit("theirs/a.md", "one\ntheirs\n");
    passes(&world, &them, "git commit -q -a -m theirs");
    me.edit("theirs/a.md", "one\ntheirs\nmine\n");
    passes(&world, &me, "git commit -q -a -m mine");
    // Changed and committed in one call: the record is written after the
    // commit, with the time of the change. Commit times are in whole
    // seconds, and a commit in the second of the change holds it.
    assert!(
        them.bash(
            "echo t >> r.md; GIT_COMMITTER_DATE=\"@$(stat -c %Y r.md) +0000\" git commit -q -a -m theirs"
        )
        .ok
    );
    me.edit("r.md", "one\nt\nmine\n");
    passes(&world, &me, "git commit -q -a -m mine");
}

#[test]
fn a_sessions_own_changes_pass_without_a_word() {
    let world = World::new(&["a.md", "b.md", "c.md", "d/e.md"]);
    let me = world.session("me");
    me.edit("a.md", "two\n");
    me.tool("MultiEdit", "b.md", "two\n");
    assert!(me.bash("sed -i s/one/two/ c.md").ok);
    world.put("../fix.py", "open('d/e.md', 'a').write('two')\n");
    assert!(me.bash("python ../fix.py || python3 ../fix.py").ok);
    assert!(me.bash("echo n > new.md").ok);
    me.tool("Write", "d/written.md", "n\n");
    passes(&world, &me, "git add -A && git commit -q -m x");
    assert_eq!(world.committed().len(), 6);
}

#[test]
fn a_file_no_session_has_a_record_of_is_named_and_passes() {
    let names: Vec<String> = (0..12).map(|n| format!("f{n:02}.md")).collect();
    let files: Vec<&str> = names.iter().map(String::as_str).collect();
    let world = World::new(&files);
    for file in &files {
        world.put(file, "by hand\n");
    }
    let done = world.session("me").run("git commit -q -a -m x");
    assert!(done.ok, "{}", done.said);
    assert!(done.said.contains(UNKNOWN), "{}", done.said);
    assert!(done.said.contains("f09.md"), "{}", done.said);
    assert!(!done.said.contains("f10.md"), "{}", done.said);
    assert!(done.said.contains("ほか 2 件"), "{}", done.said);
    assert_eq!(world.committed().len(), 12);
}

#[test]
fn a_call_that_left_the_content_records_nothing() {
    let world = World::new(&FILES);
    let them = world.session("them");
    them.tool("Write", "r.md", "one\n");
    assert!(them.bash("cp r.md r.tmp; cp r.tmp r.md; rm r.tmp").ok);
    world.put("r.md", "by hand\n");
    let done = world.session("me").run("git commit -q -a -m x");
    assert!(done.ok && done.said.contains(UNKNOWN), "{}", done.said);
}

#[test]
fn does_nothing_for_the_user_own_lines_and_merges() {
    let world = shared();
    passes(&world, &world.session(""), "git commit -q -a -m x");
    let world = shared();
    passes(
        &world,
        &world.session("me"),
        "YHOOKY_OWN_LINES_ONLY=1 git commit -q -a -m x",
    );
    for (start, head) in [
        ("git merge -q --no-ff --no-commit side", "MERGE_HEAD"),
        (
            "git cherry-pick -n side && git rev-parse side > .git/CHERRY_PICK_HEAD",
            "CHERRY_PICK_HEAD",
        ),
    ] {
        let world = World::new(&FILES);
        world.plain(
            "git checkout -q -b side && echo s > s.md && git add s.md && git commit -q -m s && git checkout -q main",
        );
        world.plain(start);
        assert!(world.repo.join(".git").join(head).exists(), "{start}");
        world.session("them").edit("theirs/a.md", "one\nforeign\n");
        passes(&world, &world.session("me"), "git commit -q -a -m x");
    }
}

#[test]
fn the_first_commit_and_an_amend_are_checked() {
    let world = World::unborn();
    world.session("them").tool("Write", "theirs.md", "t\n");
    stops_once(
        &world,
        &world.session("me"),
        "git add -A && git commit -q -m x",
        "theirs.md",
    );

    let world = shared();
    let me = world.session("me");
    stops_once(
        &world,
        &me,
        "git commit -q -a --amend --no-edit",
        "theirs/a.md",
    );
}

#[test]
fn paths_with_spaces_and_japanese_are_read() {
    let file = "資料 の 置き場/[id] 記録.md";
    let world = World::new(&[file]);
    world.session("them").edit(file, "two\n");
    let me = world.session("me");
    let before = world.head();
    let first = me.run("git commit -q -a -m x");
    assert!(!first.ok && first.said.contains(file), "{}", first.said);
    assert_eq!(world.head(), before);
    // Committed since: the file is looked up by its own name, not as a
    // pattern.
    passes(&world, &world.session("them"), "git commit -q -a -m theirs");
    me.edit(file, "three\n");
    passes(&world, &me, "git commit -q -a -m mine");
}

#[test]
fn a_linked_worktree_and_a_submodule_are_checked() {
    let world = World::new(&FILES);
    world.plain("git worktree add -q ../w -b w");
    let linked = world.dir.path().join("w");
    let them = world.session("them");
    them.edit("../w/r.md", "one\nforeign\n");
    let me = ("CLAUDE_CODE_SESSION_ID", "me");
    let first = world.run_in(&linked, "git commit -q -a -m x", &[me]);
    assert!(!first.ok && first.said.contains(STOPPED), "{}", first.said);
    assert!(world.run_in(&linked, "git commit -q -a -m x", &[me]).ok);
    // The same path in the main worktree is another file.
    world.put("r.md", "by hand\n");
    let main = world.session("me").run("git commit -q -a -m x");
    assert!(main.ok && !main.said.contains(STOPPED), "{}", main.said);

    world.plain(
        "git init -q ../lib && echo one > ../lib/s.md && git -C ../lib add s.md && GIT_COMMITTER_DATE=\"@$(($(date +%s)-3600)) +0000\" git -C ../lib commit -q -m s",
    );
    world.plain("git submodule --quiet add ../lib sub 2>&1 && git commit -q -m sub");
    world.hook_of(&world.repo.join(".git/modules/sub"), "");
    them.edit("sub/s.md", "foreign\n");
    let sub = world.repo.join("sub");
    let first = world.run_in(&sub, "git commit -q -a -m x", &[me]);
    assert!(!first.ok && first.said.contains("s.md"), "{}", first.said);
    assert!(world.run_in(&sub, "git commit -q -a -m x", &[me]).ok);
    // The superproject commits where the submodule is, which no call
    // changed as a file.
    let above = world.session("me").run("git commit -q -a -m x");
    assert!(above.ok && above.said.contains(UNKNOWN), "{}", above.said);
}

/// An executable that stands for git: it notes that it was run, then
/// sleeps for `FAKE_GIT_SECONDS`, or fails at once without it.
fn fake_git(folder: &Path) {
    let source = folder.join("git.rs");
    std::fs::write(
        &source,
        r#"fn main() {
    let mark = std::env::var("FAKE_GIT_MARK").unwrap();
    std::fs::write(mark, "run").unwrap();
    let seconds = std::env::var("FAKE_GIT_SECONDS").ok().and_then(|s| s.parse().ok());
    match seconds {
        Some(s) => std::thread::sleep(std::time::Duration::from_secs(s)),
        None => std::process::exit(1),
    }
}
"#,
    )
    .unwrap();
    let made = Command::new("rustc")
        .arg("-o")
        .arg(folder.join(format!("git{}", std::env::consts::EXE_SUFFIX)))
        .arg(&source)
        .status()
        .unwrap();
    assert!(made.success());
}

#[test]
fn a_slow_or_failing_git_stops_once_and_says_why() {
    let world = shared();
    let fake = world.dir.path().join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    fake_git(&fake);
    // Only the check gets the fake: git puts its own folder first in the
    // PATH of a hook.
    let cd = slashed(&fake);
    world.hook_of(
        &world.repo.join(".git"),
        &format!("[ -n \"$FAKE_GIT\" ] && PATH=\"$(cd '{cd}' && pwd):$PATH\""),
    );
    let mark = fake.join("run");
    let mark_text = slashed(&mark);
    let me = world.session("me");
    for (seconds, why) in [("20", "4 秒以内に終わらない"), ("", "git ")] {
        let env = [
            ("CLAUDE_CODE_SESSION_ID", "me"),
            ("FAKE_GIT", "1"),
            ("FAKE_GIT_MARK", mark_text.as_str()),
            ("FAKE_GIT_SECONDS", seconds),
            ("YHOOKY_COMMIT_CHECK_LIMIT_MS", "4000"),
        ];
        let commit = || world.run_in(&world.repo, "git commit -q -a -m x", &env);
        let _ = std::fs::remove_file(&mark);
        let before = world.head();
        let started = std::time::Instant::now();
        let first = commit();
        let took = started.elapsed();
        assert!(mark.exists(), "the fake git was run");
        assert!(!first.ok && first.said.contains(why), "{}", first.said);
        assert!(took < Duration::from_secs(19), "{took:?}");
        assert_eq!(world.head(), before);
        // git tells no tree either: the next attempt goes through.
        let again = commit();
        assert!(again.ok, "{}", again.said);
        assert_ne!(world.head(), before);
        me.edit("own/a.md", "one\nmine\nmore\n");
    }
}

/// The hook written in git's settings, as git 2.54 and later take it.
#[test]
fn a_hook_in_gits_settings_is_run_by_a_new_git() {
    let world = shared();
    std::fs::remove_file(world.repo.join(".git/hooks/pre-commit")).unwrap();
    let version = world.plain("git --version");
    let mut numbers = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse::<u32>().ok());
    if (numbers.next(), numbers.next()) < (Some(2), Some(54)) {
        return;
    }
    let exe = slashed(Path::new(EXE));
    world.plain(&format!(
        "git config hook.yhooky.command '\"{exe}\" commit-check' && git config hook.yhooky.event pre-commit"
    ));
    stops_once(
        &world,
        &world.session("me"),
        "git commit -q -a -m x",
        "theirs/a.md",
    );
}
