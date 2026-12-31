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

    /// Puts the pre-commit and post-commit hooks into the git folder
    /// `git_dir`, with `first` run before the check in each.
    fn hook_of(&self, git_dir: &Path, first: &str) {
        let hooks = git_dir.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let exe = slashed(Path::new(EXE));
        for (name, args) in [
            ("pre-commit", "commit-check; [ $? -ne 79 ]"),
            ("post-commit", "commit-check settle"),
        ] {
            let path = hooks.join(name);
            let text = format!("#!/bin/sh\n{first}\n\"{exe}\" {args}\n");
            std::fs::write(&path, text).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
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
            .env("YHOOKY_SETTLE_LIMIT_MS", "120000")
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
        self.hook_taking(event, tool, tool_input, 100);
    }

    fn hook_taking(&self, event: &str, tool: &str, tool_input: &Value, ms: u64) {
        use std::io::Write;
        let input = json!({
            "hook_event_name": event,
            "tool_name": tool,
            "session_id": self.name,
            "tool_use_id": format!("toolu_{}", self.name),
            "cwd": slashed(&self.world.repo),
            "tool_input": tool_input,
            "duration_ms": ms,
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

    /// A Bash call that really runs `command` and took `ms`.
    fn bash_taking(&self, command: &str, ms: u64) -> Done {
        let input = json!({ "command": command });
        self.hook("PreToolUse", "Bash", &input);
        let done = self.run(command);
        self.hook_taking("PostToolUse", "Bash", &input, ms);
        done
    }

    /// A Bash call that has run `command` and not ended.
    fn running(&self, command: &str) -> Done {
        self.hook("PreToolUse", "Bash", &json!({ "command": command }));
        self.run(command)
    }

    fn ended(&self, command: &str) {
        self.hook("PostToolUse", "Bash", &json!({ "command": command }));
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
fn the_same_files_with_the_same_content_go_through_the_second_time() {
    let world = shared();
    let me = world.session("me");
    assert!(!me.run("git commit -q -a -m x").ok);
    // Another file of the commit changes: what was stopped is the same.
    me.edit("own/a.md", "one\nmine\nmore\n");
    assert!(me.run("git commit -q -a -m x").ok);
    // The stopped file holds other content: stopped again.
    let world = shared();
    let me = world.session("me");
    assert!(!me.run("git commit -q -a -m x").ok);
    world
        .session("them")
        .edit("theirs/a.md", "one\nforeign\nmore\n");
    let second = me.run("git commit -q -a -m x");
    assert!(
        !second.ok && second.said.contains(STOPPED),
        "{}",
        second.said
    );
    // What passed once for a session does not pass another.
    let world = World::new(&FILES);
    world.session("them").edit("r.md", "one\nforeign\n");
    assert!(!world.session("me").run("git commit -q -a -m x").ok);
    assert!(!world.session("you").run("git commit -q -a -m x").ok);
}

/// Lines enough apart that a patch of the first line stands alone.
fn long(first: &str, last: &str) -> String {
    let middle: String = (0..20).map(|n| format!("{n}\n")).collect();
    format!("{first}{middle}{last}")
}

const PATCH: &str = "--- a/r.md\n+++ b/r.md\n@@ -1,3 +1,4 @@\n+mine\n 0\n 1\n 2\n";

/// `them` and `me` changed r.md, and `PATCH` is `me`'s line of it.
fn both_in_one_file() -> World {
    let world = World::new(&FILES);
    world.put("r.md", &long("", ""));
    world.plain("git commit -q -a -m long");
    world.session("them").edit("r.md", &long("", "foreign\n"));
    world
        .session("me")
        .edit("r.md", &long("mine\n", "foreign\n"));
    world.put("../p", PATCH);
    world
}

/// The next commit of everything by `who` is stopped for r.md.
fn still_stopped(world: &World, who: &str) {
    let before = world.head();
    let done = world.session(who).run("git commit -q -a -m rest");
    assert!(!done.ok && done.said.contains(STOPPED), "{}", done.said);
    assert!(done.said.contains("r.md"), "{}", done.said);
    assert_eq!(world.head(), before);
}

#[test]
fn what_another_session_left_in_a_file_is_stopped_after_its_own_lines() {
    // Committing only its own lines, as the stop says: stopped once more,
    // as what is staged is other content.
    let world = both_in_one_file();
    let me = world.session("me");
    assert!(!me.run("git commit -q -a -m x").ok);
    let own = "git apply --cached ../p && git commit -q -m own";
    let first = me.run(own);
    assert!(!first.ok && first.said.contains(STOPPED), "{}", first.said);
    assert!(me.run("git commit -q -m own").ok);
    still_stopped(&world, "me");

    let world = both_in_one_file();
    let me = world.session("me");
    let done = me.run("git apply --cached ../p && YHOOKY_OWN_LINES_ONLY=1 git commit -q -m own");
    assert!(done.ok, "{}", done.said);
    still_stopped(&world, "third");
}

#[test]
fn what_another_session_left_in_a_file_is_stopped_after_an_amend_or_a_rebase() {
    // An amend with another file.
    let world = World::new(&FILES);
    let me = world.session("me");
    me.edit("r.md", "one\nmine\n");
    passes(&world, &me, "git commit -q -a -m x");
    world.session("them").edit("r.md", "one\nmine\nforeign\n");
    me.edit("own/a.md", "mine\n");
    assert!(me.run("git commit -q --amend -m better -- own/a.md").ok);
    still_stopped(&world, "me");

    // A rebase that puts the change aside and back.
    let world = World::new(&FILES);
    let me = world.session("me");
    world.plain(
        "git clone -q --bare . ../o.git && git remote add origin ../o.git && git fetch -q \
         && git branch -q -u origin/main && git clone -q ../o.git ../k && cd ../k \
         && echo k > k.md && git add k.md && git commit -q -m k && git push -q",
    );
    me.edit("r.md", "one\nmine\n");
    passes(&world, &me, "git commit -q -a -m x");
    world.session("them").edit("r.md", "one\nmine\nforeign\n");
    let pulled = me.bash("git pull -q --rebase --autostash");
    assert!(pulled.ok, "{}", pulled.said);
    still_stopped(&world, "me");
}

/// `me` commits again after `them` changed r.md unseen, and is told the name.
fn named_on_the_next_commit(world: &World) {
    let done = world.session("me").run("git commit -q -a -m later");
    assert!(done.ok, "{}", done.said);
    assert!(
        done.said.contains(UNKNOWN) && done.said.contains("r.md"),
        "{}",
        done.said
    );
}

fn committed_by_me() -> World {
    let world = World::new(&FILES);
    let me = world.session("me");
    me.edit("r.md", "one\nmine\n");
    passes(&world, &me, "git commit -q -a -m x");
    world
}

#[test]
fn a_change_without_a_record_after_a_commit_is_named() {
    let world = committed_by_me();
    let input = json!({ "command": "echo foreign >> r.md", "run_in_background": true });
    let them = world.session("them");
    them.hook("PreToolUse", "Bash", &input);
    them.run("echo foreign >> r.md");
    them.hook("PostToolUse", "Bash", &input);
    named_on_the_next_commit(&world);

    let world = committed_by_me();
    world
        .session("them")
        .bash_taking("echo foreign >> r.md", 61_000);
    named_on_the_next_commit(&world);

    let world = committed_by_me();
    world.put("r.md", "one\nmine\nby hand\n");
    named_on_the_next_commit(&world);

    // Changed again, unseen, after the change this session has a record of.
    let world = World::new(&FILES);
    world.session("me").edit("r.md", "one\nmine\n");
    world.put("r.md", "one\nmine\nby hand\n");
    let done = world.session("me").run("git commit -q -a -m x");
    assert!(
        done.ok && done.said.contains("記録の後に") && done.said.contains("r.md"),
        "{}",
        done.said
    );

    // Put aside by its session, committed over, brought back.
    let world = World::new(&FILES);
    world.put("r.md", &long("", ""));
    world.plain("git commit -q -a -m long");
    let them = world.session("them");
    them.edit("r.md", &long("", "foreign\n"));
    them.bash("git stash -q");
    let me = world.session("me");
    me.edit("r.md", &long("mine\n", ""));
    // Their record outlives the stash: stopped once.
    stops_once(&world, &me, "git commit -q -a -m x", "r.md");
    them.bash("git stash pop -q");
    named_on_the_next_commit(&world);
}

#[test]
fn a_commit_that_names_the_file_names_a_change_it_did_not_make() {
    for command in [
        "git commit -q -m y -- r.md",
        "git add r.md && git commit -q -m y",
    ] {
        let world = committed_by_me();
        world.put("r.md", "one\nmine\nby hand\n");
        let done = world.session("me").bash(command);
        assert!(
            done.ok && done.said.contains(UNKNOWN) && done.said.contains("r.md"),
            "{command}: {}",
            done.said
        );
    }
    // What the committing call itself changed or made is its session's.
    let world = World::new(&FILES);
    world.put(
        "../fix.py",
        "open('r.md', 'a', newline='').write('two\\n')\n",
    );
    for command in [
        "python ../fix.py && git commit -q -m x -- r.md",
        "cat > new.md <<'E' && git add new.md && git commit -q -m n\nn\nE",
    ] {
        let before = world.head();
        let done = world.session("me").bash(command);
        assert!(
            done.ok && !done.said.contains("yhooky"),
            "{command}: {}",
            done.said
        );
        assert_ne!(world.head(), before, "{command}");
    }
}

/// The post-commit hook may be missing or run out of time: what HEAD holds
/// is committed all the same.
#[test]
fn a_record_that_head_holds_stops_nothing() {
    for autocrlf in ["false", "true"] {
        let world = World::new(&FILES);
        std::fs::remove_file(world.repo.join(".git/hooks/post-commit")).unwrap();
        world.plain(&format!("git config core.autocrlf {autocrlf}"));
        let end = if autocrlf == "true" { "\r\n" } else { "\n" };
        let them = world.session("them");
        them.edit("r.md", &format!("one{end}theirs{end}"));
        them.tool("Write", "new.md", &format!("new{end}"));
        assert!(them.bash("rm clean/c.md").ok);
        let done = them.run("git add -A && git commit -q -m theirs");
        assert!(done.ok, "{}", done.said);
        let me = world.session("me");
        for more in ["mine", "more"] {
            me.edit("r.md", &format!("one{end}theirs{end}{more}{end}"));
            me.edit("new.md", &format!("new{end}{more}{end}"));
            me.tool("Write", "clean/c.md", &format!("{more}{end}"));
            passes(&world, &me, "git add -A && git commit -q -m mine");
        }
    }
    // Only its own lines committed: the others' record is not what HEAD
    // holds, and stops as before.
    let world = both_in_one_file();
    std::fs::remove_file(world.repo.join(".git/hooks/post-commit")).unwrap();
    let done = world
        .session("me")
        .run("git apply --cached ../p && YHOOKY_OWN_LINES_ONLY=1 git commit -q -m own");
    assert!(done.ok, "{}", done.said);
    still_stopped(&world, "third");
}

#[test]
fn what_a_running_call_of_another_session_wrote_is_stopped() {
    let world = committed_by_me();
    let them = world.session("them");
    them.running("echo foreign >> r.md");
    stops_once(
        &world,
        &world.session("me"),
        "git commit -q -a -m y",
        "r.md",
    );

    // The call writes only after the file was committed.
    for change in ["rm r.md", "cp -p ../old.md r.md"] {
        let world = World::new(&FILES);
        world.put("../old.md", "foreign\n");
        let (me, them) = (world.session("me"), world.session("them"));
        me.edit("r.md", "mine\n");
        them.hook("PreToolUse", "Bash", &json!({ "command": change }));
        passes(&world, &me, "git commit -q -a -m x");
        them.run(change);
        them.ended(change);
        stops_once(&world, &me, "git commit -q -a -m y", "r.md");
    }

    // One call commits the file, then changes it again.
    let world = World::new(&FILES);
    let them = world.session("them");
    assert!(
        them.bash("echo t >> r.md; git commit -q -m t -- r.md; rm r.md")
            .ok
    );
    stops_once(
        &world,
        &world.session("me"),
        "git commit -q -a -m y",
        "r.md",
    );
}

/// An edit that fails or is refused ends without PostToolUse: what was kept
/// before it must not speak for the session, or against the others.
#[test]
fn an_edit_whose_end_was_not_seen_decides_nothing() {
    let edit = |world: &World| json!({ "file_path": world.repo.join("r.md").to_string_lossy() });

    let world = committed_by_me();
    let input = edit(&world);
    world.session("me").hook("PreToolUse", "Edit", &input);
    world.put("r.md", "one\nmine\nby hand\n");
    named_on_the_next_commit(&world);

    let world = committed_by_me();
    let input = edit(&world);
    world.session("them").hook("PreToolUse", "Edit", &input);
    let me = world.session("me");
    me.edit("r.md", "one\nmine\nmore\n");
    passes(&world, &me, "git commit -q -a -m y");
}

#[test]
fn a_sessions_own_work_stays_quiet() {
    let world = World::new(&["a.md", "b.md"]);
    let me = world.session("me");
    world.put("../fix.sh", "echo two >> a.md\n");
    assert!(me.bash("bash ../fix.sh && git commit -q -a -m one").ok);
    me.edit("a.md", "1\n");
    passes(&world, &me, "git commit -q -a -m two");
    me.edit("a.md", "2\n");
    passes(&world, &me, "git commit -q -a -m three");
    // A formatter that is given the file.
    me.edit("a.md", "three\n");
    world.put("../fmt.sh", "sed -i s/three/THREE/ \"$1\"\n");
    assert!(me.bash("bash ../fmt.sh a.md").ok);
    passes(&world, &me, "git commit -q -a -m four");
    // Another session changes a file and puts it back.
    let them = world.session("them");
    let was = std::fs::read_to_string(world.repo.join("a.md")).unwrap();
    them.edit("a.md", "for a while\n");
    them.edit("a.md", &was);
    me.edit("a.md", "mine\n");
    passes(&world, &me, "git commit -q -a -m five");
    them.tool("Write", "new.md", "n\n");
    assert!(them.bash("rm new.md").ok);
    me.tool("Write", "new.md", "mine\n");
    passes(&world, &me, "git add new.md && git commit -q -m six");
}

/// More files than are looked at one after another.
#[test]
fn many_files_are_each_checked_and_ended() {
    let names: Vec<String> = (0..20).map(|n| format!("f{n:02}.md")).collect();
    let files: Vec<&str> = names.iter().map(String::as_str).collect();
    let world = World::new(&files);
    let (me, them) = (world.session("me"), world.session("them"));
    for file in &files {
        them.edit(file, "two\n");
    }
    // One file is left in the working tree as it was not committed.
    let done = them.run("git add -A && git commit -q -m x && echo three >> f19.md");
    assert!(done.ok, "{}", done.said);
    for file in &files[..19] {
        me.edit(file, "mine\n");
    }
    passes(
        &world,
        &me,
        "git commit -q -m y -- f0* f10.md f11.md f12.md f13.md f14.md f15.md f16.md f17.md f18.md",
    );
    let before = world.head();
    them.edit("f19.md", "theirs\n");
    me.edit("f00.md", "more\n");
    let done = me.run("git commit -q -a -m z");
    assert!(!done.ok && done.said.contains("f19.md"), "{}", done.said);
    assert!(!done.said.contains("f00.md"), "{}", done.said);
    assert_eq!(world.head(), before);
}

const UNDER: &str = "変える前から";

/// `me` committed r.md, and someone then changed it by hand.
fn changed_by_hand_under(autocrlf: bool) -> (World, &'static str) {
    let world = World::new(&FILES);
    let end = if autocrlf { "\r\n" } else { "\n" };
    if autocrlf {
        world.plain("git config core.autocrlf true");
    }
    let me = world.session("me");
    me.edit("r.md", &format!("one{end}mine{end}"));
    let done = me.run("git commit -q -a -m x");
    assert!(done.ok, "{}", done.said);
    world.put("r.md", &format!("one{end}mine{end}by hand{end}"));
    (world, end)
}

/// The commit goes through and names r.md for what was under this session's
/// change.
fn names_what_was_under(world: &World, done: Done) {
    assert!(
        done.ok && done.said.contains(UNDER) && done.said.contains("r.md"),
        "{}",
        done.said
    );
    assert!(world.committed().iter().any(|f| f == "r.md"));
}

#[test]
fn an_edit_on_top_of_a_change_by_hand_names_the_file() {
    for autocrlf in [false, true] {
        let (world, end) = changed_by_hand_under(autocrlf);
        let me = world.session("me");
        me.edit("r.md", &format!("one{end}mine{end}by hand{end}more{end}"));
        names_what_was_under(&world, me.run("git commit -q -a -m y"));
    }
}

#[test]
fn a_command_that_changes_and_commits_on_top_of_a_change_by_hand_names_the_file() {
    for autocrlf in [false, true] {
        let (world, _) = changed_by_hand_under(autocrlf);
        let done = world
            .session("me")
            .bash("echo more >> r.md && git commit -q -a -m y");
        names_what_was_under(&world, done);
    }
}

#[test]
fn work_on_what_head_holds_stays_quiet() {
    for autocrlf in [false, true] {
        let world = World::new(&FILES);
        let end = if autocrlf { "\r\n" } else { "\n" };
        if autocrlf {
            world.plain("git config core.autocrlf true");
        }
        let me = world.session("me");
        // Edited twice.
        me.edit("r.md", &format!("one{end}two{end}"));
        me.edit("r.md", &format!("one{end}two{end}three{end}"));
        passes(&world, &me, "git commit -q -a -m x");
        // A part committed, then the rest, twice over.
        me.edit("r.md", &long("", "").replace('\n', end));
        passes(&world, &me, "git commit -q -a -m long");
        for (own, rest) in [("a", "b"), ("c", "d")] {
            let lines = long("", "").replace('\n', end);
            let part = format!("{own}{end}{lines}");
            me.edit("r.md", &part);
            assert!(me.run("git add r.md").ok);
            me.edit("r.md", &format!("{part}{rest}{end}"));
            passes(&world, &me, "git commit -q -m part");
            passes(&world, &me, "git commit -q -a -m rest");
            me.edit("r.md", &lines);
            passes(&world, &me, "git commit -q -a -m back");
        }
        // A new file, made and then changed.
        me.tool("Write", "new.md", &format!("n{end}"));
        me.edit("new.md", &format!("n{end}m{end}"));
        passes(&world, &me, "git add new.md && git commit -q -m new");
        // Another session's work, committed whole, then worked on.
        let them = world.session("them");
        them.edit("own/a.md", &format!("one{end}theirs{end}"));
        passes(&world, &them, "git commit -q -a -m theirs");
        me.edit("own/a.md", &format!("one{end}theirs{end}mine{end}"));
        passes(&world, &me, "git commit -q -a -m mine");
    }
}

/// What git stores is not the bytes of the working tree: git is asked, and
/// the records end all the same.
#[test]
fn records_of_a_file_git_converts_end_after_the_commit() {
    for (attribute, config) in [
        ("*.md filter=up", "git config filter.up.clean 'tr a-z A-Z'"),
        ("*.md ident", "true"),
        ("*.md working-tree-encoding=UTF-16LE-BOM", "true"),
        ("*.md text", "git config core.autocrlf true"),
    ] {
        for place in [".gitattributes", ".git/info/attributes"] {
            let world = World::new(&FILES);
            world.put(place, &format!("{attribute}\n"));
            world.plain(config);
            let text = match attribute {
                "*.md ident" => "$Id: x $\n".to_string(),
                "*.md text" => "two\r\n".to_string(),
                _ if attribute.contains("encoding") => "\u{feff}".to_string(),
                _ => "two\n".to_string(),
            };
            // In UTF-16 with its mark, as the file is in the working tree.
            let bytes: Vec<u8> = if attribute.contains("encoding") {
                format!("{text}two\n")
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect()
            } else {
                text.clone().into_bytes()
            };
            let them = world.session("them");
            let input = json!({ "file_path": world.repo.join("r.md").to_string_lossy() });
            them.hook("PreToolUse", "Write", &input);
            std::fs::write(world.repo.join("r.md"), &bytes).unwrap();
            them.hook("PostToolUse", "Write", &input);
            let done = them.run("git add r.md && git commit -q -m theirs");
            assert!(done.ok, "{attribute} {place}: {}", done.said);
            let left: Vec<PathBuf> = std::fs::read_dir(world.dir.path().join("changed"))
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.path().join("them"))
                .filter(|path| path.is_file())
                .collect();
            assert!(left.is_empty(), "{attribute} {place}: {left:?}");
        }
    }
}

/// `me` changed r.md, `how` then changed it unseen, and `me` changed it again.
fn changed_between_own_edits(how: &str) -> World {
    let world = World::new(&FILES);
    let me = world.session("me");
    me.edit("r.md", "one\nmine\n");
    match how {
        "by hand" => world.put("r.md", "one\nmine\ntheirs\n"),
        "background" => {
            let input = json!({ "command": "echo theirs >> r.md", "run_in_background": true });
            let them = world.session("them");
            them.hook("PreToolUse", "Bash", &input);
            them.run("echo theirs >> r.md");
            them.hook("PostToolUse", "Bash", &input);
        }
        _ => {
            world
                .session("them")
                .bash_taking("echo theirs >> r.md", 61_000);
        }
    }
    me.edit("r.md", "one\nmine\ntheirs\nmore\n");
    world
}

#[test]
fn a_change_nobody_recorded_between_the_sessions_own_is_named() {
    for how in ["by hand", "background", "long"] {
        for command in ["git commit -q -a -m x", "git commit -q -m x -- r.md"] {
            let world = changed_between_own_edits(how);
            names_what_was_under(&world, world.session("me").run(command));
        }
    }
    // By Bash calls, committed in a later one.
    let world = World::new(&FILES);
    let me = world.session("me");
    assert!(me.bash("echo mine >> r.md").ok);
    world.put("r.md", "one\nmine\ntheirs\n");
    assert!(me.bash("echo more >> r.md").ok);
    names_what_was_under(&world, me.run("git commit -q -a -m x"));
}

/// The record of a committed change is left when the post-commit hook did not
/// run or was cut off: what comes on top of it is told the same way.
#[test]
fn a_record_left_by_a_commit_does_not_hide_a_later_change() {
    for commit in [
        "YHOOKY_SETTLE_LIMIT_MS=0 git commit -q -a -m x",
        "git -c core.hooksPath=/nowhere commit -q -a -m x",
    ] {
        let world = World::new(&FILES);
        let me = world.session("me");
        me.edit("r.md", "one\nmine\n");
        let done = me.run(commit);
        assert!(done.ok, "{}", done.said);
        world.put("r.md", "one\nmine\ntheirs\n");
        me.edit("r.md", "one\nmine\ntheirs\nmore\n");
        names_what_was_under(&world, me.run("git commit -q -a -m y"));
        // Committed, and worked on again: nothing more to tell.
        me.edit("r.md", "one\nmine\ntheirs\nmore\nstill\n");
        passes(&world, &me, "git commit -q -a -m z");
    }
}

/// post-commit ends nothing while a rebase is stopped to change a commit.
#[test]
fn a_record_left_by_a_rebase_does_not_hide_a_later_change() {
    let world = World::new(&FILES);
    let me = world.session("me");
    me.edit("r.md", "one\nmine\n");
    passes(&world, &me, "git commit -q -a -m x");
    let done = me.bash("GIT_SEQUENCE_EDITOR='sed -i 1s/^pick/edit/' git rebase -q -i HEAD~1");
    assert!(done.ok, "{}", done.said);
    me.edit("r.md", "one\nmine\nmore\n");
    let done = me.bash("git commit -q -a --amend --no-edit && git rebase --continue");
    assert!(done.ok, "{}", done.said);
    world.put("r.md", "one\nmine\nmore\ntheirs\n");
    me.edit("r.md", "one\nmine\nmore\ntheirs\nstill\n");
    names_what_was_under(&world, me.run("git commit -q -a -m y"));
}

/// The shell scripts and the settings the README gives for the two hooks.
fn readme() -> (Vec<String>, Vec<String>) {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"))
        .unwrap()
        .replace("\r\n", "\n");
    let scripts = text
        .split("   ```sh\n")
        .filter_map(|block| block.split_once("   ```"))
        .map(|(block, _)| block)
        .filter(|block| block.starts_with("   #!/bin/sh"))
        .map(|block| {
            block
                .lines()
                .map(|line| format!("{}\n", line.trim_start()))
                .collect()
        })
        .collect();
    let settings = text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("git config --global hook."))
        .map(str::to_string)
        .collect();
    (scripts, settings)
}

/// A yhooky that does not do the check: it says so and exits with
/// `FAKE_EXIT`.
fn broken_yhooky(folder: &Path) {
    let source = folder.join("yhooky.rs");
    std::fs::write(
        &source,
        r#"fn main() {
    eprintln!("this yhooky cannot check");
    std::process::exit(std::env::var("FAKE_EXIT").unwrap().parse().unwrap());
}
"#,
    )
    .unwrap();
    let made = Command::new("rustc")
        .arg("-o")
        .arg(folder.join(format!("yhooky{}", std::env::consts::EXE_SUFFIX)))
        .arg(&source)
        .status()
        .unwrap();
    assert!(made.success());
}

/// With the hooks as the README gives them: a yhooky that is not there or
/// cannot check fails no commit, anybody's; a stop fails one.
fn only_a_stop_fails_a_commit(world: &World) {
    let fake = world.dir.path().join("broken");
    std::fs::create_dir_all(&fake).unwrap();
    broken_yhooky(&fake);
    let through = |folder: &Path| format!("PATH=\"$(cd '{}' && pwd):$PATH\"", slashed(folder));
    // Nothing but what git brings: no yhooky at all.
    let none = "PATH=/mingw64/bin:/ucrt64/bin:/usr/bin:/bin".to_string();
    let mut tried = vec![(none, "0", None)];
    // As a shim without its target, an older version, a panic, and a file
    // that cannot be run.
    for status in ["1", "2", "101", "126", "127"] {
        tried.push((through(&fake), status, Some("cannot check")));
    }
    for (n, (path, status, said)) in tried.iter().enumerate() {
        for session in ["me", ""] {
            world.put("own/a.md", &format!("{n} {session}\n"));
            let before = world.head();
            let done = world.session(session).run(&format!(
                "export FAKE_EXIT={status}; {path} git commit -q -m x -- own/a.md"
            ));
            assert!(done.ok, "{path} {status}: {}", done.said);
            assert_ne!(world.head(), before, "{path} {status}");
            if let Some(said) = said {
                assert!(done.said.contains(said), "{}", done.said);
            }
        }
    }
    let real = through(Path::new(EXE).parent().unwrap());
    world.session("them").edit("theirs/a.md", "foreign\n");
    stops_once(
        world,
        &world.session("me"),
        &format!("{real} git commit -q -a -m y"),
        "theirs/a.md",
    );
}

#[test]
fn the_readme_hook_files_fail_a_commit_only_for_a_stop() {
    let (scripts, _) = readme();
    assert_eq!(scripts.len(), 2);
    let world = World::new(&FILES);
    for (name, script) in ["pre-commit", "post-commit"].iter().zip(scripts) {
        std::fs::write(world.repo.join(".git/hooks").join(name), script).unwrap();
    }
    only_a_stop_fails_a_commit(&world);
}

#[test]
fn the_readme_settings_fail_a_commit_only_for_a_stop() {
    let (_, settings) = readme();
    assert_eq!(settings.len(), 4);
    let world = World::new(&FILES);
    let version = world.plain("git --version");
    let mut numbers = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse::<u32>().ok());
    // Hooks in the settings came with git 2.54.
    if (numbers.next(), numbers.next()) < (Some(2), Some(54)) {
        return;
    }
    for name in ["pre-commit", "post-commit"] {
        std::fs::remove_file(world.repo.join(".git/hooks").join(name)).unwrap();
    }
    for setting in settings {
        world.plain(&setting);
    }
    only_a_stop_fails_a_commit(&world);
}

#[test]
fn what_was_committed_whole_is_nobodys_change_any_more() {
    for committer in ["them", ""] {
        let world = World::new(&FILES);
        world.session("them").edit("r.md", "one\ntheirs\n");
        let done = world.session(committer).run("git commit -q -a -m theirs");
        assert!(done.ok, "{}", done.said);
        let me = world.session("me");
        me.edit("r.md", "one\ntheirs\nmine\n");
        passes(&world, &me, "git commit -q -a -m mine");
    }
}

#[test]
fn every_way_a_command_makes_a_file_is_recorded() {
    for (change, file) in [
        ("mkdir -p new/d && echo n > new/d/f.md", "new/d/f.md"),
        ("mkdir -p new && cat > new/f.md <<'E'\nn\nE", "new/f.md"),
        ("cp -t theirs ../q.md", "theirs/q.md"),
        ("dd if=../q.md of=r.md 2>/dev/null", "r.md"),
        ("sed -i s/one/two/ {r,clean/c}.md", "clean/c.md"),
        ("cp -r ../x theirs/", "theirs/x/d/f.md"),
        ("cp -r ../x copy", "copy/d/f.md"),
        ("cp -r ../x/. theirs", "theirs/d/f.md"),
        ("mv theirs moved", "moved/a.md"),
    ] {
        let world = World::new(&FILES);
        world.put("../q.md", "q\n");
        world.put("../x/d/f.md", "f\n");
        let them = world.session("them");
        let done = them.bash(change);
        assert!(done.ok, "{change}: {}", done.said);
        stops_once(
            &world,
            &world.session("me"),
            "git add -A && git commit -q -m x",
            file,
        );
    }
    // A notebook.
    let world = World::new(&["n.ipynb"]);
    let them = world.session("them");
    let input = json!({ "notebook_path": world.repo.join("n.ipynb").to_string_lossy() });
    them.hook("PreToolUse", "NotebookEdit", &input);
    world.put("n.ipynb", "two\n");
    them.hook("PostToolUse", "NotebookEdit", &input);
    stops_once(
        &world,
        &world.session("me"),
        "git commit -q -a -m x",
        "n.ipynb",
    );
}

#[test]
fn a_failed_call_is_recorded() {
    let world = World::new(&FILES);
    let them = world.session("them");
    let input = json!({ "command": "echo foreign >> r.md; false" });
    them.hook("PreToolUse", "Bash", &input);
    them.run("echo foreign >> r.md; false");
    them.hook("PostToolUseFailure", "Bash", &input);
    // Recorded, and no longer held as running: either alone would stop.
    let kept: Vec<String> = std::fs::read_dir(world.dir.path().join("changed"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("them").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(kept.len(), 1, "a record of r.md: {kept:?}");
    let held = world.dir.path().join("changed/.running/them");
    // The folder goes too once it is empty.
    assert_eq!(std::fs::read_dir(held).map_or(0, Iterator::count), 0);
    stops_once(
        &world,
        &world.session("me"),
        "git commit -q -a -m x",
        "r.md",
    );
}

#[test]
fn a_link_to_a_file_is_recorded_as_the_file() {
    let world = World::new(&FILES);
    let link = world.dir.path().join("link.md");
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(world.repo.join("r.md"), &link);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(world.repo.join("r.md"), &link);
    // Making a link needs a right that not every Windows account has.
    if made.is_err() {
        return;
    }
    let them = world.session("them");
    let input = json!({ "file_path": link.to_string_lossy() });
    them.hook("PreToolUse", "Edit", &input);
    world.put("r.md", "foreign\n");
    them.hook("PostToolUse", "Edit", &input);
    stops_once(
        &world,
        &world.session("me"),
        "git commit -q -a -m x",
        "r.md",
    );
}

#[test]
fn without_the_post_commit_hook_a_file_does_not_stop_for_ever() {
    let world = World::new(&FILES);
    std::fs::remove_file(world.repo.join(".git/hooks/post-commit")).unwrap();
    world.session("them").edit("r.md", "one\ntheirs\n");
    let me = world.session("me");
    stops_once(&world, &me, "git commit -q -a -m x", "r.md");
    // HEAD holds their change now: their record is at its end.
    me.edit("r.md", "one\ntheirs\nmine\n");
    passes(&world, &me, "git commit -q -a -m y");
}

#[test]
fn names_are_shown_also_when_nothing_can_be_kept() {
    let world = shared();
    std::fs::write(world.dir.path().join("checked"), "a file, no folder").unwrap();
    let done = world.session("me").run("git commit -q -a -m x");
    assert!(done.said.contains("theirs/a.md"), "{}", done.said);
}

#[test]
fn a_reader_that_goes_away_does_not_fail_the_commit() {
    let world = World::new(&FILES);
    for reader in ["2>&1 | true", "2>&-", "2>&1 | head -c 1 >/dev/null"] {
        world.put("r.md", &format!("{reader}\n"));
        world.put("clean/c.md", &format!("{reader}\n"));
        let before = world.head();
        let done = world.session("me").run(&format!(
            // `-q`: git itself dies writing its summary to a reader gone.
            "git commit -q -a -m x {reader}; exit ${{PIPESTATUS[0]}}"
        ));
        assert!(done.ok, "{reader}: {}", done.said);
        assert_ne!(world.head(), before, "{reader}");
    }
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
    // While a merge is committed, what came from the other side is not
    // looked at, and what differs from both is.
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
        passes(&world, &world.session("me"), "git commit -q -a -m x");
        world.plain("git reset -q --hard HEAD~1");
        world.plain(start);
        world.session("them").edit("theirs/a.md", "one\nforeign\n");
        stops_once(
            &world,
            &world.session("me"),
            "git commit -q -a -m x",
            "theirs/a.md",
        );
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
    std::fs::remove_file(world.repo.join(".git/hooks/post-commit")).unwrap();
    let version = world.plain("git --version");
    let mut numbers = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse::<u32>().ok());
    if (numbers.next(), numbers.next()) < (Some(2), Some(54)) {
        return;
    }
    let exe = slashed(Path::new(EXE));
    world.plain(&format!(
        "git config hook.check.command '\"{exe}\" commit-check' && git config hook.check.event pre-commit \
         && git config hook.settle.command '\"{exe}\" commit-check settle' && git config hook.settle.event post-commit"
    ));
    let me = world.session("me");
    stops_once(&world, &me, "git commit -q -a -m x", "theirs/a.md");
    me.edit("theirs/a.md", "mine after\n");
    passes(&world, &me, "git commit -q -a -m y");
}

/// A git that waits for `SLOW_GIT_MS` before it runs `REAL_GIT`, when its
/// arguments hold `SLOW_GIT_ON`.
fn slow_git(folder: &Path) {
    let source = folder.join("git.rs");
    std::fs::write(
        &source,
        r#"fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = |name| std::env::var(name).unwrap_or_default();
    if args.iter().any(|a| *a == env("SLOW_GIT_ON")) {
        std::fs::write(env("SLOW_GIT_MARK"), "run").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(env("SLOW_GIT_MS").parse().unwrap()));
    }
    let done = std::process::Command::new(env("REAL_GIT")).args(&args).status().unwrap();
    std::process::exit(done.code().unwrap_or(1));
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

fn locks(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap().filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            found.extend(locks(&path));
        } else if path.extension().is_some_and(|e| e == "lock") {
            found.push(path);
        }
    }
    found
}

#[test]
fn a_check_out_of_time_leaves_nothing_locked_and_after_a_commit_never_waits() {
    let world = shared();
    let fake = world.dir.path().join("slow");
    std::fs::create_dir_all(&fake).unwrap();
    slow_git(&fake);
    let cd = slashed(&fake);
    world.hook_of(
        &world.repo.join(".git"),
        &format!(
            "if [ -n \"$SLOW_GIT_ON\" ]; then export REAL_GIT=\"$(cygpath -m \"$(command -v git)\" 2>/dev/null || command -v git)\"; PATH=\"$(cd '{cd}' && pwd):$PATH\"; fi"
        ),
    );
    let mark = fake.join("run");
    let mark_text = slashed(&mark);
    // Before the commit: the diff of the check, for each way of committing.
    for command in [
        "git commit -q -a -m x",
        "git commit -q -m x -- r.md theirs",
        "git add -A; git commit -q -m x",
    ] {
        let env = [
            ("CLAUDE_CODE_SESSION_ID", "me"),
            ("SLOW_GIT_ON", "diff-index"),
            ("SLOW_GIT_MS", "6000"),
            ("SLOW_GIT_MARK", mark_text.as_str()),
            ("YHOOKY_COMMIT_CHECK_LIMIT_MS", "1000"),
        ];
        world.put("r.md", &format!("{command}\n"));
        let done = world.run_in(&world.repo, command, &env);
        assert!(!done.ok, "{}", done.said);
        // The check is gone; the git it left runs on to its end.
        std::thread::sleep(Duration::from_secs(9));
        assert!(mark.exists(), "{}", done.said);
        assert_eq!(
            locks(&world.repo.join(".git")),
            Vec::<PathBuf>::new(),
            "{command}"
        );
        world.plain("git add r.md");
        // The next attempt goes through, however slow git still is.
        assert!(world.run_in(&world.repo, command, &env).ok, "{command}");
    }
    // After the commit: two seconds at the most.
    std::fs::remove_file(&mark).unwrap();
    world.put("r.md", "after\n");
    let env = [
        ("YHOOKY_SETTLE_LIMIT_MS", "2000"),
        ("SLOW_GIT_ON", "diff-tree"),
        ("SLOW_GIT_MS", "20000"),
        ("SLOW_GIT_MARK", mark_text.as_str()),
    ];
    let started = std::time::Instant::now();
    let done = world.run_in(&world.repo, "git commit -q -a -m x", &env);
    assert!(done.ok && mark.exists(), "{}", done.said);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}

/// The same with git alone, with the time running out at different points.
#[test]
fn the_real_git_leaves_nothing_locked() {
    let world = shared();
    for ms in ["1", "20", "40", "60", "80", "120"] {
        world.put("r.md", &format!("{ms}\n"));
        let env = [
            ("CLAUDE_CODE_SESSION_ID", "me"),
            ("YHOOKY_COMMIT_CHECK_LIMIT_MS", ms),
        ];
        world.run_in(&world.repo, "git commit -q -a -m x", &env);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            locks(&world.repo.join(".git")),
            Vec::<PathBuf>::new(),
            "{ms}"
        );
    }
}
