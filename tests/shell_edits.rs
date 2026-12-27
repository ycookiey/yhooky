//! Files a Bash command changes are this session's own changes, as files an
//! Edit changes are: `git add` of them goes through, while a file with
//! changes that may be another session's does not.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use yhooky::builtin::stage_own_edit::mark_key;
use yhooky::input::Input;
use yhooky::output::Kind;

fn git(repo: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn top_of(repo: &Path) -> PathBuf {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .unwrap();
    PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
}

fn repo_with(root: &Path, name: &str, files: &[&str]) -> PathBuf {
    let repo = root.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    for file in files {
        std::fs::write(repo.join(file), "one\n").unwrap();
    }
    git(&repo, &[&["add"][..], files].concat());
    git(&repo, &["commit", "-q", "-m", "first"]);
    repo
}

fn hash(text: &str) -> String {
    sha1_smol::Sha1::from(text).digest().to_string()
}

struct Session {
    repo: PathBuf,
    name: String,
}

impl Session {
    fn new(repo: &Path, name: &str) -> Self {
        Self {
            repo: repo.to_path_buf(),
            name: format!("{name}-{}", common::run_id()),
        }
    }

    fn input(&self, event: &str, tool: &str, tool_input: Value, more: Value) -> Input {
        let mut raw = json!({
            "hook_event_name": event,
            "tool_name": tool,
            "session_id": self.name,
            "cwd": self.repo.to_string_lossy().replace('\\', "/"),
            "tool_input": tool_input,
        });
        for (key, value) in more.as_object().into_iter().flatten() {
            raw[key] = value.clone();
        }
        Input::parse(&raw.to_string()).unwrap()
    }

    /// A Bash call: before it runs, the files change, then after it.
    fn bash(&self, command: &str, id: &str, change: impl FnOnce(), after: Value) {
        let tool_input = json!({ "command": command });
        let more = json!({ "tool_use_id": id });
        let pre = self.input("PreToolUse", "Bash", tool_input.clone(), more.clone());
        assert!(yhooky::builtin::stage_own_edit::run(&pre).is_empty());
        change();
        let mut more = more;
        for (key, value) in after.as_object().into_iter().flatten() {
            more[key] = value.clone();
        }
        let event = more["event"].as_str().unwrap_or("PostToolUse").to_string();
        let post = self.input(&event, "Bash", tool_input, more);
        assert!(yhooky::builtin::stage_own_edit::run(&post).is_empty());
    }

    fn mark(&self, repo: &Path, file: &str) -> PathBuf {
        std::env::temp_dir()
            .join("claude-stage-own-edit-reminder")
            .join(&self.name)
            .join(mark_key(&top_of(repo), file))
    }

    fn add(&self, file: &str) -> Vec<yhooky::output::Finding> {
        let command = format!("git add {file}");
        yhooky::builtin::git_add_own::run(&self.input(
            "PreToolUse",
            "Bash",
            json!({ "command": command }),
            json!({}),
        ))
    }

    fn edit(&self, event: &str, file: &str) -> Vec<yhooky::output::Finding> {
        let path = self.repo.join(file).to_string_lossy().into_owned();
        yhooky::builtin::stage_own_edit::run(&self.input(
            event,
            "Edit",
            json!({ "file_path": path }),
            json!({}),
        ))
    }

    fn records(&self) -> PathBuf {
        std::env::temp_dir()
            .join("claude-shell-own-edit")
            .join(&self.name)
    }
}

fn write(repo: &Path, file: &str, text: &str) {
    std::fs::write(repo.join(file), text).unwrap();
}

#[test]
fn a_file_a_command_changed_from_head_is_this_sessions_own() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with(root.path(), "r", &["a.md"]);
    let s = Session::new(&repo, "from-head");
    assert_eq!(s.add("a.md").len(), 0, "as in HEAD");
    s.bash(
        "sed-keep-eol 's/one/two/' a.md",
        "toolu_1",
        || write(&repo, "a.md", "two\n"),
        json!({ "duration_ms": 200 }),
    );
    assert_eq!(
        std::fs::read_to_string(s.mark(&repo, "a.md")).unwrap(),
        hash("two\n")
    );
    assert!(s.add("a.md").is_empty(), "git add goes through");
    assert!(s.edit("PreToolUse", "a.md").is_empty(), "so does an Edit");
    assert_eq!(
        std::fs::read_to_string(s.mark(&repo, "a.md")).unwrap(),
        hash("two\n"),
        "and the mark stays as the command left it"
    );
    assert!(
        !s.records().join("toolu_1").exists(),
        "what was kept is gone"
    );
}

