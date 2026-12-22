//! The patterns of the rule files. Making a regular expression takes far
//! longer than matching one, and most rules are about another event or tool
//! than the one at hand, so a pattern is made only when a text is first
//! matched against it, and kept for the rest of the process. It is not made
//! for a text without a string the pattern asks for (src/needed.rs).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use regex::Regex;

use crate::needed;
use crate::text::any_line;

/// A pattern of a rule file.
pub struct Pattern {
    source: String,
    /// Strings a match holds at least one of, when there are any to tell.
    needed: OnceLock<Option<Vec<String>>>,
    regex: OnceLock<Result<Regex, String>>,
}

impl Pattern {
    fn new(source: &str) -> Self {
        Self {
            source: source.to_string(),
            needed: OnceLock::new(),
            regex: OnceLock::new(),
        }
    }

    /// The regular expression, or why the pattern is not one.
    pub fn regex(&self) -> Result<&Regex, String> {
        self.regex
            .get_or_init(|| Regex::new(&self.source).map_err(|e| e.to_string()))
            .as_ref()
            .map_err(String::clone)
    }

    /// Whether `text` surely does not match, told without the regular
    /// expression. Once that is made, it is as quick to ask it.
    fn rules_out(&self, text: &str) -> bool {
        self.regex.get().is_none()
            && self
                .needed
                .get_or_init(|| needed::strings(&self.source))
                .as_ref()
                .is_some_and(|strings| !strings.iter().any(|s| text.contains(s.as_str())))
    }

    /// Whether it matches anywhere in `text`.
    pub fn is_match(&self, text: &str) -> Result<bool, String> {
        Ok(!self.rules_out(text) && self.regex()?.is_match(text))
    }

    /// Whether it matches some line of `text` (see [`any_line`]).
    pub fn on_any_line(&self, text: &str) -> Result<bool, String> {
        Ok(!self.rules_out(text) && any_line(self.regex()?, text))
    }
}

/// The pattern written as `source`; the same one each time it is asked for.
pub fn pattern(source: &str) -> Arc<Pattern> {
    static KNOWN: LazyLock<Mutex<HashMap<String, Arc<Pattern>>>> = LazyLock::new(Mutex::default);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(pattern) = known.get(source) {
        return Arc::clone(pattern);
    }
    let pattern = Arc::new(Pattern::new(source));
    known.insert(source.to_string(), Arc::clone(&pattern));
    pattern
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_a_pattern_once_and_only_when_matched() {
        let first = pattern("made-once [0-9]+");
        assert_eq!(first.on_any_line("a\nmade 1"), Ok(false));
        assert!(first.regex.get().is_none());
        assert_eq!(first.on_any_line("a\nmade-once 1"), Ok(true));
        assert!(Arc::ptr_eq(&first, &pattern("made-once [0-9]+")));
        assert!(pattern("made-once [0-9]+").regex.get().is_some());
    }

    #[test]
    fn tells_a_pattern_that_is_none() {
        assert!(pattern("(").is_match("(").is_err());
        assert!(pattern("(").on_any_line("(").is_err());
    }
}
