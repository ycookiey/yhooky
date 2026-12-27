//! `git commit -- <path>` is let through only for files that are surely
//! this session's own (or as in HEAD, or new).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use yhooky::builtin::commit_pathspec;
use yhooky::builtin::stage_own_edit::mark_key;
use yhooky::input::Input;
use yhooky::output::{Finding, Kind};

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

struct Setup {
    repo: PathBuf,
    cwd: String,
    session: String,
}

impl Setup {
    fn input(&self, tool: &str, command: &str) -> Input {
        let raw = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool,
            "session_id": self.session,
            "cwd": self.cwd,
            "tool_input": { "command": command },
        });
        Input::parse(&raw.to_string()).unwrap()
    }

    fn commit(&self, command: &str) -> Vec<Finding> {
        commit_pathspec::run(&self.input("Bash", command))
    }

    /// The own mark of `file`, as an Edit's PostToolUse leaves it.
    fn mark_as_edited(&self, file: &str, text: &str) {
        let key = mark_key(&top_of(&self.repo), file);
        let mark = std::env::temp_dir()
            .join("claude-stage-own-edit-reminder")
            .join(&self.session)
            .join(key);
        std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
        std::fs::write(mark, sha1_smol::Sha1::from(text).digest().to_string()).unwrap();
    }
}

/// A file whose name holds `[` (`app/[id]/page.tsx`) is that file, and what
/// else git takes the name for as a pattern is judged with it.
#[test]
fn a_file_named_with_brackets_is_a_file() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("r");
    let files = ["app/[id]/page.tsx", "lib/[id]/page.tsx", "lib/i/page.tsx"];
    for file in files {
        std::fs::create_dir_all(repo.join(file).parent().unwrap()).unwrap();
        std::fs::write(repo.join(file), "one\n").unwrap();
    }
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let s = Setup {
        cwd: repo.to_string_lossy().replace('\\', "/"),
        repo: repo.clone(),
        session: format!("brackets-{}", common::run_id()),
    };
    let add = |command: &str| yhooky::builtin::git_add_own::run(&s.input("Bash", command));
    // As in HEAD.
    let app = "git commit -m x -- 'app/[id]/page.tsx'";
    assert!(s.commit(app).is_empty());
    assert!(
        s.commit("cd app && git commit -m x -- '[id]/page.tsx'")
            .is_empty()
    );
    assert!(add("git add 'app/[id]/page.tsx'").is_empty());
    // It commits lib/i/page.tsx as well, which here holds changes.
    let lib = "git commit -m x -- 'lib/[id]/page.tsx'";
    assert!(s.commit(lib).is_empty());
    std::fs::write(repo.join("lib/i/page.tsx"), "two\n").unwrap();
    let lib = s.commit(lib);
    assert_eq!(lib.len(), 1);
    assert!(matches!(lib[0].kind, Kind::Deny));
    // With changes this session is not known to have made.
    std::fs::write(repo.join(files[0]), "two\n").unwrap();
    assert!(matches!(s.commit(app)[0].kind, Kind::Deny));
    let found = add("git add 'app/[id]/page.tsx'");
    assert_eq!(found.len(), 1);
    assert!(matches!(found[0].kind, Kind::Deny));
    // A name that is no file is a pattern.
    assert!(add("git add 'app/[ij]*/page.tsx' 'app/[i]d/page.tsx'").is_empty());
}

