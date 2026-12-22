//! language-guard (Stop): when the turn's final reply is mostly English,
//! keeps Claude from stopping and asks for it in Japanese.
//!
//! What is judged: the text after the turn's last tool call (from the
//! transcript) and `last_assistant_message`. Code blocks, inline code,
//! quoted lines, URLs, e-mail addresses and Markdown links are left out
//! before counting. A text is English when it has at least
//! LANGUAGE_GUARD_MIN_LATIN Latin letters and either more than
//! LANGUAGE_GUARD_RATIO times as many Latin letters as Japanese characters,
//! or most of its lines English (see `english_lines`: a line with enough
//! letters counts as English when its Latin letters are more than
//! LINE_RATIO times its Japanese characters, and at least
//! ENGLISH_LINE_PERCENT percent of the counted lines and MIN_ENGLISH_LINES
//! lines must be English). The line count catches English sentences around
//! Japanese terms and tables.
//! A rewrite is never blocked again (`stop_hook_active`), so the guard
//! cannot loop. The short lines between tool calls are not seen.
//!
//! The approach follows minorun365/claude-code-japanese-guard (Apache-2.0).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;
use std::thread::sleep;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::text::Fences;

const ID: &str = "language-guard";
/// The final text of a turn comes after its last tool call, near the end.
const TAIL_LINES: usize = 400;
/// Where to look for whether the final reply has been written.
const ENDED_LINES: usize = 50;
const POLL: Duration = Duration::from_millis(100);

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

static QUOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[[:space:]]*>").unwrap());
static LEFT_OUT: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    [
        Regex::new(r"`[^`]*`").unwrap(),
        Regex::new(r"\[[^\]]*\]\([^)]*\)").unwrap(),
        Regex::new(r"https?://[^[:space:]]+").unwrap(),
        Regex::new(r"[[:alnum:]._%+-]+@[[:alnum:].-]+\.[[:alpha:]][[:alpha:]]+").unwrap(),
    ]
});

fn is_japanese(c: char) -> bool {
    matches!(c, 'ぁ'..='ん' | 'ァ'..='ヶ' | 'ー' | '一'..='龥' | '々')
}

/// The first line of `text` when it is mostly English.
pub fn english_head(text: &str, min_latin: u64, ratio: u64) -> Option<String> {
    let mut prose = String::new();
    let mut head = String::new();
    let mut fences = Fences::default();
    for line in text.split('\n') {
        if head.is_empty() && line.chars().any(|c| !c.is_whitespace()) {
            head = line.chars().take(80).collect();
        }
        if fences.holds(line) || QUOTE.is_match(line) {
            continue;
        }
        let mut line = line.to_string();
        for re in LEFT_OUT.iter() {
            line = re.replace_all(&line, "").into_owned();
        }
        prose.push_str(&line);
        prose.push('\n');
    }
    let latin = prose.chars().filter(char::is_ascii_alphabetic).count() as u64;
    let ja = prose.chars().filter(|c| is_japanese(*c)).count() as u64;
    (latin >= min_latin && (latin > ja * ratio || english_lines(&prose))).then_some(head)
}

/// Lines with fewer Latin letters and Japanese characters than this are
/// left out of the line count.
const LINE_MIN_LETTERS: u64 = 15;
/// A counted line is English when it has more than this many times as many
/// Latin letters as Japanese characters.
const LINE_RATIO: u64 = 5;
/// The share of counted lines, in percent, that must be English.
const ENGLISH_LINE_PERCENT: u64 = 70;
/// The minimum number of English lines, in addition to the percentage.
const MIN_ENGLISH_LINES: u64 = 3;

/// Whether most of the prose lines are English. The count over the
/// whole text misses a reply whose sentences are English but whose tables
/// and terms are Japanese: Japanese names in a table can keep the Latin
/// letters under `ratio` times the Japanese characters.
fn english_lines(prose: &str) -> bool {
    let (mut counted, mut english) = (0u64, 0u64);
    for line in prose.split('\n') {
        let latin = line.chars().filter(char::is_ascii_alphabetic).count() as u64;
        let ja = line.chars().filter(|c| is_japanese(*c)).count() as u64;
        if latin + ja < LINE_MIN_LETTERS {
            continue;
        }
        counted += 1;
        if latin > ja * LINE_RATIO {
            english += 1;
        }
    }
    english >= MIN_ENGLISH_LINES && english * 100 >= counted * ENGLISH_LINE_PERCENT
}