#[test]
fn a_file_an_edit_changed_and_a_command_changed_after_it_is_still_own() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with(root.path(), "r", &["a.md"]);
    let s = Session::new(&repo, "after-edit");
    assert!(s.edit("PreToolUse", "a.md").is_empty());
    write(&repo, "a.md", "two\n");
    assert!(s.edit("PostToolUse", "a.md").is_empty());
    s.bash(
        "cp /tmp/x a.md",
        "toolu_2",
        || write(&repo, "a.md", "three\n"),
        json!({ "duration_ms": 5 }),
    );
    assert_eq!(
        std::fs::read_to_string(s.mark(&repo, "a.md")).unwrap(),
        hash("three\n")
    );
    assert!(s.add("a.md").is_empty());
}

#[test]
fn changes_that_may_be_another_sessions_are_not_taken_in() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with(root.path(), "r", &["a.md", "b.md", "c.md"]);
    // Another session's lines are in a.md before the command.
    write(&repo, "a.md", "other\n");
    let s = Session::new(&repo, "not-own");
    s.bash(
        "sed-keep-eol 's/other/mine/' a.md",
        "toolu_3",
        || write(&repo, "a.md", "mine\n"),
        json!({ "duration_ms": 5 }),
    );
    assert!(!s.mark(&repo, "a.md").exists());
    let stopped = s.add("a.md");
    assert_eq!(stopped.len(), 1);
    assert!(matches!(stopped[0].kind, Kind::Deny));

    // A mark that says `changed` stays so.
    assert!(s.edit("PreToolUse", "b.md").is_empty());
    write(&repo, "b.md", "two\n");
    assert!(s.edit("PostToolUse", "b.md").is_empty());
    write(&repo, "b.md", "two\nother\n");
    assert!(s.edit("PreToolUse", "b.md").is_empty());
    assert_eq!(
        std::fs::read_to_string(s.mark(&repo, "b.md")).unwrap(),
        "changed"
    );
    s.bash(
        "cp x b.md",
        "toolu_4",
        || write(&repo, "b.md", "three\n"),
        json!({ "duration_ms": 5 }),
    );
    assert_eq!(
        std::fs::read_to_string(s.mark(&repo, "b.md")).unwrap(),
        "changed"
    );
    assert_eq!(s.add("b.md").len(), 1);

    // A file the other session changed while this session's mark stood.
    assert!(s.edit("PreToolUse", "c.md").is_empty());
    write(&repo, "c.md", "two\n");
    assert!(s.edit("PostToolUse", "c.md").is_empty());
    write(&repo, "c.md", "two\nother\n");
    s.bash(
        "cp x c.md",
        "toolu_5",
        || write(&repo, "c.md", "three\n"),
        json!({ "duration_ms": 5 }),
    );
    assert_eq!(
        std::fs::read_to_string(s.mark(&repo, "c.md")).unwrap(),
        hash("two\n"),
        "the mark is as the last edit left it"
    );
    assert_eq!(s.add("c.md").len(), 1);
}

#[test]
fn a_long_or_background_call_writes_no_mark() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with(root.path(), "r", &["a.md", "b.md", "c.md", "d.md"]);
    let s = Session::new(&repo, "long");
    s.bash(
        "cp x a.md",
        "toolu_6",
        || write(&repo, "a.md", "two\n"),
        json!({ "duration_ms": 60_001 }),
    );
    assert!(!s.mark(&repo, "a.md").exists());
    assert_eq!(s.add("a.md").len(), 1);
    s.bash(
        "cp x b.md",
        "toolu_7",
        || write(&repo, "b.md", "two\n"),
        json!({ "duration_ms": 60_000 }),
    );
    assert!(s.mark(&repo, "b.md").exists(), "a minute is not over it");

    // In the background: nothing is kept, so nothing is marked.
    let pre = s.input(
        "PreToolUse",
        "Bash",
        json!({ "command": "cp x c.md", "run_in_background": true }),
        json!({ "tool_use_id": "toolu_8" }),
    );
    assert!(yhooky::builtin::stage_own_edit::run(&pre).is_empty());
    assert!(!s.records().join("toolu_8").exists());
    write(&repo, "c.md", "two\n");
    let post = s.input(
        "PostToolUse",
        "Bash",
        json!({ "command": "cp x c.md", "run_in_background": true }),
        json!({ "tool_use_id": "toolu_8", "duration_ms": 5 }),
    );
    assert!(yhooky::builtin::stage_own_edit::run(&post).is_empty());
    assert!(!s.mark(&repo, "c.md").exists());

    // A failed call (PostToolUseFailure) counts as one that ran.
    s.bash(
        "cp x d.md",
        "toolu_9",
        || write(&repo, "d.md", "two\n"),
        json!({ "event": "PostToolUseFailure" }),
    );
    assert!(s.mark(&repo, "d.md").exists());
    assert!(!s.records().join("toolu_9").exists());
}