#[test]
fn lets_through_only_files_that_are_surely_the_sessions_own() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("r");
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    git(&repo, &["init", "-q"]);
    for file in ["head.md", "other.md", "own.md", "begun.md", "sub/in.md"] {
        std::fs::write(repo.join(file), "one\n").unwrap();
    }
    git(
        &repo,
        &[
            "add",
            "head.md",
            "other.md",
            "own.md",
            "begun.md",
            "sub/in.md",
        ],
    );
    git(&repo, &["commit", "-q", "-m", "first"]);
    for file in ["other.md", "own.md", "begun.md"] {
        std::fs::write(repo.join(file), "two\n").unwrap();
    }
    std::fs::write(repo.join("new.md"), "new\n").unwrap();
    let s = Setup {
        cwd: repo.to_string_lossy().replace('\\', "/"),
        repo: repo.clone(),
        session: format!("commit-{}", common::run_id()),
    };
    s.mark_as_edited("own.md", "two\n");
    s.mark_as_edited("begun.md", "two\n");
    let store = repo.join(".git").join("stage-own-edit");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(
        store.join(sha1_smol::Sha1::from("begun.md").digest().to_string()),
        "two\n",
    )
    .unwrap();

    // Let through.
    for command in [
        "git commit -m x -- head.md",
        "git commit -m x -- own.md",
        "git commit -m x -- own.md head.md",
        "git commit -m x -- new.md",
        "git commit -m x -- sub/in.md",
        "cd sub && git commit -m x -- in.md",
        "git -C sub commit -m x -- in.md",
        "git commit -m x -- sub",
        "git commit -m x",
        "git commit -m 'x -- other.md'",
        "git log -- other.md",
        "echo git commit -- other.md",
    ]
    .iter()
    {
        assert!(s.commit(command).is_empty(), "{command}");
    }

    // Stopped the first time, a note after.
    for (n, command) in [
        "git commit -m x -- other.md",
        "git commit -m x -- own.md other.md",
        "git commit -m x -- begun.md",
        "git commit -m x -- '*.md'",
        "git commit -m x -- missing.md",
        "git commit -m x -- .",
        "git commit -m x -- :(glob)*.md",
    ]
    .iter()
    .enumerate()
    {
        let first = s.commit(command);
        assert_eq!(first.len(), 1, "{n} {command}");
        assert!(matches!(first[0].kind, Kind::Deny), "{command}");
        assert!(
            first[0].message.contains("一度だけブロックした"),
            "{command}"
        );
        let again = s.commit(command);
        assert_eq!(again.len(), 1, "{command}");
        assert!(matches!(again[0].kind, Kind::Context), "{command}");
    }
    // Another session is stopped for the same command.
    let other = Setup {
        session: format!("commit-other-{}", common::run_id()),
        cwd: s.cwd.clone(),
        repo: repo.clone(),
    };
    let stopped = other.commit("git commit -m x -- other.md");
    assert!(matches!(stopped[0].kind, Kind::Deny));
    // A file as this session's last edit left it, then changed again.
    assert!(other.commit("git commit -m x -- own.md").len() == 1);
    other.mark_as_edited("own.md", "two\n");
    assert!(other.commit("git commit -m x -- own.md").is_empty());
    std::fs::write(repo.join("own.md"), "two\nmore\n").unwrap();
    let changed = Setup {
        session: format!("commit-changed-{}", common::run_id()),
        cwd: s.cwd.clone(),
        repo: repo.clone(),
    };
    changed.mark_as_edited("own.md", "two\n");
    assert_eq!(changed.commit("git commit -m x -- own.md").len(), 1);

    // PowerShell is read as well.
    let found = commit_pathspec::run(&s.input("PowerShell", "git commit -m x -- own.md"));
    assert!(matches!(found[0].kind, Kind::Deny), "{found:?}");
}

/// A repository with `files` committed, and a session in it.
fn setup(root: &Path, name: &str, files: &[&str]) -> Setup {
    let repo = root.join("r");
    for file in files {
        std::fs::create_dir_all(repo.join(file).parent().unwrap()).unwrap();
        std::fs::write(repo.join(file), "one\n").unwrap();
    }
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    Setup {
        cwd: repo.to_string_lossy().replace('\\', "/"),
        repo: repo.clone(),
        session: format!("{name}-{}", common::run_id()),
    }
}

#[test]
fn a_variable_the_command_sets_is_filled_in() {
    let root = tempfile::tempdir().unwrap();
    let s = setup(
        root.path(),
        "vars",
        &["docs/own.md", "docs/other.md", "a.md"],
    );
    std::fs::write(s.repo.join("docs/own.md"), "two\n").unwrap();
    std::fs::write(s.repo.join("docs/other.md"), "two\n").unwrap();
    s.mark_as_edited("docs/own.md", "two\n");
    let top = s.cwd.clone();
    for command in [
        "P=docs; git commit -m x -- $P/own.md".to_string(),
        "P=\"docs\"; git commit -m x -- \"${P}/own.md\"".to_string(),
        "P='docs'\nR=$P/own.md\ngit commit -m x -- $R".to_string(),
        format!("R='{top}'; git -C \"$R\" commit -m x -- docs/own.md"),
        format!("R='{top}' && cd $R && git commit -m x -- docs/own.md"),
    ] {
        assert!(s.commit(&command).is_empty(), "{command}");
    }
    for command in [
        "P=docs; git commit -m x -- $P/other.md".to_string(),
        "git commit -m x -- $P/own.md".to_string(),
        "(P=docs); git commit -m x -- $P/own.md".to_string(),
        "if true; then P=docs; fi; git commit -m x -- $P/own.md".to_string(),
        "false || P=docs; git commit -m x -- $P/own.md".to_string(),
        "P=docs; git commit -m x -- '$P/own.md'".to_string(),
        "P=$(echo docs); git commit -m x -- $P/own.md".to_string(),
        // Files as in HEAD, were the folder the one the hook runs in.
        "git -C \"$R\" commit -m x -- a.md".to_string(),
        "cd $R && git commit -m x -- a.md".to_string(),
        "R=$(pwd); cd \"$R\"; git commit -m x -- a.md".to_string(),
    ] {
        let found = s.commit(&command);
        assert_eq!(found.len(), 1, "{command}");
        assert!(matches!(found[0].kind, Kind::Deny), "{command}");
    }
}

