//! Runs every case file in tests/rules/tests against the built-in checks.
//! One test, so the cases' environment variables are set one file at a
//! time.

mod common;

use std::path::Path;

#[test]
fn builtin_cases() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("rules")
        .join("tests");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let mut failed = 0;
    for file in files {
        println!("== {}", file.display());
        failed += yhooky::cases::run(&file).unwrap_or_else(|why| panic!("{why}"));
    }
    assert_eq!(failed, 0, "{failed} case(s) failed");
}

#[test]
fn language_check_lists_the_turns() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t.jsonl");
    std::fs::write(
        &file,
        r#"{"type":"user","message":{"content":"次の作業へ"}}
{"type":"assistant","message":{"content":[{"type":"text","text":"Checking the files first, then the tests."}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}
{"type":"assistant","message":{"content":[{"type":"text","text":"Step two is committed. Next I will write the admin login screen and its list."}]}}
"#,
    )
    .unwrap();
    assert_eq!(
        yhooky::builtin::language::check(&file),
        vec![
            "turn 2: Step two is committed. Next I will write the admin login screen and its list."
        ]
    );
}

#[test]
fn stage_own_edit_stops_the_first_edit_of_a_changed_file() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    for file in ["sub/dirty.md", "clean.md", "begun.md", "stale.md"] {
        std::fs::write(repo.join(file), "one\n").unwrap();
    }
    git(&["add", "sub/dirty.md", "clean.md", "begun.md", "stale.md"]);
    git(&["commit", "-q", "-m", "x"]);
    std::fs::write(repo.join("sub/dirty.md"), "two\n").unwrap();
    std::fs::write(repo.join("begun.md"), "two\n").unwrap();
    std::fs::write(repo.join("stale.md"), "two\n").unwrap();
    std::fs::write(repo.join("untracked.md"), "one\n").unwrap();
    let store = repo.join(".git").join("stage-own-edit");
    std::fs::create_dir_all(&store).unwrap();
    let copy = |path: &str| store.join(sha1_smol::Sha1::from(path).digest().to_string());
    // A copy kept by `git stage-own-edit begin begun.md` just now.
    std::fs::write(copy("begun.md"), "two\n").unwrap();
    // A copy left by an earlier `begin` whose `stage` never ran, from
    // before the changes now in the file.
    std::fs::write(copy("stale.md"), "one\n").unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("tmp"), "x").unwrap();

    let run = |path: std::path::PathBuf, session: &str| {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "session_id": format!("{session}-{}", common::run_id()),
            "tool_input": { "file_path": path.to_string_lossy() },
        });
        let input = yhooky::input::Input::parse(&raw.to_string()).unwrap();
        yhooky::builtin::stage_own_edit::run(&input)
    };
    let first = run(repo.join("sub/dirty.md"), "s1");
    assert_eq!(first.len(), 1, "dirty tracked file");
    assert!(first[0].message.starts_with("sub/dirty.md には"));
    assert!(
        matches!(first[0].kind, yhooky::output::Kind::Deny),
        "stopped, not only noted"
    );
    assert!(
        run(repo.join("sub/dirty.md"), "s1").is_empty(),
        "same session again"
    );
    assert_eq!(
        run(repo.join("sub/dirty.md"), "s2").len(),
        1,
        "other session"
    );
    assert!(
        run(repo.join("clean.md"), "s1").is_empty(),
        "clean tracked file"
    );
    // s1's edit changes clean.md: its next edit is its own second edit.
    std::fs::write(repo.join("clean.md"), "two\n").unwrap();
    assert!(
        run(repo.join("clean.md"), "s1").is_empty(),
        "a file this session changed itself"
    );
    assert_eq!(
        run(repo.join("clean.md"), "s3").len(),
        1,
        "the same file for a session that never saw it clean"
    );
    assert!(
        run(repo.join("untracked.md"), "s1").is_empty(),
        "untracked file"
    );
    assert!(run(repo.join("new.md"), "s1").is_empty(), "new file");
    assert!(
        run(repo.join("begun.md"), "s1").is_empty(),
        "copy already kept"
    );
    // s1's edit changes begun.md away from the copy.
    std::fs::write(repo.join("begun.md"), "three\n").unwrap();
    assert!(
        run(repo.join("begun.md"), "s1").is_empty(),
        "the next edit after the one the copy let through"
    );
    let other = run(repo.join("begun.md"), "s2");
    assert_eq!(other.len(), 1, "another session after the begun edit");
    let stale = run(repo.join("stale.md"), "s1");
    assert_eq!(stale.len(), 1, "a copy that no longer matches the file");
    assert!(
        stale[0]
            .message
            .contains("store にあるコピーは現在の file と異なる"),
        "says the copy is stale: {}",
        stale[0].message
    );
    assert!(
        run(repo.join("stale.md"), "s1").is_empty(),
        "same session again after the stop"
    );
    assert!(
        run(outside.path().join("tmp"), "s1").is_empty(),
        "outside a repository"
    );
}

