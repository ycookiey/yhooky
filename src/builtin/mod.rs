//! Checks a pattern cannot express: they parse quoting, look at files or
//! read the transcript. A rule file turns each on by name (`builtins`).

use std::fs;

use crate::home;
use crate::input::Input;
use crate::output::Finding;

pub mod askuser;
pub mod avoid_words;
pub mod commit_pathspec;
pub mod cut_trunc;
pub mod git_add_own;
pub mod head_trunc;
pub mod heredoc_size;
pub mod label;
pub mod label_reply;
pub mod label_series;
pub mod label_undefined;
pub mod language;
pub mod morph;
pub mod other_repo_rules;
pub mod pending_marker;
pub mod phrases;
pub mod post_push;
pub mod private_words;
pub mod public_writing;
pub mod push_check;
pub mod python_empty_heredoc;
pub mod rm_junction;
mod script_files;
pub mod sendfile;
pub(crate) mod shell_edits;
pub mod stage_own_edit;
pub mod turn_state;
pub mod wago;

type Check = fn(&Input) -> Vec<Finding>;

/// Every built-in check, by the name a rule file uses.
pub const ALL: [(&str, Check); 24] = [
    ("rm-junction-guard", rm_junction::run),
    ("askuser-label-guard", askuser::run),
    ("sendfile-to-ysidepaney", sendfile::run),
    ("stage-own-edit-reminder", stage_own_edit::run),
    ("git-add-own-check", git_add_own::run),
    ("push-check-reminder", push_check::run),
    ("post-push-reminder", post_push::run),
    ("head-truncation-reminder", head_trunc::run),
    ("cut-truncation-reminder", cut_trunc::run),
    ("label-guard", label::run),
    ("label-undefined-guard", label_undefined::run),
    ("label-series-guard", label_series::run),
    ("label-reply-guard", label_reply::run),
    ("language-guard", language::run),
    ("turn-state", turn_state::run),
    ("wago-verb-reminder", wago::run),
    ("avoid-words-reminder", avoid_words::run),
    ("private-word-guard", private_words::run),
    ("heredoc-size-guard", heredoc_size::run),
    ("public-repo-writing-reminder", public_writing::run),
    ("pending-marker-reminder", pending_marker::run),
    ("python-empty-heredoc-guard", python_empty_heredoc::run),
    ("commit-pathspec-guard", commit_pathspec::run),
    ("other-repo-rules", other_repo_rules::run),
];

/// Built-in checks that were removed. A rule file written for an earlier
/// version may still list one: it is not a problem (the check is left out,
/// and `yhooky check` only notes it), so a rule file need not change in the
/// same step as the binary.
pub const RETIRED: [&str; 1] = ["backslash-shrink-guard"];

pub fn find(name: &str) -> Option<Check> {
    ALL.iter()
        .find(|(n, _)| *n == name)
        .map(|(_, check)| *check)
}

/// Saves the hook's input under ~/.claude/logs as `name`, to look into a
/// wrong block afterwards. Each block overwrites the last.
pub fn keep_input(input: &Input, name: &str) {
    let Some(dir) = home().map(|h| h.join(".claude").join("logs")) else {
        return;
    };
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::write(dir.join(name), &input.raw);
    }
}
