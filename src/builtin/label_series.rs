//! label-series-guard (Stop).
//!
//! The options a reply asks the user to choose from are list items that start
//! with an option ID (`- D1 …`, `1. **D2** …`). Within each letter series the
//! numbers should run from 1 without a gap, and a series should hold more
//! than one option: a lone `E1`, or an `A2` and an `A3` with no `A1` (numbers
//! carried on from an earlier reply), reads as options missing. A single item
//! with another number than 1 is more often a name (`- R2 …`, `- PR12 …`)
//! than an option, and passes. Keeps Claude from stopping once and asks to
//! number each series from 1, or to drop the number of a lone proposal. Code
//! blocks, quoted lines and inline code are left out, as in label-guard, and
//! words of the ID shape that name something else (`UTF8`, `F5`, `RQ2`, a
//! paper size as in `A4 用紙`, and `LABEL_UNDEFINED_GUARD_SKIP`) are not IDs,
//! as in label-undefined-guard. A rewrite is never blocked again
//! (`stop_hook_active`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::input::Input;
use crate::output::{Finding, Kind};

use super::label_undefined::{is_paper, skip_list, skipped};

const ID: &str = "label-series-guard";

/// A list item (`-`, `*`, `+` or `1.`) that starts with an option ID: one to
/// three capital letters and one or two digits, maybe in bold, then a space,
/// a delimiter (an opening parenthesis too, half- or full-width, as in
/// `A1(推奨): …`, 推奨 = recommended) or the end of the line (so `A1B`,
/// `A123`, `UTF8x` and a counter after the digits, as in `PC5列`, are not
/// IDs).
static ITEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[[:space:]]*(?:[-*+]|[0-9]+\.)[[:space:]]+(?:\*\*)?([A-Z]{1,3})([0-9]{1,2})(?:\*\*)?(?:[[:space:]:：.、。(（)）/]|$)",
    )
    .unwrap()
});

/// What is wrong with the numbers of the items of one letter series, when
/// they do not run 1, 2, … with more than one option. A single item that is
/// not number 1 is taken for a name.
fn wrong(letters: &str, numbers: &BTreeSet<u32>) -> Option<String> {
    let listed = numbers
        .iter()
        .map(|n| format!("{letters}{n}"))
        .collect::<Vec<_>>()
        .join("・");
    let first = *numbers.first()?;
    let last = *numbers.last()?;
    if numbers.len() == 1 {
        return (first == 1).then(|| format!("{listed} だけで、{letters}2 が無い"));
    }
    if first != 1 {
        return Some(format!("{listed} は {letters}1 から始まっていない"));
    }
    if numbers.len() as u32 == last {
        return None;
    }
    let gaps = (1..last)
        .filter(|n| !numbers.contains(n))
        .map(|n| format!("{letters}{n}"))
        .collect::<Vec<_>>()
        .join("・");
    Some(format!("{listed} は {gaps} が抜けている"))
}

