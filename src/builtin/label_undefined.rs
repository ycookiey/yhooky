//! label-undefined-guard (Stop).
//!
//! When the last reply uses an option ID (one to three capital letters and
//! one or two digits, such as A1 or DH2) without saying in that same reply
//! what the option is, keeps Claude from stopping once and asks to say, for
//! each ID, what the option does, its effect and which is recommended. An
//! ID defined only in an earlier reply leaves the reader guessing.
//!
//! What is read: `last_assistant_message` only. Uses count outside code
//! blocks, inline code, quoted lines, URLs and Markdown links; definitions
//! count there too. A use inside 「…」 on one line does not count either: it
//! repeats what someone said (「A1 B1」と答えた, "answered A1 B1"). An ID
//! used outside the brackets as well still counts.
//!
//! An ID is a whole ASCII word of that shape, so `v1`,
//! `0.15.0`, hashes, `H264` and `P2P` are not IDs, nor is a word that is
//! part of a path, anchor, file name or version (`#A1`, `A1.md`, `A1-2`).
//! Words of that shape that are not option IDs (`UTF8`, `MP3`, `F5`, paper
//! sizes before a word such as 用紙, a number of a research question such
//! as `RQ2`, digits that a counter follows as in VC1つ and PC5列, ...) are
//! skipped, and so are the words
//! in `LABEL_UNDEFINED_GUARD_SKIP` (separated by commas or spaces).
//!
//! An ID counts as defined when, anywhere in the reply:
//! - it starts a list item, heading or table row (after list markers,
//!   `#`, `|` and emphasis), unless a particle such as で or を comes
//!   right after it in a list item;
//! - it stands alone on a line, or starts a line in bold, as a heading for
//!   the lines after it;
//! - it stands in parentheses right after words it names (保存(A1),
//!   作った(V1、…)), or after a space when those words do not end in a
//!   particle (幅 (S2), but not 推奨は (A1));
//! - it starts a line without a marker, and a space and its name follow
//!   (W2 チャンネルのことを書かない), not a use of it (A1 は外した);
//! - it is one of a run of options, each an ID, a space and its name,
//!   after `(`, `/` or `:` (A1 私が載せる / A2 主催が載せる);
//! - words of four characters or more name it just before it, within
//!   parentheses, alone or in a list ((ボタンの受け方 A1、連絡の場 C1));
//! - it stands in bold together with its name (**N6 ページのカード**);
//! - `=` right after it opens an explanation (C1 = 手元だけ);
//! - it starts a line and a delimiter (`:` `(` `.` `)` `=` `-` `|`) comes
//!   right after it;
//! - it starts a table cell and text other than a particle follows it in
//!   the cell, or it fills the cell and the next cell is not empty;
//! - `(`, `「` or `:` right after it opens an explanation of two
//!   characters or more (other than a bare word such as 推奨);
//! - at least 15 characters follow it on its line, up to the end of the
//!   sentence or the next ID.
//!
//! IDs joined into a list or a range (`A1・A2`, `A1, A2`, `A1〜A3`) are
//! judged as one: when the list is defined by the above, every ID in it,
//! and in each range, is.
//!
//! A rewrite is never blocked again (`stop_hook_active`), so the guard
//! cannot loop.

use std::sync::LazyLock;

use regex::Regex;

use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::text::lines;

const ID: &str = "label-undefined-guard";
/// Characters after an ID that count as its explanation.
const EXPLANATION_CHARS: usize = 15;
/// IDs listed in the message at most.
const LISTED: usize = 10;

