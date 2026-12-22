//! The JSON a hook gets on stdin.

use serde_json::Value;

use crate::builtin::git_add_own::Asked;

/// `json` with each escaped surrogate that has no other half replaced by
/// U+FFFD. An escaped backslash before a `u` is text and stays.
fn without_half_pairs(json: &str) -> String {
    // The code of the `\uXXXX` that `text` starts with.
    let unit = |text: &str| {
        let hex = text.strip_prefix("\\u")?.get(..4)?;
        u32::from_str_radix(hex, 16).ok()
    };
    let mut out = String::with_capacity(json.len());
    let mut rest = json;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let taken = match unit(rest) {
            Some(0xd800..=0xdbff) if matches!(unit(&rest[6..]), Some(0xdc00..=0xdfff)) => 12,
            Some(0xd800..=0xdfff) => {
                out.push(char::REPLACEMENT_CHARACTER);
                rest = &rest[6..];
                continue;
            }
            _ => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
        };
        out.push_str(&rest[..taken]);
        rest = &rest[taken..];
    }
    out.push_str(rest);
    out
}

pub struct Input {
    pub raw: String,
    pub json: Value,
    /// Whether characters had to be replaced for the input to be read (see
    /// [`Input::from_bytes`]), so that its text is not quite the text sent.
    pub repaired: bool,
    /// What git said of files while the checks ran on this input.
    pub(crate) asked: Asked,
}

impl Input {
    pub fn parse(raw: &str) -> Option<Self> {
        let json = serde_json::from_str(raw).ok()?;
        Some(Self {
            raw: raw.to_string(),
            json,
            repaired: false,
            asked: Asked::default(),
        })
    }

    /// The input as it came on stdin. One damaged character in any field
    /// must not turn every rule off, so a byte order mark is passed over,
    /// and a byte that is not UTF-8 or half of an escaped surrogate pair
    /// (which a JSON reader refuses) is read as U+FFFD. None when it is not
    /// JSON even so.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let text = String::from_utf8_lossy(bytes);
        if let Some(mut input) = Self::parse(&text) {
            input.repaired = matches!(text, std::borrow::Cow::Owned(_));
            return Some(input);
        }
        let mut input = Self::parse(&without_half_pairs(&text))?;
        input.repaired = true;
        Some(input)
    }

    /// The value at a dotted path (`tool_input.command`), if present.
    pub fn get(&self, path: &str) -> Option<&Value> {
        path.split('.')
            .try_fold(&self.json, |value, key| value.get(key))
    }

    /// The value at `path` as `jq -r '.<path> // ""'` prints it: a string as
    /// it is, `null`, `false` or a missing value as "", anything else as JSON.
    pub fn text(&self, path: &str) -> String {
        match self.get(path) {
            None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        }
    }

    /// The first of `paths` that is not empty, as `.a // .b // ""` gives.
    pub fn first_text(&self, paths: &[String]) -> String {
        paths
            .iter()
            .map(|path| self.text(path))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
    }

    pub fn event(&self) -> String {
        self.text("hook_event_name")
    }

    pub fn tool(&self) -> String {
        self.text("tool_name")
    }

    pub fn cwd(&self) -> String {
        self.text("cwd")
    }

    pub fn command(&self) -> String {
        self.text("tool_input.command")
    }

    /// The text a tool printed, from `tool_response`: its string fields
    /// joined by lines when it is an object, as Bash's result differs by
    /// version.
    pub fn response_text(&self, fields: &[&str]) -> String {
        match self.get("tool_response") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(Value::Object(map)) => fields
                .iter()
                .filter_map(|field| map.get(*field).and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            Some(other) => other.to_string(),
        }
    }
}