#[test]
fn a_folder_or_a_glob_is_judged_by_the_files_that_differ() {
    let root = tempfile::tempdir().unwrap();
    let s = setup(
        root.path(),
        "folders",
        &[
            "own/a.md",
            "own/deep/b.md",
            "mixed/a.md",
            "mixed/deep/other.md",
            "sob/other.md",
            "sab.md",
            "gone/a.md",
            "kept/a.md",
        ],
    );
    let write = |file: &str, text: &str| std::fs::write(s.repo.join(file), text).unwrap();
    for file in [
        "own/a.md",
        "own/deep/b.md",
        "mixed/a.md",
        "mixed/deep/other.md",
        "sob/other.md",
        "gone/a.md",
    ] {
        write(file, "two\n");
    }
    for file in ["own/a.md", "own/deep/b.md", "mixed/a.md", "gone/a.md"] {
        s.mark_as_edited(file, "two\n");
    }
    write("own/new.md", "new\n");
    std::fs::remove_file(s.repo.join("gone/a.md")).unwrap();
    // Still on disk, taken out of the index by another session.
    git(&s.repo, &["rm", "-q", "--cached", "kept/a.md"]);
    for command in [
        "git commit -m x -- own",
        "git commit -m x -- own/",
        "git commit -m x -- 'own/*.md'",
        "git commit -m x -- own/*.md",
        "git commit -m x -- ow?",
        "cd own && git commit -m x -- .",
        "cd own && git commit -m x -- '*.md'",
        "git -C own commit -m x -- deep",
        "git commit -m x -- own mixed/a.md",
        "P=ow; git commit -m x -- \"$P\"n",
    ] {
        assert!(s.commit(command).is_empty(), "{command}");
    }
    for command in [
        "git commit -m x -- mixed",
        "git commit -m x -- 'mixed/*.md'",
        "git commit -m x -- .",
        "git commit -m x -- own mixed",
        // To bash `s?b` is the folder `sob`, to git the file `sab.md` is no
        // match either.
        "git commit -m x -- s?b",
        "git commit -m x -- gone",
        "git commit -m x -- kept",
        "git commit -m x -- own/{a,deep}",
        "git commit -m x -- ':!mixed'",
        "git commit -m x -- missing",
        "git commit -m x -- ../outside/*",
        "cd own && git commit -m x -- ../mixed",
    ] {
        let found = s.commit(command);
        assert_eq!(found.len(), 1, "{command}");
        assert!(matches!(found[0].kind, Kind::Deny), "{command}");
    }
    // The folder committed from cannot be known.
    for command in [
        "cd own && git commit -m x -- .",
        "git -C own commit -m x -- .",
    ] {
        assert!(s.commit(command).is_empty(), "{command}");
    }
    for command in [
        "cd own && cd \"$(git rev-parse --show-toplevel)\" && git commit -m x -- .",
        "cd own && git -C \"$(git rev-parse --show-toplevel)\" commit -m x -- .",
        "cd own && cd `git rev-parse --show-toplevel` && git commit -m x -- .",
        "cd own; cd -; git commit -m x -- .",
        "cd own; cd; git commit -m x -- .",
        "cd own; popd +1; git commit -m x -- .",
    ] {
        let found = s.commit(command);
        assert_eq!(found.len(), 1, "{command}");
        assert!(matches!(found[0].kind, Kind::Deny), "{command}");
    }
    // PowerShell, which fills no variable in.
    let shell = |command: &str| commit_pathspec::run(&s.input("PowerShell", command));
    assert!(shell("git commit -m x -- own").is_empty());
    assert!(shell("cd $R; git commit -m x -- own/a.md").is_empty());
    for command in [
        "cd $R; git commit -m x -- own",
        "git -C $R commit -m x -- 'own/*.md'",
    ] {
        let found = shell(command);
        assert_eq!(found.len(), 1, "{command}");
        assert!(matches!(found[0].kind, Kind::Deny), "{command}");
    }
    // A copy kept by `begin` stops the folder too.
    let store = s.repo.join(".git").join("stage-own-edit");
    std::fs::create_dir_all(&store).unwrap();
    let hash = sha1_smol::Sha1::from("own/a.md").digest().to_string();
    std::fs::write(store.join(hash), "two\n").unwrap();
    assert_eq!(s.commit("git commit -m y -- own").len(), 1);
}