#[test]
fn push_check_stops_the_first_push_per_session_repo_and_head() {
    use std::path::Path;
    use std::process::Command;
    let state = tempfile::tempdir().unwrap();
    // SAFETY: no other test reads this variable.
    unsafe { std::env::set_var("PUSH_CHECK_STATE_DIR", state.path()) };
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    let other = root.path().join("other");
    let plain = root.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let commit = |dir: &Path| {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["commit", "-q", "--allow-empty", "-m", "x"])
            .status()
            .unwrap()
            .success();
        assert!(ok);
    };
    for dir in [&repo, &other] {
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(dir)
                .status()
                .unwrap()
                .success()
        );
        commit(dir);
    }
    let p = |path: &Path| {
        path.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    };
    let check = |command: String, session: &str, cwd: &str| -> &'static str {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "session_id": session,
            "cwd": cwd,
            "tool_input": { "command": command },
        });
        let input = yhooky::input::Input::parse(&raw.to_string()).unwrap();
        if yhooky::builtin::push_check::run(&input).is_empty() {
            "pass"
        } else {
            "deny"
        }
    };
    let (r, o, pl, top) = (p(&repo), p(&other), p(&plain), p(root.path()));
    let cases = [
        (
            "not a push",
            format!("cd {r} && git status"),
            "s1",
            &pl,
            "pass",
        ),
        (
            "push as a word",
            format!("cd {r} && echo pushed"),
            "s1",
            &pl,
            "pass",
        ),
        (
            "first push",
            format!("cd {r} && git push origin HEAD:main"),
            "s1",
            &pl,
            "deny",
        ),
        (
            "same HEAD again",
            format!("cd {r} && git push origin HEAD:main 2>&1 | tail -1"),
            "s1",
            &pl,
            "pass",
        ),
        (
            "same HEAD with -C",
            format!("git -C {r} push"),
            "s1",
            &pl,
            "pass",
        ),
        (
            "other session",
            format!("cd {r} && git push"),
            "s2",
            &pl,
            "deny",
        ),
        ("other repo", format!("git -C {o} push"), "s1", &pl, "deny"),
        (
            "relative cd",
            "cd other && git push".to_string(),
            "s1",
            &top,
            "pass",
        ),
    ];
    for (name, command, session, cwd, want) in cases {
        assert_eq!(check(command, session, cwd), want, "{name}");
    }
    commit(&repo);
    let cases = [
        ("new HEAD", format!("cd {r} && git push"), "deny"),
        ("new HEAD again", format!("cd {r} && git push"), "pass"),
        ("no repository", format!("cd {pl} && git push"), "deny"),
        (
            "no repository again",
            format!("cd {pl} && git push"),
            "pass",
        ),
    ];
    for (name, command, want) in cases {
        assert_eq!(check(command, "s1", &pl), want, "{name}");
    }
}

#[test]
fn a_case_for_a_rule_not_there_fails() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("rules.toml"),
        r#"[[rule]]
id = "echo-note"
event = "PreToolUse"
fields = ["tool_input.command"]
all = ['^echo']
action = "context"
message = "note"
"#,
    )
    .unwrap();
    let file = dir.path().join("tests").join("x.toml");
    std::fs::write(
        &file,
        r#"[[case]]
name = "known"
rule = "echo-note"
expect = "context"
command = "echo hi"

[[case]]
name = "unknown"
rule = "no-such-rule"
expect = "quiet"
command = "echo hi"
"#,
    )
    .unwrap();
    assert_eq!(yhooky::cases::run(&file), Ok(1));
}

