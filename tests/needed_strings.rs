//! A pattern whose strings (src/needed.rs) are not in a text is taken not to
//! match it, without its regular expression being made. These tests match
//! many patterns against many texts, most of them made from the pattern so
//! that they match, and hold that to what the regular expression says: a
//! mistake would turn a rule off without a word.

use regex::Regex;
use regex_syntax::hir::{Class, Hir, HirKind};
use yhooky::needed::strings;
use yhooky::pattern::pattern;
use yhooky::rules::Rules;

/// Numbers that look random and are the same on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.roll(from.len())]
    }
}

/// Adds to `out` a text the pattern read as `hir` would match, were it not
/// for its anchors, which the caller's regular expression looks at.
fn write_match(hir: &Hir, dice: &mut Dice, out: &mut String) {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => {}
        HirKind::Literal(literal) => out.push_str(&String::from_utf8_lossy(&literal.0)),
        HirKind::Class(Class::Unicode(class)) => {
            if !class.ranges().is_empty() {
                let range = dice.pick(class.ranges());
                let (start, end) = (range.start() as u32, range.end() as u32);
                let at = start + dice.roll((end - start + 1).min(200) as usize) as u32;
                out.push(char::from_u32(at).unwrap_or(range.start()));
            }
        }
        HirKind::Class(Class::Bytes(class)) => {
            if !class.ranges().is_empty() {
                out.push(dice.pick(class.ranges()).start() as char);
            }
        }
        HirKind::Repetition(repetition) => {
            let more = repetition
                .max
                .map_or(3, |max| (max - repetition.min).min(3));
            // The fewest times allowed as often as not: that is where a
            // part may be left out.
            let times = match dice.roll(2) {
                0 => 0,
                _ => dice.roll(more as usize + 1) as u32,
            };
            for _ in 0..(repetition.min + times).min(40) {
                write_match(&repetition.sub, dice, out);
            }
        }
        HirKind::Capture(capture) => write_match(&capture.sub, dice, out),
        HirKind::Concat(parts) => {
            for part in parts {
                write_match(part, dice, out);
            }
        }
        HirKind::Alternation(parts) => write_match(dice.pick(parts), dice, out),
    }
}

const AROUND: [&str; 8] = ["", "", " ", "\n", "x", "x ", "前の行\n", "\r\n"];

/// Texts for `source`: made to match it, a part of one of those, and one in
/// other letters' case.
fn texts_for(source: &str, count: usize, dice: &mut Dice) -> Vec<String> {
    let hir = regex_syntax::parse(source).unwrap();
    let mut texts = Vec::new();
    for _ in 0..count {
        let mut text = dice.pick(&AROUND).to_string();
        write_match(&hir, dice, &mut text);
        let after = dice.pick(&AROUND);
        text.push_str(after);
        match dice.roll(8) {
            0 => text = text.to_uppercase(),
            1 => text = text.to_lowercase(),
            2 => {
                let keep = dice.roll(text.chars().count() + 1);
                text = text.chars().skip(keep / 2).take(keep).collect();
            }
            _ => {}
        }
        texts.push(text);
    }
    texts
}

/// Fails when the strings of `source` rule out a text it matches. Returns
/// how many of `texts` matched, and whether there were strings to go by.
fn hold(source: &str, texts: &[String]) -> (usize, bool) {
    let regex = Regex::new(source).unwrap();
    let strings = strings(source);
    let mut matched = 0;
    for text in texts {
        let whole = regex.is_match(text);
        let line = yhooky::text::any_line(&regex, text);
        if let Some(strings) = &strings
            && !strings.iter().any(|s| text.contains(s.as_str()))
        {
            assert!(!whole && !line, "{source:?} matches {text:?}: {strings:?}");
        }
        matched += usize::from(whole || line);
    }
    (matched, strings.is_some())
}