/// A user entry starts a turn when it is typed text: not only tool
/// results, not a meta message.
pub(crate) fn is_user_turn(entry: &Value) -> bool {
    if entry["type"] != "user" || entry["isMeta"].as_bool().unwrap_or(false) {
        return false;
    }
    match &entry["message"]["content"] {
        Value::String(_) => true,
        Value::Array(blocks) => blocks.iter().any(|b| b["type"] != "tool_result"),
        _ => false,
    }
}

/// Each turn's final texts, the turn before the first prompt first. A tool
/// call drops the texts before it.
pub fn turns(entries: impl Iterator<Item = Value>) -> Vec<Vec<String>> {
    let mut done = Vec::new();
    let mut last: Vec<String> = Vec::new();
    for entry in entries {
        if is_user_turn(&entry) {
            done.push(std::mem::take(&mut last));
        } else if entry["type"] == "assistant" {
            for block in entry["message"]["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_use" {
                    last.clear();
                } else if block["type"] == "text" {
                    last.push(block["text"].as_str().unwrap_or_default().to_string());
                }
            }
        }
    }
    done.push(last);
    done
}

/// The entries in `lines`. A line that is not JSON (one still being
/// written) is skipped.
pub(crate) fn entries(lines: &[String]) -> impl Iterator<Item = Value> + '_ {
    lines.iter().filter_map(|l| serde_json::from_str(l).ok())
}