#[test]
fn a_case_file_beside_no_rules_is_a_problem() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    let file = dir.path().join("tests").join("x.toml");
    std::fs::write(
        &file,
        r#"[[case]]
name = "quiet"
rule = "no-such-rule"
expect = "quiet"
command = "echo hi"
"#,
    )
    .unwrap();
    let why = yhooky::cases::run(&file).unwrap_err();
    assert!(why.ends_with("no rules"), "{why}");
}

#[test]
fn a_rule_folder_that_cannot_be_read_is_a_problem_unless_missing() {
    use std::path::PathBuf;
    use yhooky::rules::Rules;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rules.toml");
    std::fs::write(&file, "").unwrap();
    let problems = |d: PathBuf| Rules::load(&[d]).problems.len();
    assert_eq!(problems(dir.path().to_path_buf()), 0, "a folder");
    assert_eq!(problems(dir.path().join("none")), 0, "a missing folder");
    assert_eq!(problems(PathBuf::new()), 1, "an empty path");
    assert_eq!(problems(file), 1, "a file");
}

#[test]
fn private_word_guard_stops_a_push_with_listed_words() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(repo.join("pushed.md"), "old Hidden-Word\n").unwrap();
    git(&["add", "pushed.md"]);
    git(&["commit", "-q", "-m", "pushed"]);
    // What a remote already has is not looked at.
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    std::fs::write(repo.join("new.md"), "clean\n").unwrap();
    git(&["add", "new.md"]);
    git(&["commit", "-q", "-m", "clean"]);

    let list = dir.path().join("words.toml");
    // SAFETY: only this test reads the variables.
    unsafe {
        std::env::set_var("PRIVATE_WORDS_FILE", &list);
        std::env::set_var("PRIVATE_WORDS_STATE_DIR", dir.path().join("state"));
    }
    let push = |command: &str| {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "cwd": repo.to_string_lossy(),
            "tool_input": { "command": command },
        });
        yhooky::builtin::private_words::run(&yhooky::input::Input::parse(&raw.to_string()).unwrap())
    };
    assert!(push("git push").is_empty(), "no list file");
    std::fs::write(&list, "words = [\"hidden-word\"]\n").unwrap();
    assert!(push("git push").is_empty(), "only in a pushed commit");

    std::fs::write(repo.join("new.md"), "clean\nnew hidden-word\n").unwrap();
    git(&["commit", "-q", "-am", "add"]);
    let found = push("git push");
    assert_eq!(found.len(), 1, "in an unpushed commit");
    assert!(matches!(found[0].kind, yhooky::output::Kind::Deny));
    assert!(
        found[0].message.contains("new.md:2"),
        "{}",
        found[0].message
    );
    assert!(found[0].message.contains("「hidden-word」"));
    assert!(
        found[0].message.contains("words.toml)がある"),
        "names the list it read: {}",
        found[0].message
    );
    assert!(push("git push").is_empty(), "the same push sent again");
    assert!(push("git status").is_empty(), "not a push");
    std::fs::write(
        repo.join("new.md"),
        "clean\nnew hidden-word\nmore hidden-word\n",
    )
    .unwrap();
    git(&["commit", "-q", "-am", "more"]);
    assert_eq!(push("git push").len(), 1, "a new place found");

    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/someone/personal.git",
    ]);
    std::fs::write(
        &list,
        "words = [\"hidden-word\"]\nskip_repos = [\"Someone/Personal\"]\n",
    )
    .unwrap();
    assert!(push("git push").is_empty(), "a repository listed to skip");

    // The repository's own name is listed but not looked for inside it.
    std::fs::write(repo.join("new.md"), "clean\npersonal notes\n").unwrap();
    git(&["commit", "-q", "-am", "name"]);
    std::fs::write(&list, "words = [\"personal\"]\n").unwrap();
    assert!(push("git push").is_empty(), "its own name");
    std::fs::write(&list, "words = [\"notes\"]\n").unwrap();
    assert_eq!(push("git push").len(), 1, "another listed word");
}

/// The top of the repository at `repo`, as git prints it.
fn top_of(repo: &Path) -> std::path::PathBuf {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .unwrap();
    std::path::PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
}