/// Words of the ID shape that name something else.
const SKIP: &[&str] = &[
    "UTF8", "UTF16", "UTF32", "MP2", "MP3", "MP4", "OS2", "PS1", "PS2", "PS3", "PS4", "PS5", "IE6",
    "IE7", "IE8", "IE9", "IE10", "IE11", "ES3", "ES5", "ES6", "CO2", "MD5", "SHA1", "SHA2", "SHA3",
    "IPV4", "IPV6", "X11", "V8", "S3", "EC2", "DDR3", "DDR4", "DDR5", "USB2", "USB3", "GPT3",
    "GPT4", "GPT5", "H1", "H2", "H3", "H4", "H5", "H6", "F1", "F2", "F3", "F4", "F5", "F6", "F7",
    "F8", "F9", "F10", "F11", "F12", "Q1", "Q2", "Q3", "Q4", "L1", "L2", "L3", "N1", "N2", "N3",
    "N4", "N5", "M1", "M2", "M3", "M4", "BO1", "BO3", "BO5", "BO7", "INT4", "INT8", "FP4", "FP8",
    "INT16", "INT32", "INT64", "FP16", "FP32", "FP64", "BF16",
];

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_]+").unwrap());
static SHAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z]{1,3}[0-9]{1,2}$").unwrap());
/// Words that number a day, a volume, a level, a research question and so
/// on (DAY1, LV5, RQ2).
static SKIP_NUMBERED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(DAY|VOL|FIG|SEC|LV|EP|NO|RQ)[0-9]+$").unwrap());
/// A counter right after the digits: the digits count something, and the
/// letters before them are a word of their own (VC1つ, PC5列, VC2人分). A
/// counter that goes on as another word (A1回答, V1本番, A1個別) is not one.
static COUNTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(つ([^ぁ-ん]|[のをずに]|$)|人分|(個|件|人|名|列|行|枚|本|回|台|段|倍|秒|種類|か所|箇所|ヶ所)([^一-龠々]|$))",
    )
    .unwrap()
});
/// A paper size when a word about paper follows: right after it (A4判,
/// A4 用紙) or a page count soon after (A4 で 2 ページ). Only the sizes
/// common for paper (A3 to A5, B4, B5) are taken as paper; the others, such
/// as A1 and A2, stay IDs, as option IDs use them most.
static PAPER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(A3|A4|A5|B4|B5)$").unwrap());
static PAPER_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(判|[[:space:]]*(用紙|サイズ|の紙|(?i:paper|size))|[^。]{0,12}?[0-9〜~\-]+[[:space:]]*(ページ|枚|(?i:pages?)))").unwrap()
});
static LEFT_OUT: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        Regex::new(r"\[[^\]]*\]\([^)]*\)").unwrap(),
        Regex::new(r"https?://[^[:space:]]+").unwrap(),
    ]
});
/// A bracketed run of IDs that shows how to write an answer and names no
/// option: the run trails off (「A1・B1・…」), or the words after the bracket
/// say it is a way of writing (「A1」のように, 「A1・B1」と書いた).
static EXAMPLE: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    const RUN: &str = r"「[[:space:]]*[A-Z]{1,3}[0-9]{1,2}(?:[[:space:]]*[・、,/][[:space:]]*[A-Z]{1,3}[0-9]{1,2})*";
    [
        Regex::new(&format!(
            r"{RUN}[[:space:]]*(?:[・、,/][[:space:]]*)?(?:…|\.\.\.|など)[[:space:]]*」"
        ))
        .unwrap(),
        Regex::new(&format!(
            r"{RUN}[[:space:]]*」[[:space:]]*(?:のよう|の形|と書[いくけ]|と答え|などと)"
        ))
        .unwrap(),
    ]
});
/// What may come before the first word of a list item, heading or table row.
static LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[[:space:]]*((?:[-*+]|[0-9]+[.)])[[:space:]]+|#+[[:space:]]*|\|[[:space:]]*)?(?:\[[ xX]\][[:space:]]*)?(\*\*|__|\*|_)?")
        .unwrap()
});
/// Emphasis and spaces between an ID and what follows it.
static CLOSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[[:space:]]*(?:\*\*|__|\*|_)?[[:space:]]*").unwrap());
static DELIMITER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[:：(（.)）=|\-—–]").unwrap());
/// A particle right after an ID: the item uses the ID rather than says it.
static PARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(で|を|に|が|と|も|へ|や|か|なら|より)").unwrap());
/// Words that end in a particle, and so are no name for what follows.
static ENDS_IN_PARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(は|が|を|に|で|と|も|の|へ|、)$").unwrap());
/// What follows an ID that is used, where no list marker sets the ID off:
/// the particles of `PARTICLE`, and は, の, から, まで (A1 は外した, A1 の形に).
static USE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(で|を|に|が|と|も|へ|や|か|なら|より|は|の|から|まで)").unwrap()
});
/// A bare word in parentheses that says nothing about what the option is.
static BARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(推奨|おすすめ|お勧め|本命|採用|既定|仮|案|済|済み|未定|(?i:recommended|default))$",
    )
    .unwrap()
});
static SENTENCE_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[。！？!?]").unwrap());
/// What stands between the two ends of a range of IDs (A1〜A3).
static RANGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[[:space:]]*[〜～~\-–—][[:space:]]*$").unwrap());
/// What stands between IDs of a list or a range (A1・A2, A1〜A3).
static JOIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[[:space:]]*[・、,/〜～~\-–—][[:space:]]*$").unwrap());