#[test]
fn a_call_that_only_reads_or_changes_nothing_marks_nothing() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with(root.path(), "r", &["a.md", "b.md"]);
    let s = Session::new(&repo, "reads");
    for (command, id) in [
        ("cat a.md", "toolu_10"),
        ("git diff HEAD -- a.md", "toolu_11"),
        ("grep one a.md b.md 2>/dev/null", "toolu_12"),
    ] {
        let pre = s.input(
            "PreToolUse",
            "Bash",
            json!({ "command": command }),
            json!({ "tool_use_id": id }),
        );
        assert!(yhooky::builtin::stage_own_edit::run(&pre).is_empty());
        assert!(!s.records().join(id).exists(), "{command}");
    }
    assert!(!s.records().exists());
    // A command that names a file and does not change it.
    s.bash(
        "sed-keep-eol 's/zzz/y/' a.md",
        "toolu_13",
        || {},
        json!({ "duration_ms": 5 }),
    );
    assert!(!s.mark(&repo, "a.md").exists());
    // Without an id nothing is kept.
    let pre = s.input(
        "PreToolUse",
        "Bash",
        json!({ "command": "cp x a.md" }),
        json!({}),
    );
    assert!(yhooky::builtin::stage_own_edit::run(&pre).is_empty());
    assert_eq!(
        std::fs::read_dir(s.records()).unwrap().count(),
        0,
        "nothing is kept"
    );
}

#[test]
fn the_same_path_in_another_repository_is_not_the_same_file() {
    let root = tempfile::tempdir().unwrap();
    let one = repo_with(root.path(), "one", &["a.md"]);
    let two = repo_with(root.path(), "two", &["a.md"]);
    let s = Session::new(&one, "two-repos");
    s.bash(
        "cp x a.md",
        "toolu_14",
        || write(&one, "a.md", "two\n"),
        json!({ "duration_ms": 5 }),
    );
    assert!(s.add("a.md").is_empty());
    assert_ne!(s.mark(&one, "a.md"), s.mark(&two, "a.md"));
    // The file of the same path in the other repository changes (another
    // session's work): the mark of the first does not vouch for it.
    write(&two, "a.md", "other\n");
    let in_two = Session::new(&two, "two-repos");
    let stopped = in_two.add("a.md");
    assert_eq!(stopped.len(), 1);
    assert!(matches!(stopped[0].kind, Kind::Deny));
    assert!(
        in_two.edit("PreToolUse", "a.md").len() == 1,
        "nor for an Edit"
    );
}

#[test]
fn only_the_first_twenty_files_are_looked_at() {
    let root = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..22).map(|n| format!("f{n:02}.md")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let repo = repo_with(root.path(), "r", &refs);
    let s = Session::new(&repo, "cap");
    s.bash(
        &format!("cp x {}", names.join(" ")),
        "toolu_15",
        || {
            for name in &names {
                write(&repo, name, "two\n");
            }
        },
        json!({ "duration_ms": 5 }),
    );
    assert!(s.mark(&repo, "f19.md").exists());
    assert!(!s.mark(&repo, "f20.md").exists());
}

/// Runs `command` as a Bash call that writes `two` to `files`, and gives
/// which of them got a mark.
fn marked(s: &Session, id: &str, command: &str, files: &[&str]) -> Vec<bool> {
    for file in files {
        git(&s.repo, &["checkout", "-q", "--", file]);
        let _ = std::fs::remove_file(s.mark(&s.repo, file));
    }
    s.bash(
        command,
        id,
        || {
            for file in files {
                write(&s.repo, file, "two\n");
            }
        },
        json!({ "duration_ms": 5 }),
    );
    files
        .iter()
        .map(|file| s.mark(&s.repo, file).exists())
        .collect()
}

fn repo_with_folders(root: &Path, files: &[&str]) -> PathBuf {
    for file in files {
        std::fs::create_dir_all(root.join("r").join(file).parent().unwrap()).unwrap();
    }
    repo_with(root, "r", files)
}