#[test]
fn new_files_the_command_adds_first_are_not_taken_by_a_folder() {
    let root = tempfile::tempdir().unwrap();
    let s = setup(root.path(), "added", &["tool/a.py", "tool/b.py"]);
    let write = |file: &str, text: &str| {
        std::fs::create_dir_all(s.repo.join(file).parent().unwrap()).unwrap();
        std::fs::write(s.repo.join(file), text).unwrap();
    };
    write("tool/a.py", "two\n");
    s.mark_as_edited("tool/a.py", "two\n");
    write("tool/mine.py", "new\n");
    let commit = |add: &str| format!("{add}git commit -q -m x -- tool");
    for add in [
        "",
        "git add tool/mine.py; ",
        "git add -N tool/mine.py && git status --short; ",
        "git add -u; ",
        "git add -u tool && ",
    ] {
        assert!(s.commit(&commit(add)).is_empty(), "{add}");
    }
    // Another session's reports, not tracked yet.
    write("tool/runs/1/report.md", "new\n");
    // Not added: the commit leaves them.
    for add in ["", "git add tool/mine.py; "] {
        assert!(s.commit(&commit(add)).is_empty(), "{add}");
    }
    for add in [
        "git add tool; ",
        "git add -N tool/{a,b}.py tool/runs/1 && ",
        "git add -A && ",
        "git add . && ",
        "git add 'tool/*.py' tool/runs && ",
        "git ls-files -o | xargs git add; ",
        "cd tool && git add runs && cd .. && ",
        "if git add runs; then :; fi; ",
    ] {
        let command = commit(add);
        let found = s.commit(&command);
        assert_eq!(found.len(), 1, "{command}");
        assert!(matches!(found[0].kind, Kind::Deny), "{command}");
    }
    // What else git may change before the commit is not seen by the hook.
    std::fs::remove_dir_all(s.repo.join("tool/runs")).unwrap();
    for before in [
        "git status --short; ",
        "git diff --stat && ",
        "git -C tool log -1; ",
        "git remote add origin x; ",
        "grep git tool/a.py; ",
    ] {
        assert!(s.commit(&commit(before)).is_empty(), "{before}");
    }
    for before in [
        "git stash pop && ",
        "git apply --index p.patch; ",
        "git checkout other -- tool; ",
        "git update-index --add tool/mine.py && ",
        "git -C . merge --no-commit other; ",
    ] {
        let command = commit(before);
        let found = s.commit(&command);
        assert_eq!(found.len(), 1, "{command}");
        assert!(matches!(found[0].kind, Kind::Deny), "{command}");
    }
    // A file named one by one is judged as before.
    assert!(
        s.commit("git stash pop; git commit -m x -- tool/b.py")
            .is_empty()
    );
    // An ignored file comes in with `-f` alone.
    std::fs::remove_file(s.repo.join("tool/mine.py")).unwrap();
    write("tool/x.log", "new\n");
    write(".git/info/exclude", "*.log\n");
    assert!(s.commit(&commit("git add tool; ")).is_empty());
    assert_eq!(s.commit(&commit("git add -f tool; ")).len(), 1);
}

/// New files named through a variable, with a tracked one, in one command.
#[test]
fn new_files_and_own_files_named_through_a_variable_pass() {
    let root = tempfile::tempdir().unwrap();
    let s = setup(root.path(), "new-with-var", &["own.py", "other.py"]);
    std::fs::create_dir_all(s.repo.join("tests")).unwrap();
    for file in ["own.py", "other.py"] {
        std::fs::write(s.repo.join(file), "two\n").unwrap();
    }
    for file in ["a.py", "tests/b.py"] {
        std::fs::write(s.repo.join(file), "new\n").unwrap();
    }
    s.mark_as_edited("own.py", "two\n");
    let command = |set: &str, file: &str| {
        format!("{set} && git add -N $N && git commit -q -m x -- $N {file}")
    };
    let both = "N=\"a.py tests/b.py\"";
    assert!(s.commit(&command(both, "own.py")).is_empty());
    for command in [
        command(both, "other.py"),
        command("N=\"a.py other.py\"", "own.py"),
        command("(N=\"a.py tests/b.py\")", "own.py"),
        command("if true; then N=\"a.py tests/b.py\"; fi", "own.py"),
    ] {
        let found = s.commit(&command);
        assert_eq!(found.len(), 1, "{command}");
        assert!(matches!(found[0].kind, Kind::Deny), "{command}");
    }
}
