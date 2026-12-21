//! python-empty-heredoc-guard (PreToolUse, Bash).
//!
//! `python -` reads its script from stdin. Given a heredoc with nothing in
//! it (only blanks and line ends), Git Bash starts python's interactive
//! mode, which does not end and prints without limit. A heredoc with
//! something in it is a script, and is let through.
//!
//! An empty script does nothing, so the command is run as `true` instead:
//! only the python command's name and its options up to the `-` are
//! replaced (`python -X utf8 - 2>/dev/null <<'EOF'` becomes `true 2>/dev/null
//! <<'EOF'`), and the heredoc, its end line and what surrounds the command
//! stay. Where that cannot be done safely (the command is in a quote, a
//! subshell, a substitution or after `timeout` or `sudo`, or the heredoc is
//! not read where bash reads it) the call is stopped once per session and
//! command, as a rule with `deny-once` stops it; the same command sent
//! again goes through.
//!
//! `true` always succeeds, so a command that goes on by its exit status is
//! not rewritten but stopped the same way: a `||` on the rest of the line
//! whose next command is not `true` or `:` (`python - <<'EOF' || python -c
//! "…"` would never run the second), and a command that uses the status in
//! `if`, `while`, `until`, `elif`, `then`, `do`, `case` or `!`. When in doubt it
//! stops: `||` at the end of the line, in a pipeline or after `&&` counts as
//! well. `|| true`, `;`, `&&` without a `||` after it, and the end of the
//! line are rewritten.

use std::sync::LazyLock;

use regex::Regex;

use crate::docs;
use crate::input::Input;
use crate::once;
use crate::output::{Edit, Finding};
use crate::shell::{self, Dialect, Run};

const ID: &str = "python-empty-heredoc-guard";

/// `python`, also by its path (`~/.venv/bin/python`), its options (`-E`,
/// `-X utf8`, `-3`) and the `-` that makes it read stdin, at the start of a
/// command. Group 1 is that `-`.
static PYTHON_STDIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:[^\s'\x22`()]*/)?(?:python[0-9.]*|py)(?:\.exe)?(?:\s+-(?:[XW]\s+[^\s-]\S*|[A-Za-z0-9.]+))*\s+(-)(?:\s|$)",
    )
    .unwrap()
});

/// The same after another word (`if python - <<EOF`, `! python -`).
static PYTHON_LATER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[;&|(!{]|\b(?:if|elif|while|until|then|do|else|time))\s*(?:[^\s'\x22`()]*/)?(?:python[0-9.]*|py)(?:\.exe)?(?:\s+-(?:[XW]\s+[^\s-]\S*|[A-Za-z0-9.]+))*\s+-(?:\s|$)",
    )
    .unwrap()
});

/// python right after `if` or `!`, which go on by its exit status.
static PYTHON_TESTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s;&|(){}])(?:if|!)\s+(?:[^\s'\x22`()]*/)?(?:python[0-9.]*|py)(?:\.exe)?\s")
        .unwrap()
});

/// The end of the `-` in a command that reads its script from stdin.
fn stdin_dash_end(run: &Run) -> Option<usize> {
    PYTHON_STDIN
        .captures(&run.text)
        .and_then(|c| c.get(1))
        .map(|dash| dash.end())
}

/// A word that makes a command go on by an exit status.
static BRANCHES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s;&|(){}])(?:if|elif|while|until|then|do|case)(?:\s|;|$)|(?:^|\s)!(?:\s|$)")
        .unwrap()
});

