//! Stopping a call only the first time: which keys were seen is kept as
//! empty files named by the sha1 of the key, in a folder given by an
//! environment variable (for tests), else under the temporary folder.

use std::fs;
use std::path::{Path, PathBuf};

use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::text::windows_path;

/// `$<var>` when set, else `<temp>/<name>`.
pub fn state_dir(var: &str, name: &str) -> PathBuf {
    match std::env::var(var) {
        Ok(dir) if !dir.is_empty() => PathBuf::from(windows_path(&dir)),
        _ => std::env::temp_dir().join(name),
    }
}

/// Whether `key` is seen for the first time in `dir`; remembers it. Without
/// a place to remember it, a stop would come back every time, so that
/// counts as seen.
pub fn first_time(dir: &PathBuf, key: &str) -> bool {
    let hash = sha1_smol::Sha1::from(key.as_bytes()).digest().to_string();
    let mark = dir.join(&hash[..16]);
    !mark.exists() && fs::create_dir_all(dir).is_ok() && fs::write(&mark, "").is_ok()
}

/// Forgets that `key` was seen in `dir`; whether it was.
pub fn forget(dir: &Path, key: &str) -> bool {
    let hash = sha1_smol::Sha1::from(key.as_bytes()).digest().to_string();
    fs::remove_file(dir.join(&hash[..16])).is_ok()
}

/// What `deny-once` gives for `message`: a stop the first time (`first`),
/// the message as a note after, so that the same call goes through when
/// sent again. A note reaches Claude only with the tool's result, so a rule
/// about something that cannot be taken back stops the first call instead.
pub fn denied_once(id: &str, first: bool, message: &str) -> Finding {
    if first {
        Finding::new(
            id,
            Kind::Deny,
            format!(
                "{message}(一度だけブロックした。このまま続行するなら、同じ操作を再実行すれば通る)"
            ),
        )
    } else {
        Finding::new(id, Kind::Context, message)
    }
}

/// `deny-once` for a built-in check, as a rule of the same id with the
/// default `once_per` reads it: once per session, rule and `text`, kept in
/// the same place (`$RULE_ONCE_STATE_DIR`, else `claude-rule-once` in the
/// temporary folder), so that a rule file and a check of one id do not
/// stop the same call twice.
pub fn deny_once(input: &Input, id: &str, text: &str, message: &str) -> Finding {
    let dir = state_dir("RULE_ONCE_STATE_DIR", "claude-rule-once");
    let key = format!("{}\n{id}\n{text}", input.text("session_id"));
    denied_once(id, first_time(&dir, &key), message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("state");
        assert!(first_time(&dir, "s\na"));
        assert!(!first_time(&dir, "s\na"));
        assert!(first_time(&dir, "s\nb"));
    }
}