/// For each letter series whose list items do not run 1, 2, … with more than
/// one option, the series and what is wrong with it. Words in `extra` (and
/// those label-undefined-guard skips) are not IDs.
fn uneven(text: &str, extra: &[String]) -> Vec<String> {
    // A skipped word (a product name such as `D1`) still counts when an item
    // of the same letters that is not skipped stands beside it: `D1` and
    // `D2` listed together are options.
    let mut series: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let mut held: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let mut paper: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for line in super::label::prose(text) {
        if let Some(c) = ITEM.captures(&line)
            && let Ok(n) = c[2].parse::<u32>()
        {
            let word = format!("{}{}", &c[1], &c[2]);
            let after = &line[c.get(2).map_or(0, |m| m.end())..];
            let target = if is_paper(&word, after) {
                &mut paper
            } else if skipped(&word) || extra.contains(&word) {
                &mut held
            } else {
                &mut series
            };
            target.entry(c[1].to_string()).or_default().insert(n);
        }
    }
    for (letters, numbers) in held {
        if let Some(listed) = series.get_mut(&letters) {
            listed.extend(numbers);
        }
    }
    let mut found = Vec::new();
    for (letters, numbers) in &series {
        let Some(why) = wrong(letters, numbers) else {
            continue;
        };
        // An option may read like a paper size (`A3 サイズを変える`): the
        // series is right too when such an item fills the gap.
        if let Some(sizes) = paper.get(letters)
            && wrong(letters, &(numbers | sizes)).is_none()
        {
            continue;
        }
        found.push(why);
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
    let found = uneven(&text, &skip_list());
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

    fn found(text: &str) -> Vec<String> {
        uneven(text, &[])
    }

    #[test]
    fn a_series_from_one_without_a_gap_passes() {
        assert!(found("- D1 進める\n- D2 戻す\n- D3 止める").is_empty());
        assert!(found("1. **A1** 案\n2. **A2** 案").is_empty());
        assert!(found("- E1 入れる\n- E2 入れない\n- G1 残す\n- G2 消す").is_empty());
        assert!(found("- A1(推奨): 案\n- A2: 案\n- A3: 案").is_empty());
        assert!(found("- **A1（推奨）**: 案\n- **A2**: 案").is_empty());
    }

    #[test]
    fn a_lone_option_or_a_number_carried_on_is_found() {
        assert_eq!(
            found("- E1 作る\n- A2 作り直す\n- A3 戻す"),
            ["A2・A3 は A1 から始まっていない", "E1 だけで、E2 が無い"]
        );
        assert_eq!(
            found("- K1 進める\n- K3 止める"),
            ["K1・K3 は K2 が抜けている"]
        );
    }

    #[test]
    fn ids_inside_sentences_code_and_quotes_are_not_items() {
        assert!(found("A1 で進める。E1 は入れた。").is_empty());
        assert!(found("```\n- E1 x\n```\n> - G1 y\n- `H1` z").is_empty());
        assert!(found("- UTF8x の扱い\n- A123 の版\n- PC5列の表").is_empty());
    }

    #[test]
    fn words_that_name_something_else_are_not_ids() {
        assert!(found("- UTF8 の扱い\n- F5 で読み込み直す\n- RQ2 の結果").is_empty());
        assert!(uneven("- EC2 で動かす", &["EC2".to_string()]).is_empty());
    }

    #[test]
    fn a_lone_item_not_numbered_1_is_a_name() {
        assert!(found("- R2 に保存する").is_empty());
        assert!(found("- PR12 を直した\n- T4 の GPU を使う").is_empty());
        assert!(found("- R2 に保存する\n- R2 の料金").is_empty());
        assert_eq!(found("- PR12 を直した\n- PR13 を直した").len(), 1);
    }

    #[test]
    fn a_paper_size_is_not_an_id() {
        assert!(found("- A3 用紙に印刷する\n- A4 用紙に印刷する").is_empty());
        assert!(found("- B4 サイズの紙\n- B5 で 2 ページ").is_empty());
        assert!(found("- A1 印刷する\n- A2 送る\n- A4 用紙を買う").is_empty());
        assert_eq!(
            found("- A3 作る\n- A4 戻す"),
            ["A3・A4 は A1 から始まっていない"]
        );
        assert_eq!(
            found("- A2 作る\n- A3 戻す\n- A5 用紙を買う"),
            ["A2・A3 は A1 から始まっていない"]
        );
        assert!(
            found("- A1 送る\n- A2 戻す\n- A3 サイズを変える\n- A4 色を変える").is_empty(),
            "an option that reads like paper still fills its place"
        );
    }

    #[test]
    fn a_skipped_word_beside_its_series_is_an_option() {
        let skip = ["D1".to_string()];
        assert!(uneven("- D1 作る\n- D2 戻す\n- D3 止める", &skip).is_empty());
        assert!(uneven("- D1 に置く", &skip).is_empty());
        assert_eq!(
            uneven("- D2 戻す\n- D3 止める", &skip),
            ["D2・D3 は D1 から始まっていない"]
        );
        assert!(found("- F1 作る\n- F2 戻す").is_empty());
    }
}
