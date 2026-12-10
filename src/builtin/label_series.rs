//! label-series-guard (Stop).
//!
//! The options a reply asks the user to choose from are list items that start
//! with an option ID (`- D1 …`, `1. **D2** …`). Within each letter series the
//! numbers should run from 1 without a gap, and a series should hold more
//! than one option: a lone `F1`, or `A2` next to a `C1` (a number carried on
//! from an earlier reply), reads as options missing. Keeps Claude from
//! stopping once and asks to number each series from 1, or to drop the
//! number of a lone proposal. Code blocks, quoted lines and inline code are
//! left out, as in label-guard. A rewrite is never blocked again
//! (`stop_hook_active`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::input::Input;
use crate::output::{Finding, Kind};

const ID: &str = "label-series-guard";

/// A list item (`-`, `*`, `+` or `1.`) that starts with an option ID: one to
/// three capital letters and one or two digits, maybe in bold, then anything
/// but a letter or digit (so `A1B`, `A123` and `UTF8x` are not IDs).
static ITEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[[:space:]]*(?:[-*+]|[0-9]+\.)[[:space:]]+(?:\*\*)?([A-Z]{1,3})([0-9]{1,2})(?:\*\*)?(?:[^0-9A-Za-z]|$)",
    )
    .unwrap()
});

/// For each letter series whose list items do not run 1, 2, … with more than
/// one option, the series and what is wrong with it.
fn uneven(text: &str) -> Vec<String> {
    let mut series: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for line in super::label::prose(text) {
        if let Some(c) = ITEM.captures(&line)
            && let Ok(n) = c[2].parse::<u32>()
        {
            series.entry(c[1].to_string()).or_default().insert(n);
        }
    }
    let mut found = Vec::new();
    for (letters, numbers) in &series {
        let listed = numbers
            .iter()
            .map(|n| format!("{letters}{n}"))
            .collect::<Vec<_>>()
            .join("・");
        let first = *numbers.first().unwrap_or(&1);
        let last = *numbers.last().unwrap_or(&1);
        if numbers.len() == 1 && first == 1 {
            found.push(format!("{listed} だけで、{letters}2 が無い"));
        } else if first != 1 {
            found.push(format!("{listed} は {letters}1 から始まっていない"));
        } else if numbers.len() as u32 != last {
            let gaps = (1..last)
                .filter(|n| !numbers.contains(n))
                .map(|n| format!("{letters}{n}"))
                .collect::<Vec<_>>()
                .join("・");
            found.push(format!("{listed} は {gaps} が抜けている"));
        }
    }
    found
}

pub fn run(input: &Input) -> Vec<Finding> {
    if input.event() != "Stop" || input.text("stop_hook_active") == "true" {
        return Vec::new();
    }
    let text = input.text("last_assistant_message");
    if text.is_empty() {
        return Vec::new();
    }
    let found = uneven(&text);
    if found.is_empty() {
        return Vec::new();
    }
    super::keep_input(input, "label-series-guard-last-block.json");
    vec![Finding::new(
        ID,
        Kind::Block,
        format!(
            "直前の返答の、選んでもらう案の番号がそろっていない: {}。1 回の返答で選んでもらう案は、系列ごとに 1 から欠けなく番号を振る(D1・D2・D3)。案が 1 つだけなら番号を付けず「〜してよいか」と書く。前の返答の続きの番号を新しい案に使わない。直した返答だけを出力する。選んでもらう案でない箇条書き(決まったことの振り返りなど)なら、書き直さずにそのまま出力してよい。",
            found.join("、")
        ),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_from_one_without_a_gap_passes() {
        assert!(uneven("- D1 進める\n- D2 戻す\n- D3 止める").is_empty());
        assert!(uneven("1. **A1** 案\n2. **A2** 案").is_empty());
        assert!(uneven("- E1 入れる\n- E2 入れない\n- F1 残す\n- F2 消す").is_empty());
    }

    #[test]
    fn a_lone_option_or_a_number_carried_on_is_found() {
        assert_eq!(
            uneven("- F1 作る\n- A2 作り直す"),
            ["A2 は A1 から始まっていない", "F1 だけで、F2 が無い"]
        );
        assert_eq!(
            uneven("- K1 進める\n- K3 止める"),
            ["K1・K3 は K2 が抜けている"]
        );
    }

    #[test]
    fn ids_inside_sentences_code_and_quotes_are_not_items() {
        assert!(uneven("A1 で進める。F1 は入れた。").is_empty());
        assert!(uneven("```\n- F1 x\n```\n> - G1 y\n- `H1` z").is_empty());
        assert!(uneven("- UTF8x の扱い\n- A123 の版").is_empty());
    }
}
