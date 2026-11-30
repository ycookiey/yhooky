//! cut-truncation-reminder (PostToolUse, Bash).
//!
//! When some output line reached the width of the command's last
//! `cut -c<from>-<to>` (or `-b`), so the rest of that line may have been cut
//! off, asks to read those lines in full before drawing a conclusion from
//! them. GNU `cut -c` (also in Git Bash) counts bytes, so the width is
//! compared with each line's length in bytes; a character cut in the middle
//! may come back as U+FFFD, which is why a line a little longer also counts.
//! Where `cut -c` counts characters (BSD, macOS), a line of multibyte text
//! may be noted though it was not cut. Quiet when every line stopped short of
//! the width. Only `cut` run as a command counts: at the start of a line or
//! after `|`, `;`, `&`, `(` or `$(`, outside quotes (all of a quoted text is
//! taken out, so a `cut` in `"$(...)"` is not counted either).

use std::sync::LazyLock;

use regex::Regex;

use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::text::lines;

const ID: &str = "cut-truncation-reminder";

/// `cut … -c<from>-<to>` or `-b…`, with or without a space after the flag, as a
/// command: at the start of a line or after `|`, `;`, `&`, `(` or `$(` (so
/// not a word inside an argument). The flag is a word of its own, not part of
/// a file name such as `my-c1-20.txt`.
static CUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)(?:^|[|;&(])[[:space:]]*cut[[:space:]](?:[^|;&\n]*?[[:space:]])?-[cb][[:space:]]*([0-9]*)-([0-9]+)",
    )
    .unwrap()
});

/// `command` with what is inside single or double quotes taken out (the
/// quotes stay), so a `cut` written in an argument, such as test input
/// given with `printf`, is not taken for a command.
fn unquoted(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in command.chars() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if c == '\\' => escaped = true,
            Some(q) if c == q => {
                quote = None;
                out.push(c);
            }
            Some(_) => {}
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                out.push(c);
            }
        }
    }
    out
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "PostToolUse" || input.tool() != "Bash" {
        return Vec::new();
    }
    let command = unquoted(&input.command());
    let Some(caps) = CUT.captures_iter(&command).last() else {
        return Vec::new();
    };
    let from: usize = caps[1].parse().unwrap_or(1).max(1);
    let Ok(to) = caps[2].parse::<usize>() else {
        return Vec::new();
    };
    if to < from {
        return Vec::new();
    }
    let width = to - from + 1;
    let output = input.response_text(&["stdout", "output"]);
    let cut = lines(&output).filter(|l| l.len() >= width).count();
    if cut == 0 {
        return Vec::new();
    }
    vec![Finding::new(
        ID,
        Kind::Context,
        format!(
            "出力の {cut} 行が cut の幅({width} バイト)に届いた。行の続きが切れている場合がある。\
             その行から結論・記録する前に、該当の行を全体で読む(grep -n で行番号を取り、sed -n '<番号>p' で読む)。"
        ),
    )]
}