#[test]
fn git_add_own_check_stops_adding_a_file_with_changes_not_known_as_own() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    for file in ["sub/dirty.md", "clean.md", "begun.md", "mine.md"] {
        std::fs::write(repo.join(file), "one\n").unwrap();
    }
    git(&["add", "sub/dirty.md", "clean.md", "begun.md", "mine.md"]);
    git(&["commit", "-q", "-m", "x"]);
    for file in ["sub/dirty.md", "begun.md", "mine.md"] {
        std::fs::write(repo.join(file), "two\n").unwrap();
    }
    std::fs::write(repo.join("untracked.md"), "one\n").unwrap();
    let hash = |path: &str| sha1_smol::Sha1::from(path).digest().to_string();
    let store = repo.join(".git").join("stage-own-edit");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join(hash("begun.md")), "two\n").unwrap();
    let repo_dir = repo.to_string_lossy().replace('\\', "/");

    let run = |command: &str, cwd: &str, session: &str| {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "session_id": format!("{session}-{}", common::run_id()),
            "cwd": cwd,
            "tool_input": { "command": command },
        });
        let input = yhooky::input::Input::parse(&raw.to_string()).unwrap();
        yhooky::builtin::git_add_own::run(&input)
    };
    // Session add1 made the first change to mine.md with Edit, and it is as
    // that edit left it (stage-own-edit-reminder's mark, with its hash).
    let own = std::env::temp_dir()
        .join("claude-stage-own-edit-reminder")
        .join(format!("add1-{}", common::run_id()))
        .join(yhooky::builtin::stage_own_edit::mark_key(
            &top_of(repo),
            "mine.md",
        ));
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, hash("two\n")).unwrap();
    assert!(
        run("git add mine.md", &repo_dir, "add1").is_empty(),
        "a file this session changed first with Edit"
    );
    let first = run("git add sub/dirty.md clean.md", &repo_dir, "add1");
    assert_eq!(first.len(), 1, "a changed file not known as own");
    assert!(
        first[0]
            .message
            .starts_with("sub/dirty.md は HEAD との差分があり")
    );
    assert!(matches!(first[0].kind, yhooky::output::Kind::Deny));
    assert!(
        run("git add sub/dirty.md", &repo_dir, "add1").is_empty(),
        "same session again"
    );
    assert_eq!(
        run("git add sub/dirty.md", &repo_dir, "add2").len(),
        1,
        "other session"
    );
    let kept = run("git add begun.md", &repo_dir, "add1");
    assert_eq!(kept.len(), 1, "a file with a begin copy");
    assert!(kept[0].message.contains("git stage-own-edit stage"));
    assert_eq!(
        run("git add begun.md", &repo_dir, "add1").len(),
        1,
        "a begin copy stops every time"
    );
    assert!(
        run("git add clean.md untracked.md new.md", &repo_dir, "add3").is_empty(),
        "as in HEAD, untracked or missing"
    );
    assert!(
        run("git add -A . sub", &repo_dir, "add3").is_empty(),
        "options, folders and globs are left out"
    );
    assert!(
        run("git commit -m 'git add sub/dirty.md'", &repo_dir, "add3").is_empty(),
        "words inside quotes"
    );
    // The folder: a cd before the part, or git -C in it.
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = elsewhere.path().to_string_lossy().replace('\\', "/");
    assert_eq!(
        run(
            &format!("cd {repo_dir} && git add sub/dirty.md"),
            &elsewhere,
            "add4"
        )
        .len(),
        1,
        "after cd"
    );
    assert_eq!(
        run(
            &format!("git -C {repo_dir}/sub add dirty.md"),
            &elsewhere,
            "add5"
        )
        .len(),
        1,
        "with git -C"
    );
    assert!(
        run("git add sub/dirty.md", &elsewhere, "add6").is_empty(),
        "the path from another folder names no file"
    );
}

