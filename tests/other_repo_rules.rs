//! other-repo-rules. One test, as it sets environment variables the check
//! reads.

use std::path::Path;
use std::process::Command;

use yhooky::builtin::other_repo_rules::run;
use yhooky::input::Input;

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn slash(path: &Path) -> String {
    path.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A link to a folder: a symlink, or on Windows, where making one needs a
/// right, a junction.
fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success()
    );
}

/// The note for a call, or "" when there is none.
fn call(
    session: &str,
    agent: &str,
    tool: &str,
    tool_input: serde_json::Value,
    cwd: &Path,
) -> String {
    let raw = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "session_id": session,
        "agent_id": agent,
        "cwd": slash(cwd),
        "tool_input": tool_input,
    });
    let found = run(&Input::parse(&raw.to_string()).unwrap());
    assert!(found.len() <= 1);
    found.first().map(|f| f.message.clone()).unwrap_or_default()
}

#[test]
fn hands_over_the_rules_of_another_repository() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let (home, other, plain) = (work.join("home"), work.join("other"), work.join("plain"));
    for repo in [&home, &other] {
        std::fs::create_dir_all(repo).unwrap();
        git(repo, &["init", "-q"]);
    }
    write(&home.join("CLAUDE.md"), "home rule");
    write(&home.join("sub/CLAUDE.md"), "home sub rule");
    write(&other.join("CLAUDE.md"), "other rule");
    write(&other.join("sub/CLAUDE.md"), "other sub rule");
    write(&other.join("sub/a.txt"), "a");
    write(&plain.join("CLAUDE.md"), "plain rule");
    write(&plain.join("a.txt"), "a");
    write(&temp.path().join("outside/CLAUDE.md"), "outside rule");
    write(&temp.path().join("outside/a.txt"), "a");
    let list = temp.path().join("list.toml");
    let set_list = |more: &str| write(&list, &format!("folders = [\"{}\"]\n{more}", slash(&work)));
    unsafe {
        std::env::set_var("OTHER_REPO_RULES_FILE", slash(&list));
        std::env::set_var(
            "OTHER_REPO_RULES_STATE_DIR",
            slash(&temp.path().join("state")),
        );
        std::env::set_var("CLAUDE_PROJECT_DIR", slash(&home));
    }
    let read = |session: &str, agent: &str, path: &Path| {
        call(
            session,
            agent,
            "Read",
            serde_json::json!({ "file_path": slash(path) }),
            &home,
        )
    };
    let bash = |session: &str, command: &str, cwd: &Path| {
        call(
            session,
            "",
            "Bash",
            serde_json::json!({ "command": command }),
            cwd,
        )
    };
    let sub_file = other.join("sub/a.txt");

    // Without a list nothing is done.
    assert_eq!(read("s0", "", &sub_file), "");
    set_list("");

    // The outer folder's rules come first, and only once for a session.
    let note = read("s1", "", &sub_file);
    let (outer, inner) = (
        note.find("other rule").unwrap(),
        note.find("other sub rule").unwrap(),
    );
    assert!(outer < inner, "{note}");
    assert_eq!(read("s1", "", &sub_file), "");
    // A subagent is a conversation of its own.
    assert!(read("s1", "agent", &sub_file).contains("other rule"));
    assert_eq!(read("s1", "agent", &sub_file), "");

    // What Claude Code reads itself, and what lies outside the list.
    assert_eq!(read("s1", "", &home.join("sub/b.txt")), "");
    assert_eq!(read("s1", "", &temp.path().join("outside/a.txt")), "");
    // A folder without git.
    assert!(read("s1", "", &plain.join("a.txt")).contains("plain rule"));

    // Reading the file itself brings its text; a part of it does not.
    assert_eq!(read("s2", "", &other.join("CLAUDE.md")), "");
    let rest = read("s2", "", &sub_file);
    assert!(
        rest.contains("other sub rule") && !rest.contains("other rule"),
        "{rest}"
    );
    let part = serde_json::json!({ "file_path": slash(&other.join("CLAUDE.md")), "limit": 1 });
    assert!(call("s3", "", "Read", part, &home).contains("other rule"));

    // Commands: the folder they run in, not one only named.
    let cd = format!("cd {} && git status", slash(&other));
    assert!(bash("s4", &cd, &home).contains("other rule"));
    assert!(bash("s5", &format!("git -C {} status", slash(&other)), &home).contains("other rule"));
    assert!(bash("s6", "ls", &other).contains("other rule"));
    assert_eq!(bash("s7", "cd \"$REPO\" && ls", &home), "");
    assert_eq!(bash("s7", "ls", &home), "");

    // Through a link from outside the list: reading there is no work on the
    // repository the link leads to, editing is.
    let link = temp.path().join("link");
    link_dir(&other.join("sub"), &link);
    assert_eq!(read("s12", "", &link.join("a.txt")), "");
    let edit = serde_json::json!({ "file_path": slash(&link.join("a.txt")) });
    assert!(call("s12", "", "Edit", edit, &home).contains("other rule"));

    // A listed folder that is itself a link, for a path through it and for one
    // to where it leads.
    let linked = temp.path().join("linked-work");
    link_dir(&work, &linked);
    write(&list, &format!("folders = [\"{}\"]\n", slash(&linked)));
    assert!(read("s13", "", &linked.join("other/sub/a.txt")).contains("other rule"));
    assert!(read("s14", "", &sub_file).contains("other rule"));
    set_list("");

    // After compacting, the rules are handed over again to the session, and
    // not to a subagent that still has them.
    let compact = serde_json::json!({
        "hook_event_name": "SessionStart", "source": "compact", "session_id": "s1",
    });
    assert!(run(&Input::parse(&compact.to_string()).unwrap()).is_empty());
    assert!(read("s1", "", &sub_file).contains("other rule"));
    assert_eq!(read("s1", "agent", &sub_file), "");

    // A worktree without the file git ignores gets the main checkout's; a
    // worktree of the repository the session started in needs nothing.
    write(&other.join(".git/info/exclude"), "CLAUDE.md\n");
    git(&other, &["commit", "-q", "--allow-empty", "-m", "x"]);
    git(&other, &["worktree", "add", "-q", "../tree", "-b", "tree"]);
    write(&work.join("tree/a.txt"), "a");
    let note = read("s8", "", &work.join("tree/a.txt"));
    assert!(note.contains("other rule"), "{note}");
    git(&home, &["commit", "-q", "--allow-empty", "-m", "x"]);
    git(
        &home,
        &["worktree", "add", "-q", "../home-tree", "-b", "tree"],
    );
    write(&work.join("home-tree/CLAUDE.md"), "home rule");
    assert_eq!(read("s8", "", &work.join("home-tree/a.txt")), "");

    // A file too long: its headings.
    let long = format!("# top\n{}\n## second\n", "あ".repeat(8000));
    write(&plain.join("CLAUDE.md"), &long);
    let note = read("s9", "", &plain.join("a.txt"));
    assert!(
        note.contains("# top\n## second") && !note.contains("ああ"),
        "{note}"
    );

    // Someone else's repository, and a folder to leave out.
    git(
        &other,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/Someone/other.git",
        ],
    );
    set_list("owners = [\"me\"]");
    assert_eq!(read("s10", "", &sub_file), "");
    assert!(read("s10", "", &plain.join("a.txt")).contains("# top"));
    set_list("owners = [\"someone\"]");
    assert!(read("s10", "", &sub_file).contains("other rule"));
    set_list(&format!("skip = [\"{}\"]", slash(&other)));
    assert_eq!(read("s11", "", &sub_file), "");
}