#[test]
fn files_a_script_names_are_looked_at() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_folders(root.path(), &["a.md", "docs/plan.md", "b.md"]);
    let out = root.path().join("scripts");
    std::fs::create_dir_all(&out).unwrap();
    write(&out, "fix.py", "open('docs/plan.md', 'w')\n");
    write(&out, "fix.sh", "echo two > docs/plan.md\n");
    write(
        &out,
        "dir.py",
        "D = 'docs'\nopen(D + '/plan.md', 'w')\nopen(f'{D}/plan.md')\n",
    );
    write(
        &out,
        "chdir.js",
        "process.chdir(\"docs\"); fs.writeFileSync(\"plan.md\", x)\n",
    );
    write(&out, "slash.py", "D = 'docs/'\nopen(D + 'plan.md', 'w')\n");
    write(
        &out,
        "given.py",
        "root = Path(sys.argv[1])\npatch(root / 'plan.md')\n",
    );
    let out = out.to_string_lossy().replace('\\', "/");
    let s = Session::new(&repo, "scripts");
    for (n, command) in [
        format!("python {out}/fix.py"),
        format!("python -E -B -X utf8 {out}/fix.py"),
        format!("node {out}/chdir.js"),
        format!("bash -x {out}/fix.sh"),
        format!("{out}/fix.sh"),
        format!("python {out}/dir.py"),
        format!("python {out}/slash.py"),
        format!("python {out}/given.py docs"),
        format!("K=docs; python -B {out}/given.py \"$K\""),
        format!("F='a.md docs'; python {out}/given.py $F"),
        format!("S={out}; python \"$S/fix.py\""),
        "D=docs; sed-keep-eol 's/one/two/' $D/plan.md".to_string(),
        "python - <<'EOF'\nopen('docs/plan.md', 'w')\nEOF".to_string(),
        "python -c \"open('docs/plan.md', 'w')\"".to_string(),
        "cat > new.py <<'EOF'\nopen('docs/plan.md', 'w')\nEOF\npython new.py".to_string(),
        "cat <<'EOF' | python\nopen('docs/plan.md', 'w')\nEOF".to_string(),
        // Named from the top of the repository, run from a folder of it.
        format!("cd docs && python {out}/fix.py"),
    ]
    .iter()
    .enumerate()
    {
        let found = marked(
            &s,
            &format!("toolu_s{n}"),
            command,
            &["docs/plan.md", "b.md"],
        );
        assert_eq!(found, [true, false], "{command}");
    }
}

#[test]
fn a_script_does_not_make_others_changes_own() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_with_folders(root.path(), &["docs/plan.md", "a.md"]);
    write(root.path(), "fix.py", "open('docs/plan.md', 'w')\n");
    let script = root
        .path()
        .join("fix.py")
        .to_string_lossy()
        .replace('\\', "/");
    let s = Session::new(&repo, "script-not-own");
    // Dirty before the script ran.
    write(&repo, "docs/plan.md", "other\n");
    s.bash(
        &format!("python {script}"),
        "toolu_n1",
        || write(&repo, "docs/plan.md", "two\n"),
        json!({ "duration_ms": 5 }),
    );
    assert!(!s.mark(&repo, "docs/plan.md").exists());
    assert_eq!(s.add("docs/plan.md").len(), 1);
    // Named, not changed.
    git(&repo, &["checkout", "-q", "--", "docs/plan.md"]);
    s.bash(
        &format!("python {script}"),
        "toolu_n2",
        || {},
        json!({ "duration_ms": 5 }),
    );
    assert!(!s.mark(&repo, "docs/plan.md").exists());
    // Text that no interpreter runs, and a name the command cannot fill in.
    for (n, command) in [
        "cat > notes.py <<'EOF'\nopen('docs/plan.md', 'w')\nEOF\npython --version x",
        "git commit -q -F - <<'EOF'\nchange 'docs/plan.md'\nEOF\npython x.py",
        "(D=docs); cp x $D/plan.md",
        "if t; then D=docs; fi; cp x $D/plan.md",
        "python -m tool",
    ]
    .iter()
    .enumerate()
    {
        let found = marked(&s, &format!("toolu_m{n}"), command, &["docs/plan.md"]);
        assert_eq!(found, [false], "{command}");
    }
}

#[test]
fn files_the_command_names_come_before_those_of_a_script() {
    let root = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..22).map(|n| format!("f{n:02}.md")).collect();
    let mut refs: Vec<&str> = names.iter().map(String::as_str).collect();
    refs.push("z.md");
    let repo = repo_with(root.path(), "r", &refs);
    let s = Session::new(&repo, "order");
    let list: String = names.iter().map(|name| format!("'{name}'\n")).collect();
    let command = format!("python - <<'EOF'\n{list}EOF\ncp x z.md");
    let found = marked(&s, "toolu_o", &command, &["z.md", "f18.md", "f19.md"]);
    assert_eq!(found, [true, true, false]);
}