/// The words of `line` that are option IDs, with their byte ranges.
fn ids<'a>(line: &'a str, skip: &[String]) -> Vec<(&'a str, usize, usize)> {
    let mut found = Vec::new();
    for m in WORD.find_iter(line) {
        let word = m.as_str();
        if !SHAPE.is_match(word)
            || SKIP.contains(&word)
            || SKIP_NUMBERED.is_match(word)
            || skip.iter().any(|s| s == word)
        {
            continue;
        }
        let before = line[..m.start()].chars().next_back();
        let mut after = line[m.end()..].chars();
        let (next, then) = (after.next(), after.next());
        // Part of a path, an anchor, a name, a file name or a version.
        if before.is_some_and(|c| matches!(c, '.' | '\\' | '#' | '@' | '$' | '%')) {
            continue;
        }
        // After a hyphen, part of a name (intro-A1), unless it ends a range
        // (A1-A3).
        if let Some(head) = line[..m.start()].strip_suffix('-') {
            let word_before = head
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            if !word_before.is_empty() && !SHAPE.is_match(word_before) {
                continue;
            }
        }
        if next == Some('.') && then.is_some_and(|c| c.is_ascii_alphanumeric())
            || next == Some('-') && then.is_some_and(|c| c.is_ascii_digit())
        {
            continue;
        }
        // A cell of a grid, such as a map's (A4②).
        if next.is_some_and(|c| ('①'..='⑳').contains(&c)) {
            continue;
        }
        if is_paper(word, &line[m.end()..]) {
            continue;
        }
        if COUNTER.is_match(&line[m.end()..]) {
            continue;
        }
        found.push((word, m.start(), m.end()));
    }
    found
}

/// The byte ranges of `line` inside 「…」, nested ones too. A bracket
/// without its pair on the line opens or closes nothing.
fn bracketed(line: &str) -> Vec<(usize, usize)> {
    let mut open = Vec::new();
    let mut found = Vec::new();
    for (at, c) in line.char_indices() {
        match c {
            '「' => open.push(at),
            '」' => found.extend(open.pop().map(|from| (from, at))),
            _ => {}
        }
    }
    found
}

/// Whether `said`, the words after an ID and a space, name the ID: two
/// characters or more that are not a use of the ID (A1 を使う, A1 の形)
/// nor a bare word (推奨).
fn named(said: &str) -> bool {
    let said = said.trim();
    said.chars().count() >= 2 && !USE.is_match(said) && !BARE.is_match(said)
}