#[test]
fn git_add_own_check_trusts_a_mark_only_while_the_file_is_as_last_edited() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    let files = [
        "edited.md",
        "shell.md",
        "old.md",
        "multi.md",
        "later.md",
        "stopped.md",
        "kept.md",
    ];
    for file in files {
        std::fs::write(repo.join(file), "one\n").unwrap();
    }
    git(&[&["add"][..], &files[..]].concat());
    git(&["commit", "-q", "-m", "x"]);
    let repo_dir = repo.to_string_lossy().replace('\\', "/");
    let session = |name: &str| format!("{name}-{}", common::run_id());
    let hash = |text: &str| sha1_smol::Sha1::from(text).digest().to_string();
    let mark = |name: &str, file: &str| {
        std::env::temp_dir()
            .join("claude-stage-own-edit-reminder")
            .join(session(name))
            .join(yhooky::builtin::stage_own_edit::mark_key(
                &top_of(repo),
                file,
            ))
    };
    let edit = |event: &str, tool: &str, file: &str, name: &str| {
        let raw = serde_json::json!({
            "hook_event_name": event,
            "tool_name": tool,
            "session_id": session(name),
            "tool_input": { "file_path": repo.join(file).to_string_lossy() },
        });
        let input = yhooky::input::Input::parse(&raw.to_string()).unwrap();
        yhooky::builtin::stage_own_edit::run(&input)
    };
    let add = |file: &str, name: &str| {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "session_id": session(name),
            "cwd": repo_dir,
            "tool_input": { "command": format!("git add {file}") },
        });
        let input = yhooky::input::Input::parse(&raw.to_string()).unwrap();
        yhooky::builtin::git_add_own::run(&input)
    };

    // Session own1 edits edited.md while it is as in HEAD: the mark is
    // written before the edit, and the hash after it.
    assert!(edit("PreToolUse", "Edit", "edited.md", "own1").is_empty());
    assert_eq!(
        std::fs::read_to_string(mark("own1", "edited.md")).unwrap(),
        ""
    );
    std::fs::write(repo.join("edited.md"), "two\n").unwrap();
    assert!(edit("PostToolUse", "Edit", "edited.md", "own1").is_empty());
    assert_eq!(
        std::fs::read_to_string(mark("own1", "edited.md")).unwrap(),
        hash("two\n")
    );
    assert!(
        add("edited.md", "own1").is_empty(),
        "as this session's last edit left it"
    );
    // A second edit records the file as it leaves it.
    assert!(edit("PreToolUse", "Edit", "edited.md", "own1").is_empty());
    std::fs::write(repo.join("edited.md"), "three\n").unwrap();
    assert!(edit("PostToolUse", "Write", "edited.md", "own1").is_empty());
    assert!(add("edited.md", "own1").is_empty(), "after a second edit");

    // MultiEdit records the hash as well.
    assert!(edit("PreToolUse", "Edit", "multi.md", "own1").is_empty());
    std::fs::write(repo.join("multi.md"), "two\n").unwrap();
    assert!(edit("PostToolUse", "MultiEdit", "multi.md", "own1").is_empty());
    assert!(add("multi.md", "own1").is_empty(), "after a MultiEdit");

    // Then the file changes another way (a script, or another session).
    assert!(edit("PreToolUse", "Edit", "shell.md", "own1").is_empty());
    std::fs::write(repo.join("shell.md"), "two\n").unwrap();
    assert!(edit("PostToolUse", "Edit", "shell.md", "own1").is_empty());
    std::fs::write(repo.join("shell.md"), "two\nother\n").unwrap();
    let stopped = add("shell.md", "own1");
    assert_eq!(stopped.len(), 1, "changed after the last edit");
    assert!(
        stopped[0]
            .message
            .starts_with("shell.md は HEAD との差分があり")
    );
    assert!(matches!(stopped[0].kind, yhooky::output::Kind::Deny));
    assert!(add("shell.md", "own1").is_empty(), "sent again");

    // Another session adds a line, then this session edits the file again:
    // that edit's hash would take the other line in, so the mark notes that
    // the file changed, and later edits do not record a hash.
    assert!(edit("PreToolUse", "Edit", "later.md", "own5").is_empty());
    std::fs::write(repo.join("later.md"), "two\n").unwrap();
    assert!(edit("PostToolUse", "Edit", "later.md", "own5").is_empty());
    std::fs::write(repo.join("later.md"), "two\nother\n").unwrap();
    assert!(edit("PreToolUse", "Edit", "later.md", "own5").is_empty());
    assert_eq!(
        std::fs::read_to_string(mark("own5", "later.md")).unwrap(),
        "changed"
    );
    std::fs::write(repo.join("later.md"), "three\nother\n").unwrap();
    assert!(edit("PostToolUse", "Edit", "later.md", "own5").is_empty());
    assert!(edit("PreToolUse", "Edit", "later.md", "own5").is_empty());
    std::fs::write(repo.join("later.md"), "four\nother\n").unwrap();
    assert!(edit("PostToolUse", "Edit", "later.md", "own5").is_empty());
    assert_eq!(
        std::fs::read_to_string(mark("own5", "later.md")).unwrap(),
        "changed"
    );
    assert_eq!(
        add("later.md", "own5").len(),
        1,
        "edited again after another change"
    );
    assert!(add("later.md", "own5").is_empty(), "sent again");

    // The first edit is stopped for changes already in the file (another
    // session's, perhaps), and sent again: it goes through, but `git add`
    // still stops once, since the file holds those changes.
    std::fs::write(repo.join("stopped.md"), "two\n").unwrap();
    let first = edit("PreToolUse", "Edit", "stopped.md", "own6");
    assert_eq!(first.len(), 1, "the first edit of a changed file");
    assert!(matches!(first[0].kind, yhooky::output::Kind::Deny));
    assert_eq!(
        std::fs::read_to_string(mark("own6", "stopped.md")).unwrap(),
        "changed"
    );
    assert!(
        edit("PreToolUse", "Edit", "stopped.md", "own6").is_empty(),
        "the edit sent again"
    );
    std::fs::write(repo.join("stopped.md"), "two\nmine\n").unwrap();
    assert!(edit("PostToolUse", "Edit", "stopped.md", "own6").is_empty());
    assert_eq!(
        std::fs::read_to_string(mark("own6", "stopped.md")).unwrap(),
        "changed"
    );
    let stopped = add("stopped.md", "own6");
    assert_eq!(stopped.len(), 1, "after a stopped first edit");
    assert!(
        stopped[0]
            .message
            .starts_with("stopped.md は HEAD との差分があり")
    );
    assert!(add("stopped.md", "own6").is_empty(), "sent again");

    // The first edit goes through on a copy `git stage-own-edit begin` kept
    // of a file that already held changes: `git add` is stopped every time
    // while the copy is there, and asks for `git stage-own-edit stage`.
    std::fs::write(repo.join("kept.md"), "one\nother\n").unwrap();
    let store = repo.join(".git").join("stage-own-edit");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join(hash("kept.md")), "one\nother\n").unwrap();
    assert!(
        edit("PreToolUse", "Edit", "kept.md", "own7").is_empty(),
        "the edit on a begin copy"
    );
    assert_eq!(
        std::fs::read_to_string(mark("own7", "kept.md")).unwrap(),
        "changed"
    );
    std::fs::write(repo.join("kept.md"), "one\nother\nmine\n").unwrap();
    assert!(edit("PostToolUse", "Edit", "kept.md", "own7").is_empty());
    assert_eq!(
        std::fs::read_to_string(mark("own7", "kept.md")).unwrap(),
        "changed"
    );
    let stopped = add("kept.md", "own7");
    assert_eq!(stopped.len(), 1, "after an edit on a begin copy");
    assert!(stopped[0].message.contains("git stage-own-edit stage"));
    assert_eq!(
        add("kept.md", "own7").len(),
        1,
        "sent again, while the copy is there"
    );

    // A mark without a hash (an older yhooky's, or one whose edit has not
    // finished) is not trusted.
    std::fs::write(repo.join("old.md"), "two\n").unwrap();
    std::fs::create_dir_all(mark("own2", "old.md").parent().unwrap()).unwrap();
    std::fs::write(mark("own2", "old.md"), "").unwrap();
    assert_eq!(add("old.md", "own2").len(), 1, "a mark without a hash");
    assert!(add("old.md", "own2").is_empty(), "sent again");

    // No mark: stopped once.
    assert_eq!(add("edited.md", "own3").len(), 1, "no mark");
    assert!(add("edited.md", "own3").is_empty(), "sent again");

    // A PostToolUse never makes a mark: the first edit's PreToolUse does.
    assert!(edit("PostToolUse", "Edit", "old.md", "own4").is_empty());
    assert!(!mark("own4", "old.md").exists());
}