/// The last `count` lines of the file, read from its end.
pub(crate) fn tail(path: &Path, count: usize) -> Vec<String> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(size) = file.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let mut start = size;
    let mut chunk = 64 * 1024u64;
    let mut buf = Vec::new();
    loop {
        start = start.saturating_sub(chunk);
        buf.clear();
        if file.seek(SeekFrom::Start(start)).is_err()
            || file
                .by_ref()
                .take(size - start)
                .read_to_end(&mut buf)
                .is_err()
        {
            return Vec::new();
        }
        let newlines = buf.iter().filter(|b| **b == b'\n').count();
        if start == 0 || newlines > count {
            break;
        }
        chunk *= 2;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    if start > 0 && !lines.is_empty() {
        // The first line may have been cut.
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(count);
    lines.split_off(skip)
}

/// The final reply has been written: the last assistant entry ends with text.
fn ended_in_text(path: &Path) -> bool {
    let lines = tail(path, ENDED_LINES);
    let last = entries(&lines).filter(|e| e["type"] == "assistant").last();
    last.and_then(|e| {
        e["message"]["content"]
            .as_array()
            .and_then(|c| c.last())
            .cloned()
    })
    .is_some_and(|b| b["type"] == "text")
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "Stop" || input.text("stop_hook_active") == "true" {
        return Vec::new();
    }
    let min = env_number("LANGUAGE_GUARD_MIN_LATIN", 25);
    let ratio = env_number("LANGUAGE_GUARD_RATIO", 20);
    let wait = env_number("LANGUAGE_GUARD_WAIT", 3);
    let mut heads: Vec<String> = english_head(&input.text("last_assistant_message"), min, ratio)
        .into_iter()
        .collect();
    let transcript = input.text("transcript_path");
    let path = Path::new(&transcript);
    if !transcript.is_empty() && path.is_file() {
        // Without an English message to go on, wait for the final reply to
        // reach the transcript before reading it.
        if heads.is_empty() {
            let deadline = Instant::now() + Duration::from_secs(wait);
            while !ended_in_text(path) && Instant::now() < deadline {
                sleep(POLL);
            }
        }
        let lines = tail(path, TAIL_LINES);
        let last = turns(entries(&lines)).pop().unwrap_or_default();
        heads.extend(last.iter().filter_map(|t| english_head(t, min, ratio)));
    }
    let mut unique: Vec<String> = Vec::new();
    for head in heads.into_iter().filter(|h| !h.is_empty()) {
        if !unique.contains(&head) {
            unique.push(head);
        }
    }
    if unique.is_empty() {
        return Vec::new();
    }
    let quoted: Vec<String> = unique.iter().take(5).map(|h| format!("- {h}")).collect();
    super::keep_input(input, "language-guard-last-block.json");
    vec![Finding::new(
        ID,
        Kind::Block,
        format!(
            "直前の返答が英語主体だった。同じ内容を日本語で書き直し、書き直した返答だけを出力する(コード・識別子・引用はそのままでよい)。\
             英語と判定した本文の冒頭:\n{}",
            quoted.join("\n")
        ),
    )]
}

/// Each turn of a past session whose final text the guard would block, as
/// `turn <n>: <first line>` (`yhooky language-check <transcript.jsonl>`).
pub fn check(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<String> = text.lines().map(String::from).collect();
    let min = env_number("LANGUAGE_GUARD_MIN_LATIN", 25);
    let ratio = env_number("LANGUAGE_GUARD_RATIO", 20);
    let mut found = Vec::new();
    for (i, texts) in turns(entries(&lines)).iter().enumerate() {
        for t in texts {
            if let Some(head) = english_head(t, min, ratio) {
                found.push(format!("turn {}: {head}", i + 1));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judges_english() {
        let en = "This is an English reply with quite a lot of Latin letters in it.";
        assert_eq!(english_head(en, 25, 20).as_deref(), Some(en));
        assert!(
            english_head(
                "日本語の返答。`some_identifier_here_long` を直した。",
                25,
                20
            )
            .is_none()
        );
        assert!(
            english_head(
                "```\nlots of english code here and more and more\n```\n短い",
                25,
                20
            )
            .is_none()
        );
    }

    /// A code block may be fenced with tildes; a fence is closed only by one
    /// of its own kind.
    #[test]
    fn leaves_out_code_fenced_with_tildes() {
        let en = "lots of english code here and more and more and still more after that";
        for code in [
            format!("~~~\n{en}\n~~~\n短い"),
            format!("~~~sh\n{en}\n```\n{en}\n~~~\n短い"),
            format!("```\n{en}\n~~~\n{en}\n```\n短い"),
        ] {
            assert!(english_head(&code, 25, 20).is_none(), "{code}");
        }
        for prose in [
            format!("~~~\nx\n~~~\n{en}"),
            format!("```\nx\n~~~\ny\n```\n{en}"),
            format!("~~ {en}"),
        ] {
            assert!(english_head(&prose, 25, 20).is_some(), "{prose}");
        }
    }

    /// English sentences around Japanese terms and a Japanese table: the
    /// whole-text count is under the ratio, but most lines are English.
    #[test]
    fn judges_english_lines_with_japanese_terms() {
        let reply = "I updated the three pages so that they use the new wording.\n\n\
             | Before | After | Note |\n|---|---|---|\n\
             | 設定を保存する場所 | 構成ファイルの出力先 | 画面の用語に合わせた |\n\
             | 読み込みの時間 | 取り込みにかかる時間 | 公式の説明に合わせた |\n\
             | 一時的な保存 | 作業用の一時フォルダ | 日本語の記事に合わせた |\n\n\
             - Names: the labels now match the documentation.\n\
             - Docs: the other pages use the same terms (構成).\n\
             - The cache is up to date, and the page shows 確認済み.\n\
             - The build is still running, and nothing is committed yet.\n\
             - Tell me which option you want and I will write it.";
        assert!(english_head(reply, 25, 20).is_some());
        // The line count alone catches it: no whole-text ratio would.
        assert!(english_head(reply, 25, 1000).is_some());
    }

    /// A Japanese reply with a few English lines (commands, names) passes.
    #[test]
    fn passes_japanese_with_some_english_lines() {
        let reply = "再生成は終わった。出力は現在の設定と一致した。\n\n\
             - 全 120 件を 4 並列で処理した。優先度は下げてある。\n\
             - 想定外だったのは、かかった時間。以前の約 2 倍だった。\n\
             - Sources: Wikipedia, MDN, crates.io, docs.rs\n\
             - 案 A (推奨): 行ごとの判定を足す。英語の行が多ければ止める。";
        assert!(english_head(reply, 25, 20).is_none());
    }
}
