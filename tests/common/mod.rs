//! Shared by the test files.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// A part of a session's name that no earlier run had. What the checks
/// remember of a session stays in the temporary folder after a run, and the
/// process id alone comes back: a run given the id of an earlier one would
/// find that one's files.
pub fn run_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        format!("{}-{nanos}", std::process::id())
    })
}