/// Whether the ID at `start..end` of `line` says what it is. `until` is
/// where the next ID starts.
fn defines(line: &str, start: usize, end: usize, until: usize) -> bool {
    let rest = &line[end..];
    let after = &rest[CLOSE.find(rest).map_or(0, |m| m.end())..];
    if let Some(lead) = LEAD.captures(line)
        && lead.get(0).is_some_and(|m| m.end() == start)
    {
        let marker = lead.get(1).map_or("", |m| m.as_str()).trim();
        let bold = lead.get(2).is_some_and(|m| m.len() == 2);
        // A heading, a table row, or a line that starts in bold or is the
        // ID alone, as a heading for the lines after it.
        if marker.starts_with('#')
            || marker.starts_with('|')
            || marker.is_empty() && bold
            || after.trim().is_empty()
        {
            return true;
        }
        if !marker.is_empty() && !PARTICLE.is_match(after) {
            return true;
        }
        if DELIMITER.is_match(after) {
            return true;
        }
        // At the start of a line without a marker, set off by a space,
        // with its name after it (W2 チャンネルのことを書かない).
        if marker.is_empty() && rest.starts_with(char::is_whitespace) && named(after) {
            return true;
        }
    }
    if starts_table_cell(line, start, end) {
        return true;
    }
    // A name for the words before it: 保存(A1), 幅 (S2), 作った(V1、…).
    // After a space the words must not end in a particle: 推奨は (A1) uses
    // the ID.
    if let Some(words) = line[..start].strip_suffix(['(', '（'])
        && line[end..].starts_with([')', '）', '、', ','])
    {
        let name = words.trim_end();
        let set_off = name.len() < words.len();
        if !name.is_empty() && (!set_off || !ENDS_IN_PARTICLE.is_match(name)) {
            return true;
        }
    }
    let before = line[..start].trim_end();
    // One of a run of options, each an ID, a space and its name:
    // (A1 私が載せる / A2 主催が載せる).
    if rest.starts_with(char::is_whitespace) && before.ends_with(['(', '（', '/', ':', '：']) {
        let said = SENTENCE_END.split(after).next().unwrap_or("");
        let close = said.find(['/', ')', '）']);
        let said = close.map_or(said, |at| &said[..at]);
        if (before.ends_with('/') || close.is_some()) && named(said) {
            return true;
        }
    }
    // Named by the words before it, within parentheses, alone or as one of
    // a list: (読みの窓 P3), (ボタンの受け方 A1、連絡の場 C1).
    if let Some(open) = line[..start].rfind(['(', '（'])
        && !line[open..start].contains([')', '）'])
        && (after.starts_with(['、', ',', ')', '）', '/']) || after.starts_with("など"))
    {
        let inside = line[open..start].trim_start_matches(['(', '（']);
        let name = inside.rsplit(['、', ',', '/']).next().unwrap_or("").trim();
        if name.chars().count() >= 4
            && name.ends_with(char::is_alphanumeric)
            && !name.ends_with('の')
            && !SENTENCE_END.is_match(name)
            && ids(name, &[]).is_empty()
        {
            return true;
        }
    }
    if let Some(open) = after.chars().next()
        && matches!(open, '(' | '（' | '「' | '『' | ':' | '：' | '=' | '＝')
    {
        let body = &after[open.len_utf8()..];
        let body = match open {
            '(' | '（' => body.split([')', '）']).next().unwrap_or(""),
            '「' | '『' => body.split(['」', '』']).next().unwrap_or(""),
            '=' | '＝' => {
                let body = SENTENCE_END.split(body).next().unwrap_or("");
                body.split([')', '）']).next().unwrap_or("")
            }
            _ => SENTENCE_END.split(body).next().unwrap_or(""),
        };
        let body = body.trim();
        if body.chars().count() >= 2 && !BARE.is_match(body) {
            return true;
        }
    }
    // In bold with words after it, as a label inside a line (/ **A3** 両方):
    // a short name is enough there, as the bold sets the ID off as a label.
    if line[..start].ends_with("**") && rest.starts_with("**") {
        let said = SENTENCE_END.split(after).next().unwrap_or("");
        let said = said.split(['/', '|']).next().unwrap_or("").trim();
        if said.chars().count() >= 2 && !PARTICLE.is_match(said) && !BARE.is_match(said) {
            return true;
        }
    }
    // In bold together with its name (**N6 ページのカード**).
    if line[..start].ends_with("**")
        && rest.starts_with(char::is_whitespace)
        && let Some(close) = after.find("**")
        && named(&after[..close])
    {
        return true;
    }
    let tail = &line[end..until.max(end)];
    let tail = SENTENCE_END.split(tail).next().unwrap_or("");
    tail.chars()
        .filter(|c| !c.is_whitespace() && *c != '*' && *c != '_')
        .count()
        >= EXPLANATION_CHARS
}

