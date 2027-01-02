//! yhooky hook                 run as a hook: input on stdin, answer on stdout
//! yhooky explain              what each rule finds for the input on stdin, as JSON lines
//! yhooky check                read every rule file and report the rules that cannot be used,
//!                             or whose action has no effect at their event
//! yhooky commit-check          run by git's pre-commit hook: stop a commit that takes a
//!                             file another session changed (src/commit_check.rs)
//! yhooky commit-check settle   run by git's post-commit hook: end the records of the
//!                             files the commit left as they are in the working tree
//! yhooky text-lint <file>...  check files as text to be sent or published, like a linter
//!                             in CI (src/text_lint.rs); exits 1 when anything is found,
//!                             2 when no file is given or one cannot be read
//! yhooky test <cases.toml>... check rules against example inputs (src/cases.rs)
//! yhooky language-check <f>   the turns of a past transcript language-guard would block
//! yhooky show-file <path>...  open each file's folder in Explorer with the file selected,
//!                             minimized (src/explorer.rs; started by sendfile-to-ysidepaney,
//!                             so the hook need not wait)
//! yhooky notices              print THIRD-PARTY-NOTICES.md and DEPENDENCY-LICENSES.txt,
//!                             which are built in, so a copy of the executable without the
//!                             source still carries them
//!
//! As a hook it never stands in the way: when the input cannot be read, or
//! on a panic, it prints nothing and exits 0; a rule or a rule file it
//! cannot read is left out and the others run. Either way it logs why to
//! ~/.claude/logs/yhooky.log.

use std::io::Read;
use std::panic;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use yhooky::input::Input;
use yhooky::output::{Kind, answer_for, name_refusals};
use yhooky::rules::Rules;
use yhooky::{builtin, findings, findings_within, log, rule_dirs, time_limit, unfinished_note};

fn read_input() -> Option<Input> {
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw).ok()?;
    Input::from_bytes(&raw)
}

fn hook() {
    let Some(input) = read_input() else {
        log("input is not JSON");
        return;
    };
    let rules = Rules::load_for_hook(&rule_dirs());
    for problem in &rules.problems {
        log(problem);
    }
    // A check left running when the time is up must not hold the answer.
    yhooky::handles::keep_from_children();
    let (input, rules) = (Arc::new(input), Arc::new(rules));
    let mut found = match time_limit() {
        Some(limit) => {
            let within = findings_within(&input, &rules, limit);
            let mut found = within.findings;
            if !within.unfinished.is_empty() {
                log(&format!(
                    "not finished within {} ms ({}): {}",
                    limit.as_millis(),
                    input.event(),
                    within.unfinished.join(", ")
                ));
                found.extend(unfinished_note(&input.event(), &within.unfinished, limit));
            }
            found
        }
        None => findings(&input, &rules),
    };
    if found.iter().any(|f| f.kind != Kind::Context) {
        let dir = yhooky::once::state_dir(
            "YHOOKY_REFUSAL_NOTE_STATE_DIR",
            "claude-yhooky-refusal-note",
        );
        let first = yhooky::once::first_time(&dir, &input.text("session_id"));
        name_refusals(&mut found, first);
    }
    // Printed only once every rule has run or the time is up, so a failure
    // cannot leave half an answer. A check still running ends with the
    // process.
    // A call that is stopped does not run: what it was to change is not
    // watched.
    if found.iter().any(|f| f.kind == Kind::Deny) {
        yhooky::release_held(&input);
    }
    if let Some(out) = answer_for(&input, &found) {
        yhooky::outln!("{out}");
    }
}

fn explain() {
    let Some(input) = read_input() else { return };
    let rules = Rules::load(&rule_dirs());
    for finding in findings(&input, &rules) {
        yhooky::outln!("{}", serde_json::to_string(&finding).unwrap_or_default());
    }
}

