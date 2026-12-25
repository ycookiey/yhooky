//! head-truncation-reminder (PostToolUse, Bash).
//!
//! When the output reached the limit of the command's last `| head` (lines,
//! or bytes with `-c`), so that some may have been cut, asks to count before
//! concluding there is nothing else. Quiet when the output stopped short of
//! the limit, and for `head -n -5`, which leaves out the last lines however
//! many there are.

use std::sync::LazyLock;

use regex::Regex;

use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::text::{line_count, lines};

const ID: &str = "head-truncation-reminder";

static LEADING_CD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[[:space:]]*cd[[:space:]]+[^;&|[:space:]]+[[:space:]]*&&").unwrap()
});
static MORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r";|&&|\|\|").unwrap());
/// `| head` and what is given to it (group 1).
static HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)\|[[:space:]]*head([[:blank:]][^|;&<>()\x22'`\n]*)?(?:[|;&<>()\x22'`]|$)")
        .unwrap()
});
/// One limit in it: `-n 5`, `-n5`, `--lines=5`, `-5`, or with `-c` bytes.
/// Group 1 is the option when it takes bytes, 2 the number, 3 its unit.
static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"[[:space:]](?:(-c[[:space:]]*|--bytes[=[:space:]][[:space:]]*)|-n[[:space:]]*|--lines[=[:space:]][[:space:]]*|-)(-?[0-9]+)([kKM]?)(?:[[:space:]]|$)",
    )
    .unwrap()
});

/// What a `head` lets through at most.
#[derive(Clone, Copy)]
enum Limit {
    Lines(usize),
    Bytes(usize),
}

/// The limit in `given`, the words after `head`: the last one, or ten lines.
/// None when it depends on how much there is.
fn limit(given: &str) -> Option<Limit> {
    let Some(caps) = LIMIT.captures_iter(given).last() else {
        return Some(Limit::Lines(10));
    };
    let unit = match &caps[3] {
        "k" | "K" => 1024,
        "M" => 1024 * 1024,
        _ => 1,
    };
    // `-n -5` does not parse as a count.
    let number = caps[2].parse::<usize>().ok()?.checked_mul(unit)?;
    Some(match caps.get(1) {
        Some(_) => Limit::Bytes(number),
        None => Limit::Lines(number),
    })
}

/// `line` without the `cd <dir> &&` at its start, as many times as there are.
fn without_leading_cd(line: &str) -> String {
    let mut line = line.to_string();
    while let Some(m) = LEADING_CD.find(&line) {
        line = line[m.end()..].to_string();
    }
    line
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "PostToolUse" || input.tool() != "Bash" {
        return Vec::new();
    }
    // `$(...)` takes the newlines off the end of what jq printed.
    let command = input.command().trim_end_matches('\n').to_string();
    // The output belongs to that head only for one pipeline, with at most
    // `cd <dir> &&` before it.
    let body: Vec<String> = lines(&command).map(without_leading_cd).collect();
    let body = body.join("\n");
    if line_count(&body) > 1 || MORE.is_match(&body) {
        return Vec::new();
    }
    let Some(last) = HEAD.captures_iter(&command).last() else {
        return Vec::new();
    };
    let Some(limit) = limit(last.get(1).map_or("", |given| given.as_str())) else {
        return Vec::new();
    };
    let output = input.response_text(&["stdout", "output"]);
    let output = output.trim_end_matches('\n');
    let (is_reached, limit) = match limit {
        Limit::Lines(most) => (line_count(output) >= most, format!("{most} 行")),
        // The line end just taken off was one of the bytes.
        Limit::Bytes(most) => (output.len() + 1 >= most, format!("{most} バイト")),
    };
    if !is_reached {
        return Vec::new();
    }
    vec![Finding::new(
        ID,
        Kind::Context,
        format!(
            "出力が head の上限({limit})に達した。行が切り捨てられた可能性がある。「ほかにない」「これで全部」と結論付ける前に、\
             件数を数える(| wc -l、grep -c)か、上限を解除して確認する。"
        ),
    )]
}