/// Whether the ID starts a cell of a table row and says what it is there:
/// text follows it in the cell (not a particle), or it fills the cell and
/// the next cell has text.
fn starts_table_cell(line: &str, start: usize, end: usize) -> bool {
    if !line.trim_start().starts_with('|') {
        return false;
    }
    let cell_start = line[..start].rfind('|');
    let cell_end = line[end..].find('|').map(|i| end + i);
    let (Some(a), Some(b)) = (cell_start, cell_end) else {
        return false;
    };
    let emphasis = |s: &str| s.trim().trim_matches(['*', '_']).trim().to_string();
    if !emphasis(&line[a + 1..start]).is_empty() {
        return false;
    }
    let inside = emphasis(&line[end..b]);
    if !inside.is_empty() {
        return !PARTICLE.is_match(&inside);
    }
    let next = line[b + 1..].split('|').next().unwrap_or("");
    next.trim().chars().any(|c| c.is_alphanumeric()) && line[b + 1..].contains('|')
}

/// The IDs from `first` to `last` (A1, A2, A3 for A1 and A3), when both
/// have the same letters and the numbers go up by at most 20.
fn range(first: &str, last: &str) -> Option<Vec<String>> {
    let split = |id: &str| {
        let at = id.find(|c: char| c.is_ascii_digit())?;
        Some((id[..at].to_string(), id[at..].parse::<u32>().ok()?))
    };
    let ((letters, from), (other, to)) = (split(first)?, split(last)?);
    (letters == other && from < to && to - from <= 20)
        .then(|| (from..=to).map(|n| format!("{letters}{n}")).collect())
}

/// The IDs `text` uses without saying what they are, in the order first
/// used.
pub fn undefined(text: &str, skip: &[String]) -> Vec<String> {
    // A definition counts wherever the reader sees it, in code and quotes
    // too (`- `A1`: ...`, a diff's comment); a use counts only in prose.
    let every: Vec<String> = lines(text).map(|l| l.replace('`', "")).collect();
    let (defined, _) = scan(every, skip);
    let (_, mut used) = scan(super::label::prose(text), skip);
    used.retain(|u| !defined.contains(u));
    used
}

/// The IDs `lines` say, and the IDs they use outside 「…」 without saying,
/// in the order first seen.
fn scan(lines: Vec<String>, skip: &[String]) -> (Vec<String>, Vec<String>) {
    let mut defined: Vec<String> = Vec::new();
    let mut used: Vec<String> = Vec::new();
    for line in lines {
        let mut line = line;
        for re in LEFT_OUT.iter().chain(EXAMPLE.iter()) {
            line = re.replace_all(&line, "").into_owned();
        }
        let found = ids(&line, skip);
        let quoted = bracketed(&line);
        let mut i = 0;
        while i < found.len() {
            // IDs joined into a list or a range (A1・A2, A1〜A3) are said
            // or used as one.
            let mut j = i;
            while j + 1 < found.len() && JOIN.is_match(&line[found[j].2..found[j + 1].1]) {
                j += 1;
            }
            let until = found.get(j + 1).map_or(line.len(), |n| n.1);
            let says = defines(&line, found[i].1, found[j].2, until);
            // The IDs of a list stand on the same side of a bracket.
            let at = found[i].1;
            if !says && quoted.iter().any(|&(from, to)| from < at && at < to) {
                i = j + 1;
                continue;
            }
            let mut group: Vec<String> = Vec::new();
            for k in i..=j {
                group.push(found[k].0.to_string());
                if says
                    && k < j
                    && RANGE.is_match(&line[found[k].2..found[k + 1].1])
                    && let Some(between) = range(found[k].0, found[k + 1].0)
                {
                    group.extend(between);
                }
            }
            for id in group {
                let list = if says { &mut defined } else { &mut used };
                if !list.contains(&id) {
                    list.push(id);
                }
            }
            i = j + 1;
        }
    }
    (defined, used)
}

