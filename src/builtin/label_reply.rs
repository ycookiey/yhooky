//! label-reply-guard (UserPromptSubmit).
//!
//! When the user's prompt names an option ID (one to three capital letters and
//! one or two digits, such as A1 or DH2) that the recent replies did not use,
//! adds a note asking Claude not to read it as a typo for a nearby ID or as
//! some other option, but to ask first which option is meant. The note lists
//! the IDs the recent replies used.
//!
//! What is read: the prompt, and all texts of the latest `REPLIES` turns that
//! have text, from the last `TAIL_LINES` lines of the transcript
//! (`transcript_path`), including those before a tool call. Options are often
//! followed by a tool call and a short closing line, or by a turn that only
//! answers a notification (such as a background task finishing), and the user
//! answers the options after those. Only short prompts are read
//! (`LABEL_REPLY_GUARD_MAX` characters, default 300), since a long one is
//! usually pasted text whose IDs are not answers. Both texts are read whole,
//! code and quotes included. An ID is a whole ASCII word of that shape, not
//! part of a path, name, file name or version (`#A1`, `docs/A1`, `intro-A1`,
//! `A1.md`, `A1-2`); after `/` or `-` it counts only when the word before is
//! an ID too (`A1/C2`, `A1-A3`). The words label-undefined-guard skips for
//! naming something else (`UTF8`, `MP3`, `F5`, ...) are skipped here too, with
//! `LABEL_UNDEFINED_GUARD_SKIP`. Without a transcript, or when no earlier
//! reply is found, it does nothing.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::input::Input;
use crate::output::{Finding, Kind};

use super::label_undefined;
use super::language::{entries, is_user_turn, tail};

const ID: &str = "label-reply-guard";
const TAIL_LINES: usize = 400;
/// The latest turns with text whose IDs count as offered.
const REPLIES: usize = 3;
/// IDs of the recent replies listed in the note at most.
const LISTED: usize = 12;

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_]+").unwrap());
static SHAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z]{1,3}[0-9]{1,2}$").unwrap());

/// The option IDs in `text`, in order, each once.
fn ids(text: &str, skip: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for m in WORD.find_iter(text) {
        let word = m.as_str();
        if !SHAPE.is_match(word) || label_undefined::skipped(word) || skip.iter().any(|s| s == word)
        {
            continue;
        }
        let head = &text[..m.start()];
        let before = head.chars().next_back();
        let mut after = text[m.end()..].chars();
        let (next, then) = (after.next(), after.next());
        // Part of a path, an anchor, a name or a file name.
        if before.is_some_and(|c| matches!(c, '.' | '\\' | '#' | '@' | '$' | '%')) {
            continue;
        }
        // After `/` or `-`, only as the second of two IDs (A1/C2, A1-A3);
        // otherwise part of a path or a name (docs/A1, intro-A1).
        if let Some(rest) = head.strip_suffix('/').or_else(|| head.strip_suffix('-')) {
            let word_before = rest
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            if !SHAPE.is_match(word_before) {
                continue;
            }
        }
        // A file name or a version (A1.md, A1-2).
        if next == Some('.') && then.is_some_and(|c| c.is_ascii_alphanumeric())
            || next == Some('-') && then.is_some_and(|c| c.is_ascii_digit())
        {
            continue;
        }
        if !found.iter().any(|f| f == word) {
            found.push(word.to_string());
        }
    }
    found
}

/// Each turn's texts, all of them (texts before a tool call kept), oldest
/// first; the first entry holds the texts before the first prompt read.
fn reply_texts(entries: impl Iterator<Item = serde_json::Value>) -> Vec<Vec<String>> {
    let mut done = Vec::new();
    let mut last: Vec<String> = Vec::new();
    for entry in entries {
        if is_user_turn(&entry) {
            done.push(std::mem::take(&mut last));
        } else if entry["type"] == "assistant" {
            for block in entry["message"]["content"].as_array().into_iter().flatten() {
                if block["type"] == "text" {
                    last.push(block["text"].as_str().unwrap_or_default().to_string());
                }
            }
        }
    }
    done.push(last);
    done
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "UserPromptSubmit" {
        return Vec::new();
    }
    let prompt = input.text("prompt");
    let max: usize = std::env::var("LABEL_REPLY_GUARD_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    if prompt.chars().count() > max {
        return Vec::new();
    }
    let skip = label_undefined::skip_list();
    let asked = ids(&prompt, &skip);
    if asked.is_empty() {
        return Vec::new();
    }
    let transcript = input.text("transcript_path");
    let path = Path::new(&transcript);
    if transcript.is_empty() || !path.is_file() {
        return Vec::new();
    }
    let lines = tail(path, TAIL_LINES);
    // The new prompt may already be in the transcript, ending an empty turn.
    let recent: Vec<String> = reply_texts(entries(&lines))
        .into_iter()
        .rev()
        .filter(|texts| texts.iter().any(|t| !t.trim().is_empty()))
        .take(REPLIES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .flatten()
        .collect();
    if recent.is_empty() {
        return Vec::new();
    }
    let used = ids(&recent.join("\n"), &skip);
    let missing: Vec<&String> = asked.iter().filter(|a| !used.contains(a)).collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let missing: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
    let listed = if used.is_empty() {
        "(記号なし)".to_string()
    } else {
        let shown: Vec<&str> = used.iter().take(LISTED).map(String::as_str).collect();
        let more = if used.len() > LISTED { " ほか" } else { "" };
        format!("{}{more}", shown.join("・"))
    };
    vec![Finding::new(
        ID,
        Kind::Context,
        format!(
            "入力の記号 {} は、直前の {REPLIES} 回の返答に無い。入力ミスや別の案とみなして続行せず、どの案のことかを先に質問する。\
             直前の {REPLIES} 回の返答で使用した記号: {listed}",
            missing.join("・")
        ),
    )]
}