/// Whether the exit status of the command that ends at `end` in `command`
/// may be used by what follows or surrounds it, so that `true` in its place
/// could change what runs. `unquoted` is `command` with quoted text blanked.
fn status_may_matter(command: &str, unquoted: &str, end: usize) -> bool {
    static TRUE_NEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\s*(?:true|:)(?:\s+[0-9]*(?:>>?|<)&?\s*[^\s;&|<>]+)*\s*(?:\z|\n|;|&&|\|\||\||&|#)",
        )
        .unwrap()
    });
    if BRANCHES.is_match(unquoted) {
        return true;
    }
    let (Some(rest), Some(rest_unquoted)) = (command.get(end..), unquoted.get(end..)) else {
        return true;
    };
    // What the rest of the line says: up to a `;` or the line end.
    let limit = rest_unquoted.find([';', '\n']).unwrap_or(rest.len());
    rest_unquoted[..limit]
        .match_indices("||")
        .any(|(at, _)| !TRUE_NEXT.is_match(&rest[at + 2..]))
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "PreToolUse" || input.tool() != "Bash" {
        return Vec::new();
    }
    let command = input.command();
    if !command.contains("<<") {
        return Vec::new();
    }
    let mut edits = Vec::new();
    let mut stop = false;
    let mut by_status = false;
    let unquoted = shell::unquoted(&command);
    for run in shell::runs_of(&command, Dialect::Bash) {
        let Some(end) = stdin_dash_end(&run) else {
            // `python -` after `while`, `until`, `elif`...: not a command
            // that can be renamed, and its status decides what runs.
            if PYTHON_LATER.is_match(&run.text)
                && run
                    .heredocs()
                    .last()
                    .is_some_and(|body| body.text.trim().is_empty())
            {
                stop = true;
                by_status = true;
            }
            continue;
        };
        let bodies = run.heredocs();
        // What python reads is the last heredoc given; with a body that may
        // not be where bash reads it, or several, only a blank one is
        // stopped (it may be empty), as one with something in it is a
        // script either way.
        let Some(body) = bodies.last() else {
            continue;
        };
        if !body.text.trim().is_empty() {
            continue;
        }
        match run.at() {
            Some(at) if body.sure && bodies.len() == 1 => {
                if command.get(at..at + run.text.len()) != Some(run.text.as_str())
                    || status_may_matter(&command, &unquoted, at + run.text.len())
                {
                    stop = true;
                    by_status = true;
                } else {
                    edits.push(Edit {
                        start: at,
                        end: at + end,
                        expect: run.text[..end].to_string(),
                        with: "true".to_string(),
                    });
                }
            }
            _ => {
                stop = true;
                by_status |= PYTHON_TESTED.is_match(&unquoted);
            }
        }
    }
    if stop {
        let see = docs::pointer("(", "bash.md", ")");
        let why = if by_status {
            "この python を true に書き換えると、直後の || の後の処理(または if・while・! の分岐)が実行されなくなる(変わる)ので書き換えなかった。"
        } else {
            ""
        };
        let message = format!(
            "python - に渡す heredoc の中身が空(または空かどうか読み取れない)。空のまま渡すと、Git Bash では python の対話モード(REPL)が起動して終了せず、出力が数百 MB に達する。{why}\
             スクリプトは Write でファイルに保存して python <file> で実行する{see}。意図どおりなら同じコマンドを再実行すれば通る。"
        );
        return vec![once::deny_once(input, ID, &command, &message)];
    }
    if edits.is_empty() {
        return Vec::new();
    }
    let see = docs::pointer("(", "bash.md", ")");
    let note = format!(
        "python - に渡す heredoc の中身が空だった。空のまま実行すると Git Bash では python の対話モード(REPL)が起動して終了しないので、\
         その python のコマンド {} か所を true に書き換えて実行した(空のスクリプトと同じく何も起きない。heredoc と前後のコマンドは元のまま){see}。 [{ID}]",
        edits.len()
    );
    vec![Finding::rewrite(ID, note, edits)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::apply_edits;
    use serde_json::json;

    fn input(command: &str, session: &str) -> Input {
        let raw = json!({
            "hook_event_name": "PreToolUse",
            "session_id": session,
            "tool_name": "Bash",
            "tool_input": { "command": command },
        });
        Input::parse(&raw.to_string()).unwrap()
    }

    fn rewritten(command: &str) -> Option<String> {
        let found = run(&input(command, "s"));
        let edits: Vec<Edit> = found.into_iter().flat_map(|f| f.edits).collect();
        (!edits.is_empty()).then(|| apply_edits(command, &edits).unwrap())
    }

    #[test]
    fn rewrites_the_command_of_an_empty_heredoc_to_true() {
        for (command, want) in [
            ("python - <<'EOF'\nEOF", "true <<'EOF'\nEOF"),
            ("python - <<'EOF'\n\n  \nEOF", "true <<'EOF'\n\n  \nEOF"),
            (
                "cd d && python3 -X utf8 - \"$dir\" 2>/dev/null <<'EOF' || true\n\nEOF\necho after",
                "cd d && true \"$dir\" 2>/dev/null <<'EOF' || true\n\nEOF\necho after",
            ),
            ("py -3 - <<EOF\nEOF", "true <<EOF\nEOF"),
            (
                "FOO=1 python.exe -E -B - <<-'EOF'\n\t\nEOF",
                "FOO=1 true <<-'EOF'\n\t\nEOF",
            ),
            ("/c/Python/python - <<'EOF'\nEOF", "true <<'EOF'\nEOF"),
            (
                "~/.venv/bin/python3 -X utf8 - a <<'EOF'\nEOF",
                "true a <<'EOF'\nEOF",
            ),
            (
                "python - <<'A'\nA\npython - <<'B'\nB",
                "true <<'A'\nA\ntrue <<'B'\nB",
            ),
        ] {
            assert_eq!(rewritten(command).as_deref(), Some(want), "{command}");
        }
    }

    #[test]
    fn lets_a_script_through() {
        for command in [
            "python - <<'EOF'\nprint(1)\nEOF",
            "python - <<'EOF'\n# comment\nEOF",
            "python script.py <<'EOF'\nEOF",
            "python -c 'x' <<'EOF'\nEOF",
            "cat <<'EOF'\nEOF",
            "python - < file",
            "echo python - <<'EOF'\nEOF",
            "/c/Python/python - <<'EOF'\nprint(1)\nEOF",
            "/c/python/run - <<'EOF'\nEOF",
            "python -",
        ] {
            assert!(run(&input(command, "s")).is_empty(), "{command}");
        }
    }

    #[test]
    fn says_why_a_command_whose_status_is_used_is_not_rewritten() {
        for (at, command) in [
            "if python - <<'EOF'\nEOF\nthen echo a; fi",
            "! python - <<'EOF'\nEOF",
            "while python - <<'EOF'\nEOF\ndo echo a; done",
            "while /usr/bin/python - <<'EOF'\nEOF\ndo echo a; done",
        ]
        .iter()
        .enumerate()
        {
            let session = format!("status-{at}-{}", std::process::id());
            let found = run(&input(command, &session));
            assert_eq!(found.len(), 1, "{command}");
            assert!(found[0].edits.is_empty(), "{command}");
            assert!(found[0].message.contains("if・while・!"), "{command}");
        }
        // An `if` elsewhere has no part in it.
        let command = "timeout 5 python - <<'EOF'\nEOF\nif a; then echo b; fi";
        let session = format!("status-no-{}", std::process::id());
        let found = run(&input(command, &session));
        assert!(found[0].edits.is_empty());
        assert!(!found[0].message.contains("if・while・!"));
    }

    #[test]
    fn stops_once_where_the_command_cannot_be_changed_in_place() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: the only test that sets it, and no other reads it here.
        unsafe { std::env::set_var("RULE_ONCE_STATE_DIR", dir.path()) };
        for command in [
            "timeout 5 python - <<'EOF'\nEOF",
            "bash -c 'python - <<EOF\nEOF'",
            "(python - <<'EOF'\nEOF\n)",
            "python - <<'A' <<'B'\nA\nB",
        ] {
            let first = run(&input(command, "s"));
            assert_eq!(first.len(), 1, "{command}");
            assert_eq!(first[0].kind, crate::output::Kind::Deny, "{command}");
            assert!(first[0].edits.is_empty());
            let again = run(&input(command, "s"));
            assert_eq!(again[0].kind, crate::output::Kind::Context, "{command}");
            let other = run(&input(command, "t"));
            assert_eq!(other[0].kind, crate::output::Kind::Deny, "{command}");
        }
    }
}