fn check() -> ExitCode {
    let dirs = rule_dirs();
    let rules = Rules::load(&dirs);
    for dir in &dirs {
        yhooky::outln!("rules: {}", dir.display());
    }
    yhooky::outln!(
        "{} rules, built-in checks: {}",
        rules.rules.len(),
        rules.builtins.join(", ")
    );
    let mut bad = rules.problems.clone();
    for name in rules.builtins.iter().filter(|n| builtin::find(n).is_none()) {
        if builtin::RETIRED.contains(&name.as_str()) {
            yhooky::outln!(
                "note: built-in check {name} no longer exists; it can be removed from the rule file"
            );
        } else {
            bad.push(format!("unknown builtin {name}"));
        }
    }
    let doubts = rules.doubts();
    for note in &doubts.notes {
        yhooky::outln!("note: {note}");
    }
    bad.extend(doubts.problems);
    for problem in &bad {
        yhooky::outln!("problem: {problem}");
    }
    if bad.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Checks each file as outgoing text (src/text_lint.rs) and prints what the
/// rules found. Exits 1 when anything was found, 2 when a file could not be
/// read or none was given, so a script can stop on it as on a failed test.
fn text_lint(files: &[String]) -> ExitCode {
    if files.is_empty() {
        eprintln!("usage: yhooky text-lint <file>...");
        return ExitCode::from(2);
    }
    // Run from a shell, CLAUDE_PROJECT_DIR is not set: the project is then
    // found from the working folder, as a session started there would.
    let project = yhooky::project_dir().or_else(|| {
        std::env::current_dir()
            .ok()
            .and_then(|dir| yhooky::find_project(&dir))
    });
    let rules = Rules::load(&yhooky::rule_dirs_with(project));
    for problem in &rules.problems {
        eprintln!("problem: {problem}");
    }
    let (mut found, mut unreadable) = (0, false);
    for file in files {
        match yhooky::text_lint::read_text(Path::new(file)) {
            Ok(text) => {
                let report = yhooky::text_lint::check(file, &text, &rules);
                found += report.findings.len();
                let printed = yhooky::text_lint::format(file, &report);
                if !printed.is_empty() {
                    yhooky::outln!("{}\n", printed.trim_end());
                }
            }
            Err(why) => {
                eprintln!("{file}: {why}");
                unreadable = true;
            }
        }
    }
    if unreadable {
        ExitCode::from(2)
    } else if found > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(
        args.first().map(String::as_str),
        None | Some("hook" | "commit-check")
    ) {
        yhooky::priority::raise_to_normal();
    }
    match args.first().map(String::as_str) {
        Some("hook") | None => {
            panic::set_hook(Box::new(|info| log(&format!("panic: {info}"))));
            let _ = panic::catch_unwind(hook);
            ExitCode::SUCCESS
        }
        Some("explain") => {
            explain();
            ExitCode::SUCCESS
        }
        Some("check") => check(),
        Some("commit-check") => {
            panic::set_hook(Box::new(|info| log(&format!("panic: {info}"))));
            match args.get(1).map(String::as_str) {
                Some("settle") => yhooky::commit_check::settle(),
                _ => yhooky::commit_check::run(),
            }
        }
        Some("text-lint") => text_lint(&args[1..]),
        Some("test") => {
            let mut failed = 0;
            for file in &args[1..] {
                match yhooky::cases::run(Path::new(file)) {
                    Ok(n) => failed += n,
                    Err(why) => {
                        yhooky::outln!("problem: {why}");
                        failed += 1;
                    }
                }
            }
            if failed == 0 {
                yhooky::outln!("all cases passed");
                ExitCode::SUCCESS
            } else {
                yhooky::outln!("{failed} case(s) failed");
                ExitCode::FAILURE
            }
        }
        Some("language-check") => {
            let Some(file) = args.get(1) else {
                eprintln!("usage: yhooky language-check <transcript.jsonl>");
                return ExitCode::FAILURE;
            };
            let found = builtin::language::check(Path::new(file));
            if found.is_empty() {
                yhooky::outln!("英語主体の返答はありません");
            }
            for line in found {
                yhooky::outln!("{line}");
            }
            ExitCode::SUCCESS
        }
        Some("show-file") => {
            let shown = args[1..]
                .iter()
                .filter(|path| yhooky::explorer::show_selected(path))
                .count();
            if args.len() > 1 && shown == args.len() - 1 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some("notices") => {
            use std::io::Write;
            // Write errors are ignored as in `outln!`; `write!` so that no
            // line end is added after the licenses.
            let _ = write!(
                std::io::stdout().lock(),
                "{}\n{}",
                include_str!("../THIRD-PARTY-NOTICES.md"),
                include_str!("../DEPENDENCY-LICENSES.txt")
            );
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown command {other}; see the top of src/main.rs");
            ExitCode::FAILURE
        }
    }
}