fn skip_words() -> Vec<String> {
    std::env::var("LABEL_UNDEFINED_GUARD_SKIP")
        .unwrap_or_default()
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// The words of `LABEL_UNDEFINED_GUARD_SKIP` (for label-reply-guard).
pub(crate) fn skip_list() -> Vec<String> {
    skip_words()
}

/// Whether `word`, of the ID shape, is skipped as naming something else
/// (for label-reply-guard).
pub(crate) fn skipped(word: &str) -> bool {
    SKIP.contains(&word) || SKIP_NUMBERED.is_match(word)
}

/// Whether `word`, with `after` right after it, is a paper size (for
/// label-series-guard too).
pub(crate) fn is_paper(word: &str, after: &str) -> bool {
    PAPER.is_match(word) && PAPER_WORD.is_match(after)
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "Stop" || input.text("stop_hook_active") == "true" {
        return Vec::new();
    }
    let text = input.text("last_assistant_message");
    if text.is_empty() {
        return Vec::new();
    }
    let missing = undefined(&text, &skip_words());
    if missing.is_empty() {
        return Vec::new();
    }
    let mut listed = missing
        .iter()
        .take(LISTED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if missing.len() > LISTED {
        listed.push_str(&format!(" ほか {} 個", missing.len() - LISTED));
    }
    super::keep_input(input, "label-undefined-guard-last-block.json");
    vec![Finding::new(
        ID,
        Kind::Block,
        format!(
            "直前の返答は、次の記号を何の案か説明せずに使用している: {listed}。前の返答で定義した記号だけでは、\
             読み手は何の案か分からない。記号ごとに、何をする案か・影響・推奨を同じ返答の中で書き直し、\
             書き直した返答だけを出力する(記号は残し、何の案かを追記する)。"
        ),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing(text: &str) -> Vec<String> {
        undefined(text, &[])
    }

    #[test]
    fn finds_ids_by_ascii_word() {
        assert_eq!(missing("案はDH1で進める。"), ["DH1"], "between Japanese");
        assert_eq!(missing("DH1案かCW2案。"), ["DH1", "CW2"]);
        assert_eq!(missing("A1/A2 のどちらか。"), ["A1", "A2"]);
        for word in [
            "v1", "0.15.0", "978906f", "3FA9C1E", "H264", "P2P", "E2E", "ABCD1", "A123", "a1",
        ] {
            assert!(missing(&format!("{word} を使う。")).is_empty(), "{word}");
        }
    }

    #[test]
    fn skips_words_of_other_meaning() {
        for word in [
            "UTF8", "MP3", "OS2", "F5", "H1", "Q3", "IPV6", "BO3", "DAY1", "LV50",
        ] {
            assert!(missing(&format!("{word} で進める。")).is_empty(), "{word}");
        }
        assert!(missing("A4 用紙で出す。").is_empty());
        assert!(missing("B5サイズ。").is_empty());
        assert!(missing("A4 で 2 ページの PDF。").is_empty());
        assert!(missing("A4判で出す。").is_empty());
        assert!(missing("(A4、1〜2 ページ)").is_empty());
        assert!(missing("マップの A4② の建物。").is_empty(), "a map's grid");
        assert!(missing("intro-A1 の版。").is_empty(), "part of a name");
        assert_eq!(missing("A4 で進める。"), ["A4"], "an option, not paper");
        for text in [
            "A1 を横の画面に出した。",
            "A4 と判断した。",
            "A2 のとおりページを直す。",
            "A4 のページを直す。",
            "B1 で 2 ページ目を直す。",
        ] {
            assert_eq!(missing(text).len(), 1, "{text}");
        }
        assert!(undefined("R2 で進める。", &["R2".to_string()]).is_empty());
    }

    #[test]
    fn skips_paths_anchors_and_versions() {
        for text in [
            "docs/x.md#A1 を見る。",
            "A1.md を開く。",
            "A1-2 の手順。",
            "B2.0 に上げる。",
            "@A1 に送る。",
        ] {
            assert!(missing(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn takes_list_items_headings_and_tables_as_definitions() {
        for text in [
            "- A1: 並列化\n- A2: 先行起動\n\nA1 で進める。",
            "- **A1**: 並列化\n推奨は A1。",
            "1. A1 並列化\nA1 で。",
            "### A1 並列化\nA1 で。",
            "| ID | 案 |\n|---|---|\n| A1 | 並列化 |\n\nA1 で。",
            "| **U1** | 書き直す | 速い |\nU1 で。",
            "| 1 | A1 | 並列化 |\nA1 で。",
            "| | A1. 試験用で試す | A2. 本番で試す |\nA2 で。",
            "**A1**\n並列化する。\n\nA1 で。",
            "A1. 並列化\nA1 で。",
            "A1 = 並列化\nA1 で。",
        ] {
            assert!(missing(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn takes_explanations_after_an_id_as_definitions() {
        assert!(missing("推奨は A1(並列化で速い)。").is_empty());
        assert!(missing("推奨は A1（並列化）。").is_empty());
        assert!(missing("推奨は A1: 並列化。").is_empty());
        assert!(missing("推奨は A1 で、全部の処理を並列にして待ち時間を減らす。").is_empty());
        assert!(
            missing("A1 で進める。\nA1: 並列化").is_empty(),
            "defined later"
        );
        assert!(
            missing("推奨は E1「画像だけ」。").is_empty(),
            "a name in brackets"
        );
        assert!(missing("- **A1** (並列化)\nA1 で。").is_empty());
        assert!(
            missing("この形は保存(C2)の設計で決める。").is_empty(),
            "names the words before"
        );
        assert!(missing("扱い(E1・E2・E3)を決める。").is_empty());
        assert!(
            missing("**V3 追加**:\n- 色を変えた").is_empty(),
            "a bold heading"
        );
    }

    #[test]
    fn takes_definitions_in_code_and_quotes() {
        assert!(missing("- `A1`: 並列化\n\nA1 で進める。").is_empty());
        assert!(missing("```diff\n# BB1 p3: 重なり\n- x\n+ y\n```\nBB1 を直す。").is_empty());
        assert!(missing("> A1: 並列化\n\nA1 で進める。").is_empty());
        assert_eq!(
            missing("```\nA1 で進める\n```\nA1 で。"),
            ["A1"],
            "a use in code"
        );
    }

    #[test]
    fn takes_a_range_said_as_a_whole() {
        assert!(missing("- E1〜E3: 打ち合わせの資料\n\nE2 で進める。").is_empty());
        assert!(missing("案 A1-A3: 並列の度合いを変える\nA2 で。").is_empty());
        assert_eq!(missing("A1〜A3 のどれか。"), ["A1", "A3"]);
        assert_eq!(missing("- A1〜A3: x\nB2 で。"), ["B2"], "other letters");
        assert!(
            missing("| A1・B1・C1 | 規則の文 |\nB1 で。").is_empty(),
            "a list"
        );
        assert_eq!(missing("A1・B2 で進める。"), ["A1", "B2"]);
    }

    #[test]
    fn skips_digits_that_count_and_research_questions() {
        assert!(missing("見出しVC1つ+名前ごと").is_empty());
        assert!(missing("名鑑・PC5列を足した。").is_empty());
        assert!(missing("VC2人分まで流す。").is_empty());
        assert!(missing("RQ2 の問いを直す。").is_empty());
        assert_eq!(missing("A1回答を待つ。"), ["A1"], "another word");
        assert_eq!(missing("V1本番に出した。"), ["V1"], "another word");
    }

    #[test]
    fn takes_options_named_in_a_run_as_definitions() {
        assert!(missing("4つの案(R1 少し送ったら / R2 1画面送ったら)から選ぶ。").is_empty());
        assert!(missing("方法(A: A1 私が載せる / A2 主催が載せる)は未定。").is_empty());
        assert!(missing("お題は 07 タイムライン / P1 通しの練習 / B1 道具と手間。").is_empty());
        assert!(missing("W2 チャンネルのことを書かない").is_empty());
        assert!(missing("今の **N6 ページのカード** に近い。").is_empty());
        assert_eq!(missing("(A1 / A2 のどちらか)で進める。"), ["A1", "A2"]);
        assert_eq!(missing("T2・T3 は外した。"), ["T2", "T3"]);
        assert_eq!(missing("K1 にした。"), ["K1"]);
        assert_eq!(missing("BH1 の形に組み替えた。"), ["BH1"]);
    }

    #[test]
    fn takes_names_before_an_id_in_parentheses_as_definitions() {
        assert!(
            missing("要る3点(ボタンの受け方 A1、連絡の場 C1、見える範囲 E3)が決まった。")
                .is_empty()
        );
        assert!(missing("どの手(規則を短くする H7、書き直し H8 など)から測るか。").is_empty());
        assert!(missing("対面のビルドの幅 (S2) を計測している。").is_empty());
        assert!(missing("仕組みを作った(V1、コミット 0a1b2c3d)。").is_empty());
        assert!(missing("公開はしない(前の答えの C1 = 手元だけ)。").is_empty());
        assert_eq!(missing("用語集に足す(前の S1 の形)。"), ["S1"]);
        assert_eq!(missing("まとめられる(前の C1 とまとめる)。"), ["C1"]);
        assert_eq!(
            missing("ほかの案(N1・N3・N5・N6・N7)と、切り替えを外す。"),
            ["N6", "N7"],
            "words of other meaning before it are no name"
        );
    }

    #[test]
    fn finds_ids_used_bare() {
        assert_eq!(missing("A1 で進める。"), ["A1"]);
        assert_eq!(missing("推奨は A1(推奨)。"), ["A1"], "bare word");
        assert_eq!(
            missing("推奨は (A1)。"),
            ["A1"],
            "no words before the parentheses"
        );
        assert_eq!(missing("- A1 で進める"), ["A1"], "particle in a list item");
        assert_eq!(missing("推奨は DH1。CW2 は影響が大きい。"), ["DH1", "CW2"]);
        assert_eq!(
            missing("推奨は A1。A2 で全部の処理を並列にして待ち時間を減らす。"),
            ["A1"],
            "the next sentence explains A2, not A1"
        );
        assert_eq!(missing("| 推奨 | A1 |\n|---|---|"), ["A1"], "no next cell");
        assert_eq!(
            missing("| 推奨 | A1 で進める |"),
            ["A1"],
            "particle in a cell"
        );
    }

    #[test]
    fn takes_a_bold_id_with_a_short_name_as_a_definition() {
        assert!(missing("案: **A1** hook を足す / **A3** 両方\nA3 で進める。").is_empty());
        assert!(missing("| 1 | 見落とし | **A1** 足す / **A2** 文書 / **A3** 両方 |").is_empty());
        assert_eq!(missing("推奨は **A1**。"), ["A1"], "nothing after it");
        assert_eq!(missing("まず **A1** で進める。"), ["A1"], "a particle");
        assert_eq!(missing("これは **A1** 推奨。"), ["A1"], "a bare word");
    }

    #[test]
    fn leaves_out_examples_of_how_to_answer() {
        assert!(missing("「A1・B1・…」のように答えてほしい。").is_empty());
        assert!(
            missing("番号で「A1, B2...」と返す。").is_empty(),
            "trails off"
        );
        assert!(missing("例として「A1・B1」と書いた中の記号。").is_empty());
        assert!(missing("答えは「A1」の形で。").is_empty());
        assert!(
            missing("推奨は E1「画像だけ…」。").is_empty(),
            "a name that trails off still names E1"
        );
    }

    #[test]
    fn leaves_out_ids_that_stand_only_in_quotation_brackets() {
        assert!(missing("質問に「A1 B1」と答えた。").is_empty());
        assert!(missing("「A1・B1」で進める。").is_empty());
        assert!(
            missing("「前の「A1」のまま、B2 で」という返事。").is_empty(),
            "nested"
        );
        assert_eq!(
            missing("「A1 B1」と答えた。A1 を推奨。"),
            ["A1"],
            "used outside too"
        );
        assert_eq!(
            missing("A2 を推奨。\n「A2 で」と答えた。"),
            ["A2"],
            "on another line"
        );
        assert_eq!(
            missing("「進める」なら A1、「B1」なら別。"),
            ["A1"],
            "between brackets"
        );
        assert_eq!(missing("「A1 で進める。"), ["A1"], "never closed");
        assert_eq!(missing("」A1 で「進める。"), ["A1"], "not a pair");
        assert_eq!(missing("A2 を推奨"), ["A2"]);
        assert!(
            missing("「A1: 並列化」が残る。A1 で進める。").is_empty(),
            "said inside the brackets, it is said"
        );
    }

    #[test]
    fn leaves_out_code_quotes_and_links() {
        for text in [
            "```\nA1 で進める\n```",
            "1. 手順\n   ```\n   A1 で\n   ```",
            "`A1` で進める。",
            "> A1 で進めて",
            "https://example.com/A1 を見る。",
            "[A1 の説明](https://example.com) を見る。",
        ] {
            assert!(missing(text).is_empty(), "{text}");
        }
    }
}
