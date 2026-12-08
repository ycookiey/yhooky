//! Morphological analysis shared by wago-verb-reminder and
//! avoid-words-reminder: the words of a text with UniDic (lindera), each
//! with its place in the text, part of speech and lexeme (語彙素, the form
//! that inflected forms and kana spellings share: 並んだ・ならんでいる・並べば
//! all have the lexeme 並ぶ).
//!
//! The dictionary is read from `$YHOOKY_UNIDIC_DIR`, else the `unidic`
//! folder beside the executable (built by examples/build_unidic.rs), once
//! per process. Without it, `tokens` returns None and the callers fall back
//! to what they can do without words.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::OnceLock;

use lindera::segmenter::Segmenter;

use crate::text::windows_path;

/// One word of a text.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    /// Byte range in the text.
    pub start: usize,
    pub end: usize,
    pub surface: String,
    /// Part of speech (動詞, 名詞, 助詞 ...).
    pub pos: String,
    /// The lexeme (語彙素): 並ぶ for 並んだ and ならぶ.
    pub lexeme: String,
    /// The base form as written (ならぶ for ならんだ).
    pub base: String,
    /// Word type (語種): 和, 漢, 外, 混 ...
    pub word_type: String,
}

pub fn dictionary_dir() -> Option<PathBuf> {
    match std::env::var("YHOOKY_UNIDIC_DIR") {
        Ok(dir) if !dir.is_empty() => Some(PathBuf::from(windows_path(&dir))),
        _ => Some(std::env::current_exe().ok()?.parent()?.join("unidic")),
    }
    .filter(|dir| dir.join("metadata.json").is_file())
}

fn segmenter() -> Option<&'static Segmenter> {
    static SEGMENTER: OnceLock<Option<Segmenter>> = OnceLock::new();
    SEGMENTER
        .get_or_init(|| {
            use lindera::dictionary::load_dictionary_with_options;
            use lindera::mode::Mode;
            let Some(dir) = dictionary_dir() else {
                crate::log("morph: no dictionary (YHOOKY_UNIDIC_DIR or <exe dir>/unidic)");
                return None;
            };
            let dictionary = load_dictionary_with_options(&dir.to_string_lossy(), true)
                .map_err(|e| crate::log(&format!("morph: {e}")))
                .ok()?;
            Some(Segmenter::new(Mode::Normal, dictionary, None))
        })
        .as_ref()
}

/// The words of `text`, or None without a dictionary.
pub fn tokens(text: &str) -> Option<Vec<Token>> {
    let mut tokens = segmenter()?
        .segment(Cow::Borrowed(text))
        .map_err(|e| crate::log(&format!("morph: {e}")))
        .ok()?;
    fn field(d: &[String], i: usize) -> String {
        d.get(i).cloned().unwrap_or_default()
    }
    Some(
        tokens
            .iter_mut()
            .map(|t| {
                let (start, end, surface) = (t.byte_start, t.byte_end, t.surface.to_string());
                let d: Vec<String> = t.details().iter().map(|x| x.to_string()).collect();
                Token {
                    start,
                    end,
                    surface,
                    pos: field(&d, 0),
                    lexeme: field(&d, 2),
                    base: field(&d, 3),
                    word_type: field(&d, 4),
                }
            })
            .collect(),
    )
}

/// Where the words `pattern` occur in `words` one after another, compared by
/// lexeme, as byte ranges from the first word's start to the last word's end.
pub fn find_sequence(words: &[Token], pattern: &[Token]) -> Vec<(usize, usize)> {
    if pattern.is_empty() || pattern.len() > words.len() {
        return Vec::new();
    }
    words
        .windows(pattern.len())
        .filter(|w| w.iter().zip(pattern).all(|(a, b)| a.lexeme == b.lexeme))
        .map(|w| (w[0].start, w[w.len() - 1].end))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(start: usize, end: usize, lexeme: &str) -> Token {
        Token {
            start,
            end,
            surface: lexeme.to_string(),
            pos: String::new(),
            lexeme: lexeme.to_string(),
            base: lexeme.to_string(),
            word_type: String::new(),
        }
    }

    #[test]
    fn finds_word_sequences_by_lexeme() {
        let words = vec![
            tok(0, 6, "保存"),
            tok(6, 9, "先"),
            tok(9, 12, "の"),
            tok(12, 15, "側"),
        ];
        assert_eq!(
            find_sequence(&words, &[tok(0, 0, "の"), tok(0, 0, "側")]),
            vec![(9, 15)]
        );
        assert!(find_sequence(&words, &[tok(0, 0, "側面")]).is_empty());
        assert!(find_sequence(&words, &[]).is_empty());
    }

    /// Runs only with a dictionary: YHOOKY_UNIDIC_DIR=<dir> cargo test.
    #[test]
    fn shares_the_lexeme_across_forms() {
        if std::env::var("YHOOKY_UNIDIC_DIR").is_err() || dictionary_dir().is_none() {
            eprintln!("skipped: set YHOOKY_UNIDIC_DIR to run");
            return;
        }
        for text in ["勝利数が並んだ", "勝利数がならんでいる", "2チームが並べば"]
        {
            let words = tokens(text).unwrap();
            assert!(
                words.iter().any(|w| w.lexeme == "並ぶ"),
                "{text}: {words:?}"
            );
        }
        let words = tokens("Aの側面").unwrap();
        assert!(!words.iter().any(|w| w.lexeme == "側"), "{words:?}");
    }
}