/// A pattern of up to `depth` levels, in the forms rule files use and the
/// ones most easily read wrong.
fn made_up(depth: usize, dice: &mut Dice) -> String {
    const PLAIN: [&str; 24] = [
        "a",
        "ab",
        "sed",
        "git",
        " ",
        "-i",
        "確認",
        "する",
        r"\.",
        r"\s",
        r"\s+",
        r"\S",
        "[ab]",
        "[^a]",
        "[[:space:]]",
        r"\b",
        "^",
        "$",
        ".",
        ".*",
        r"\w+",
        r"\d",
        "ß",
        "K",
    ];
    if depth == 0 {
        return dice.pick(&PLAIN).to_string();
    }
    let part = |dice: &mut Dice| made_up(depth - 1, dice);
    match dice.roll(12) {
        0..=3 => format!("{}{}", part(dice), part(dice)),
        4 => format!("({}|{})", part(dice), part(dice)),
        5 => format!("(?:{}|{}|{})", part(dice), part(dice), part(dice)),
        6 => format!("({}|)", part(dice)),
        7 => {
            let times = dice.pick(&["?", "*", "+", "{0}", "{0,2}", "{1,2}", "{2}", "*?", "+?"]);
            format!("(?:{}){times}", part(dice))
        }
        8 => format!("(?i:{})", part(dice)),
        9 => format!("(?i){}(?-i){}", part(dice), part(dice)),
        10 => format!("(?s-u:{})", dice.pick(&["a.", "ab", "[a-c]", r"\w"])),
        _ => format!("(?x: {} # {}\n)", part(dice), "note"),
    }
}

#[test]
fn a_text_made_up_patterns_match_is_never_ruled_out() {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let (mut tried, mut with_strings, mut matched) = (0, 0, 0);
    while tried < 1500 {
        let source = made_up(1 + tried % 4, &mut dice);
        // `(?s-u:a.)` may match half a character, which is not allowed.
        if Regex::new(&source).is_err() {
            tried += 1;
            continue;
        }
        let texts = texts_for(&source, 12, &mut dice);
        let (found, has_strings) = hold(&source, &texts);
        tried += 1;
        with_strings += usize::from(has_strings);
        matched += found;
    }
    // Most texts match and many patterns have strings, or this tests nothing.
    assert!(matched > 7_000, "{matched} texts matched");
    assert!(with_strings > 400, "{with_strings} patterns with strings");
}

/// The patterns of real rule files against each other's texts. Give the
/// folders in YHOOKY_TEST_RULE_DIRS (separated as in PATH), and in
/// YHOOKY_TEST_TEXTS, if there is one, a JSON file with an array of texts:
/// YHOOKY_TEST_RULE_DIRS=<dir> cargo test --test needed_strings.
#[test]
fn a_text_the_rules_match_is_never_ruled_out() {
    let Some(dirs) = std::env::var_os("YHOOKY_TEST_RULE_DIRS") else {
        eprintln!("skipped: set YHOOKY_TEST_RULE_DIRS to run");
        return;
    };
    let dirs: Vec<_> = std::env::split_paths(&dirs).collect();
    let rules = Rules::load(&dirs);
    let mut sources: Vec<&String> = rules.rules.iter().flat_map(|r| r.patterns()).collect();
    sources.sort();
    sources.dedup();
    assert!(!sources.is_empty(), "no patterns in {dirs:?}");
    let mut dice = Dice(0x2545_f491_4f6c_dd1d);
    let given: Vec<String> = std::env::var("YHOOKY_TEST_TEXTS")
        .map(|file| serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap())
        .unwrap_or_default();
    let mut common = given;
    for source in &sources {
        common.extend(texts_for(source, 3, &mut dice));
    }
    let (mut pairs, mut matched, mut with_strings) = (0, 0, 0);
    let mut never = Vec::new();
    for source in &sources {
        let own = texts_for(source, 300, &mut dice);
        let (found_own, has_strings) = hold(source, &own);
        let (found, _) = hold(source, &common);
        pairs += own.len() + common.len();
        matched += found_own + found;
        with_strings += usize::from(has_strings);
        if found_own == 0 {
            never.push(source);
        }
    }
    println!(
        "{} patterns, {with_strings} with strings, {pairs} pairs, {matched} matches, \
         {} patterns no text made for them matches",
        sources.len(),
        never.len()
    );
}

#[test]
fn a_text_without_the_strings_is_answered_as_the_regular_expression_answers() {
    for (source, text, want) in [
        ("needed-[0-9]+", "needed-1", true),
        ("needed-[0-9]+", "other", false),
        ("(?i)needed-x", "NEEDED-X", true),
        ("(needed-y|)$", "other", true),
        ("^needed-z$", "a\nneeded-z\r\nb", true),
        // Two lines hold it together, no line does.
        ("needed w", "needed\nw", false),
    ] {
        assert_eq!(pattern(source).on_any_line(text), Ok(want), "{source}");
    }
    // Not found out without the strings either.
    assert!(pattern("needed-(").on_any_line("other").is_err());
}
