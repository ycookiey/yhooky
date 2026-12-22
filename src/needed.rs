//! Strings a text must hold to match a pattern. Looking for a string takes
//! far less time than making a regular expression, so a pattern whose
//! strings are not in the text need not be made (src/pattern.rs).
//!
//! A mistake here would turn a rule off without a word, so only the forms
//! that surely ask for a string are read: characters written as they are,
//! one after another, in groups, repeated at least once, or as alternatives
//! that each ask for one. Anything else (a class, a letter in any case, an
//! anchor, a part that may be left out) asks for nothing.
//! tests/needed_strings.rs matches patterns against texts to hold this to
//! what the regular expressions do.

use regex_syntax::hir::{Hir, HirKind};

/// More alternatives than this are not worth looking for one by one.
const MOST: usize = 24;

/// Strings of which every text that `pattern` matches holds at least one,
/// or None when there are none to tell (or it is no regular expression).
pub fn strings(pattern: &str) -> Option<Vec<String>> {
    // Read as `Regex::new` reads it: the same parser with the same defaults.
    of(&regex_syntax::parse(pattern).ok()?)
}

fn of(hir: &Hir) -> Option<Vec<String>> {
    let found = match hir.kind() {
        HirKind::Literal(literal) => vec![std::str::from_utf8(&literal.0).ok()?.to_string()],
        HirKind::Capture(capture) => of(&capture.sub)?,
        HirKind::Repetition(repetition) if repetition.min > 0 => of(&repetition.sub)?,
        // One alternative that asks for nothing is enough to match.
        HirKind::Alternation(parts) => {
            let each: Option<Vec<_>> = parts.iter().map(of).collect();
            each?.concat()
        }
        // Each part has to match, so any part's strings will do: those
        // least likely to be in a text by chance.
        HirKind::Concat(parts) => parts.iter().filter_map(of).max_by_key(|strings| {
            let shortest = strings.iter().map(String::len).min();
            (shortest, std::cmp::Reverse(strings.len()))
        })?,
        HirKind::Repetition(_) | HirKind::Class(_) | HirKind::Look(_) | HirKind::Empty => {
            return None;
        }
    };
    let usable = (1..=MOST).contains(&found.len()) && found.iter().all(|s| !s.is_empty());
    usable.then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_a_match_must_hold() {
        for (pattern, want) in [
            ("sed", &["sed"][..]),
            (r"(^|[^[:alnum:]_-])git\s+push(\s|$)", &["push"]),
            ("^(Edit|Write)$", &["Edit", "Write"]),
            ("(?:ab)+c?", &["ab"]),
            ("(?:ab){2,}", &["ab"]),
            ("[0-9]+px", &["px"]),
            (r"a\.b", &["a.b"]),
            // The longest of the parts, and of the same length the one with
            // fewer alternatives.
            ("ab.*(xyz|uvw)", &["xyz", "uvw"]),
            ("(ab|cd).*ef", &["ef"]),
            // Only the part in any case is passed over.
            ("(?i:sed) -i", &[" -i"]),
            ("確認(する|した)", &["確認"]),
        ] {
            let found = strings(pattern);
            let found: Option<Vec<&str>> = found
                .as_ref()
                .map(|strings| strings.iter().map(String::as_str).collect());
            assert_eq!(found.as_deref(), Some(want), "{pattern}");
        }
    }

    #[test]
    fn asks_for_nothing_when_a_match_may_go_without() {
        for pattern in [
            "",
            "(?i)sed",
            "(ls|)$",
            "(?:ls)?",
            "(?:ls)*",
            "(?:ls){0,3}",
            "(?:ls){0}",
            "[a-z]+",
            r"\bx?\b",
            "a|[0-9]",
            "a|(?i)b",
            "(a|b?)",
            "^$",
            ".",
            "(",
        ] {
            assert_eq!(strings(pattern), None, "{pattern}");
        }
    }
}
