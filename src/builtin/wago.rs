//! wago-verb-reminder (PreToolUse).
//!
//! In Japanese written for other people, notes the verbs that are not
//! Sino-Japanese compounds (和語の動詞: 要る・確かめる・足す), so that saying
//! them with a compound (必要・確認・追加) can be weighed, and phrases that
//! make the text read as machine-written or translated from English
//! (phrases.rs). Replacing them is not asked for. It looks at:
//! - text typed into a page or sent as a message (form_input and computer
//!   of claude-in-chrome, beeper's send_message),
//! - text written with Write or Edit into a README or an HTML file of a
//!   public repository (src/public_repo.rs),
//! - text written with Write or Edit into a document an agent reads
//!   (`for_agents`: CLAUDE.md, AGENTS.md, SKILL.md, a `.md` or `.toml`
//!   file under a `.claude` folder, and any file under a folder named in
//!   `$YHOOKY_AGENT_DOC_DIRS`), public or not. An agent takes up the words
//!   of what it reads in what it writes, so these words reach the text that
//!   goes out later, and
//! - the title and body of a PR or a release that gh creates or edits in a
//!   public repository: the title, body and notes given in the command
//!   (inline or in a heredoc), and the files it names with `--body-file`,
//!   `--notes-file` or `-F`.
//!
//! The text is split into words with UniDic (lindera); a word counts when
//! its part of speech is 動詞 and its word type (語種) is 和, unless its
//! lexeme is a helper that grammar asks for (為る in 確認する, 有る, 居る,
//! 置く, 因る in によって). The dictionary is read only when a text gets
//! that far: from `$YHOOKY_UNIDIC_DIR`, else the `unidic` folder beside the
//! executable (built by examples/build_unidic.rs). Without it no verbs are
//! noted; the phrases still are.
//!
//! A note reaches Claude with the tool's result, after a message has gone
//! out or a PR has been made, so the calls that may send or publish (a
//! message, a click or a key in a page, gh) are stopped once per session
//! and text instead; the same call sent again goes through. Which were
//! stopped is kept as empty files in
//! `$WAGO_GUARD_STATE_DIR`, else `<temp>/claude-wago-verb`. Typing into a
//! field (form_input) and writing a file can still be revised, so there it
//! only notes. A script run in a page (javascript_tool) is code, mostly
//! reading the page, and its Japanese strings are search words rather than
//! prose (くらうど was split into 食らう and stopped, 2026-10-16), so it is
//! left out.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::avoid_words::Entry;
#[cfg(test)]
use super::post_push::runs;
use super::public_writing::{GH_REPO, dialect_of, gh_dir, public_repo_of_command};
use super::{morph, phrases};
use crate::docs;
use crate::input::Input;
use crate::output::{Finding, Kind};
use crate::shell::{Dialect, split_here_strings, split_heredocs};
use crate::text::windows_path;

const ID: &str = "wago-verb-reminder";
/// The verb table's name in the docs folder (`verb_table`).
const VERB_TABLE: &str = "wago-verbs.tsv";

/// Tools that put text into a page or a message.
static TYPING_TOOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(mcp__claude-in-chrome__(form_input|computer)|mcp__beeper__send_message)$")
        .unwrap()
});
/// Of those, the ones that may send what they type.
static SENDING_TOOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(mcp__claude-in-chrome__computer|mcp__beeper__send_message)$").unwrap()
});
const TYPING_FIELDS: [&str; 2] = ["tool_input.value", "tool_input.text"];

/// gh commands that publish text: a PR or a release, made or edited.
static PUBLISH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(^|[^[:alnum:]_-])gh{GH_REPO}[[:space:]]+(pr|release)[[:space:]]+(create|edit)([[:space:]]|$)",
    ))
    .unwrap()
});
/// A title, body or notes given to such a command, inline or as a file.
static TEXT_FLAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(^|\s)(--title|-t|--body|-b|--notes|-n|--body-file|--notes-file|-F)(=|\s+)("(?:[^"\\]|\\.)*"|'[^']*'|[^\s;|&)]+)"#,
    )
    .unwrap()
});
const FILE_FLAGS: [&str; 3] = ["--body-file", "--notes-file", "-F"];

/// Lexemes left out: helpers that grammar asks for, not word choices.
/// 成る・出来る・言う are counted.
const HELPERS: [&str; 5] = ["為る", "有る", "居る", "置く", "因る"];

/// At most this many words are listed.
const LIMIT: usize = 15;

static JAPANESE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Hiragana}\p{Han}]").unwrap());
static MD_FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)```.*?(```|$)").unwrap());
static MD_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`[^`\n]*`").unwrap());
static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://\S+").unwrap());
static HTML_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<!--.*?-->|<script\b.*?</script>|<style\b.*?</style>").unwrap()
});
static HTML_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());

/// One word as UniDic describes it.
pub struct Word<'a> {
    pub pos: &'a str,
    pub lexeme: &'a str,
    pub base: &'a str,
    pub word_type: &'a str,
}

/// The base forms of the words to note, each once, in order.
pub fn pick<'a>(words: impl IntoIterator<Item = Word<'a>>) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in words {
        if word.pos != "動詞" || word.word_type != "和" || HELPERS.contains(&word.lexeme) {
            continue;
        }
        let shown = if word.base.is_empty() || word.base == "*" {
            word.lexeme
        } else {
            word.base
        };
        if !found.iter().any(|f| f == shown) {
            found.push(shown.to_string());
        }
    }
    found
}

/// The prose of a file's text: code, URLs and markup left out.
fn prose(path: &str, text: &str) -> String {
    let lower = path.to_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        let text = HTML_BLOCK.replace_all(text, " ");
        HTML_TAG.replace_all(&text, " ").into_owned()
    } else {
        let text = MD_FENCE.replace_all(text, " ");
        let text = MD_CODE.replace_all(&text, " ");
        URL.replace_all(&text, " ").into_owned()
    }
}

/// Whether a file is a document for people: a README, or an HTML page.
fn for_people(path: &str) -> bool {
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.starts_with("readme") || name.ends_with(".html") || name.ends_with(".htm")
}

/// Whether `path` is one of the word tables (avoid-words, verbs), which list
/// the words they note. Both sides are resolved first, since a table may be
/// reached through a symbolic link while the edit names the real file.
fn is_table(path: &str) -> bool {
    let path = PathBuf::from(windows_path(&path.replace('\\', "/")));
    let same = |table: PathBuf| match (std::fs::canonicalize(&table), std::fs::canonicalize(&path))
    {
        (Ok(a), Ok(b)) => a == b,
        _ => {
            let norm = |p: &Path| p.to_string_lossy().replace('\\', "/").to_lowercase();
            norm(&table) == norm(&path)
        }
    };
    [super::avoid_words::table_file(), verb_table_file()]
        .into_iter()
        .flatten()
        .any(same)
}

/// The folders named in `$YHOOKY_AGENT_DOC_DIRS` (separated as PATH is:
/// `;` on Windows), as lowercase paths with `/` and a trailing `/`.
fn agent_doc_dirs() -> Vec<String> {
    let Some(value) = std::env::var_os("YHOOKY_AGENT_DOC_DIRS") else {
        return Vec::new();
    };
    std::env::split_paths(&value)
        .map(|dir| dir.to_string_lossy().trim().to_string())
        .filter(|dir| !dir.is_empty())
        .map(|dir| {
            let dir = super::avoid_words::expand(&dir);
            let dir = dir.to_string_lossy().replace('\\', "/").to_lowercase();
            format!("{}/", dir.trim_end_matches('/'))
        })
        .collect()
}

/// Whether a file is a document an agent reads: CLAUDE.md, AGENTS.md or
/// SKILL.md, a `.md` or `.toml` file under a `.claude` folder (docs, skills,
/// agents, hook rules), or a file under one of `dirs`.
fn for_agents(path: &str, dirs: &[String]) -> bool {
    let path = windows_path(&path.replace('\\', "/"))
        .replace('\\', "/")
        .to_lowercase();
    let name = path.rsplit('/').next().unwrap_or("");
    if matches!(name, "claude.md" | "agents.md" | "skill.md") {
        return true;
    }
    if (name.ends_with(".md") || name.ends_with(".toml"))
        && (path.contains("/.claude/") || path.starts_with(".claude/"))
    {
        return true;
    }
    dirs.iter().any(|dir| path.starts_with(dir.as_str()))
}

/// The verb table's path: `$WAGO_VERBS_FILE`, else the one in the docs folder.
fn verb_table_file() -> Option<PathBuf> {
    match std::env::var("WAGO_VERBS_FILE") {
        Ok(file) if !file.trim().is_empty() => Some(super::avoid_words::expand(&file)),
        _ => {
            let dir = std::env::var("YHOOKY_DOCS_DIR").ok()?;
            (!dir.trim().is_empty()).then(|| super::avoid_words::expand(&dir).join(VERB_TABLE))
        }
    }
}

/// The verb table: `$WAGO_VERBS_FILE`, else `wago-verbs.tsv` in the docs
/// folder. Same format as the avoid-words table (verb, what to say instead,
/// note, exceptions); the verb is matched by lexeme, so one line covers its
/// inflected forms and kana spelling. Empty when there is none.
fn verb_table() -> Vec<Entry> {
    let Some(path) = verb_table_file() else {
        return Vec::new();
    };
    match std::fs::read(&path) {
        Ok(bytes) => super::avoid_words::parse(&String::from_utf8_lossy(&bytes)),
        Err(_) => Vec::new(),
    }
}

/// The verbs of `text` to note, or None without a dictionary. With a verb
/// table, only the verbs in it, each shown with what to say instead;
/// without one, every native verb.
fn analyze(text: &str, table: &[Entry]) -> Option<Vec<String>> {
    let words = morph::tokens(text)?;
    if table.is_empty() {
        return Some(pick(words.iter().map(|w| Word {
            pos: &w.pos,
            lexeme: &w.lexeme,
            base: &w.base,
            word_type: &w.word_type,
        })));
    }
    let mut found: Vec<String> = Vec::new();
    for entry in table {
        let hit = words
            .iter()
            .find(|w| w.pos == "動詞" && (w.lexeme == entry.word || w.base == entry.word));
        if let Some(w) = hit {
            let shown = if w.base.is_empty() || w.base == "*" {
                &w.lexeme
            } else {
                &w.base
            };
            found.push(if entry.instead.is_empty() {
                shown.to_string()
            } else {
                format!("{shown} → {}", entry.instead)
            });
        }
    }
    Some(found)
}

/// What a gh command publishes, each piece on lines of its own: the
/// heredoc bodies in the command (a body is often given as `--body
/// "$(cat <<'EOF' ...)"`), or the here-strings of PowerShell, the title, body and notes given after `gh`, and
/// the files named there (relative ones from `dir`; `-` is standard input
/// and not read).
fn published_text(command: &str, dir: &Path, dialect: Dialect) -> String {
    let (rest, mut pieces) = match dialect {
        Dialect::PowerShell => split_here_strings(command),
        Dialect::Bash => split_heredocs(command),
    };
    let from = PUBLISH.find(&rest).map_or(0, |m| m.start());
    for caps in TEXT_FLAG.captures_iter(&rest[from..]) {
        let value = &caps[4];
        let value = match value.chars().next() {
            Some('"') => value[1..value.len() - 1].replace("\\\"", "\""),
            Some('\'') => value[1..value.len() - 1].to_string(),
            _ => value.to_string(),
        };
        if !FILE_FLAGS.contains(&&caps[2]) {
            pieces.push(value);
            continue;
        }
        if value == "-" {
            continue;
        }
        let path = PathBuf::from(windows_path(&value));
        let path = if path.is_absolute() {
            path
        } else {
            dir.join(path)
        };
        if let Ok(body) = std::fs::read_to_string(&path) {
            pieces.push(body);
        }
    }
    pieces.join("\n")
}

/// Text this call puts out for other people.
pub(super) struct Outgoing {
    pub(super) text: String,
    /// Whether the call may send or publish it, past revising.
    pub(super) sends: bool,
    /// Whether it is a document an agent reads (`for_agents`) rather than
    /// text for people.
    pub(super) for_agents: bool,
}

/// The text to look at, if this call writes Japanese for other people.
/// avoid-words-reminder looks at the same text.
pub(super) fn outgoing_text(input: &Input) -> Option<Outgoing> {
    // `yhooky text-lint`: a file read as text to be sent, wherever it is.
    if input.event() == crate::text_lint::EVENT {
        let path = input.text("tool_input.file_path");
        return Some(Outgoing {
            text: prose(&path, &input.text("tool_input.content")),
            sends: false,
            for_agents: false,
        });
    }
    let tool = input.tool();
    if TYPING_TOOL.is_match(&tool) {
        let fields: Vec<String> = TYPING_FIELDS.iter().map(|f| f.to_string()).collect();
        return Some(Outgoing {
            text: input.first_text(&fields),
            sends: SENDING_TOOL.is_match(&tool),
            for_agents: false,
        });
    }
    if tool == "Bash" || tool == "PowerShell" {
        let command = input.command();
        let dialect = dialect_of(&tool);
        if !crate::shell::runs_in(&PUBLISH, &command, dialect) {
            return None;
        }
        let cwd = input.cwd();
        let dir = windows_path(&gh_dir(&command, &cwd, dialect));
        let text = published_text(&command, Path::new(&dir), dialect);
        if !JAPANESE.is_match(&text) {
            return None;
        }
        // Looked up only now: it may run `gh`.
        public_repo_of_command(&command, &cwd, dialect)?;
        return Some(Outgoing {
            text: prose("body.md", &text),
            sends: true,
            for_agents: false,
        });
    }
    if tool != "Write" && tool != "Edit" {
        return None;
    }
    let path = input.text("tool_input.file_path");
    // A word table lists the words it notes; writing it is not using them.
    if is_table(&path) {
        return None;
    }
    let agents = for_agents(&path, &agent_doc_dirs());
    if !agents && !for_people(&path) {
        return None;
    }
    let text = match tool.as_str() {
        "Write" => input.text("tool_input.content"),
        _ => input.text("tool_input.new_string"),
    };
    if !JAPANESE.is_match(&text) {
        return None;
    }
    // Looked up only now: it may run `gh`.
    if !agents && !crate::public_repo::is_public(Path::new(&windows_path(&path.replace('\\', "/"))))
    {
        return None;
    }
    Some(Outgoing {
        text: prose(&path, &text),
        sends: false,
        for_agents: agents,
    })
}

/// Where the text is, as a note names it.
fn place(for_agents: bool) -> &'static str {
    if for_agents {
        "agent が読む文書(CLAUDE.md・SKILL.md・.claude 配下の文書など)"
    } else {
        "外部向けの日本語の文"
    }
}

/// Why the words of a document an agent reads matter; said once, after
/// the notes.
const AGENT_WHY: &str = "読んだ agent は、文書の語を自分の出力に使う。外部向けの文に使ってほしい語で書く。規則の例として挙げた語は残してよい。";

/// The note on native verbs, if any are found.
fn verb_note(text: &str, for_agents: bool) -> Option<String> {
    let table = verb_table();
    let mut words = analyze(text, &table)?;
    if words.is_empty() {
        return None;
    }
    let place = place(for_agents);
    if !table.is_empty() {
        return Some(format!(
            "{place}に、言い換えを検討する動詞がある(表 {VERB_TABLE}。活用した形・かな書きも含む): {}。置き換えは任意。",
            words.join("、")
        ));
    }
    let more = words.len().saturating_sub(LIMIT);
    words.truncate(LIMIT);
    let rest = if more > 0 {
        format!(" ほか {more} 語")
    } else {
        String::new()
    };
    // The rule numbers belong to the document, so they go with its pointer.
    let axis = match docs::path("external-japanese.md") {
        Some(path) => format!("規則1(具体的な語を選ぶ)とは別の観点({path} の規則19)。"),
        None => "具体的な語を選ぶこととは別の観点。".to_string(),
    };
    Some(format!(
        "{place}に、熟語でない動詞(和語)がある: {}{rest}。熟語で表現するほうが伝わるかを再検討する。置き換えは任意。{axis}",
        words.join("・")
    ))
}

/// The note on phrases, if any are found.
fn phrase_note(text: &str, for_agents: bool) -> Option<String> {
    let found = phrases::notes(text);
    if found.is_empty() {
        return None;
    }
    let lines: String = found.iter().map(|line| format!("\n- {line}")).collect();
    let place = place(for_agents);
    Some(format!(
        "{place}に、見直す表現がある。修正するかは文脈で判断する。{lines}"
    ))
}

pub fn run(input: &Input) -> Vec<Finding> {
    if !matches!(
        input.event().as_str(),
        "PreToolUse" | crate::text_lint::EVENT
    ) {
        return Vec::new();
    }
    let Some(Outgoing {
        text,
        sends,
        for_agents,
    }) = outgoing_text(input)
    else {
        return Vec::new();
    };
    if !JAPANESE.is_match(&text) {
        return Vec::new();
    }
    let notes: Vec<String> = [verb_note(&text, for_agents), phrase_note(&text, for_agents)]
        .into_iter()
        .flatten()
        .collect();
    if notes.is_empty() {
        return Vec::new();
    }
    let mut note = notes.join("\n");
    if for_agents {
        note = format!("{note}\n{AGENT_WHY}");
    }
    let stop = sends && first_time(&input.text("session_id"), &text);
    let finding = if stop {
        Finding::new(
            ID,
            Kind::Deny,
            format!(
                "{note}\n送信・公開した文は、後で修正しても相手に届いたものが残るので、その前に一度ブロックした。このまま続行するなら、同じ操作を再実行すれば通る。"
            ),
        )
    } else {
        Finding::new(ID, Kind::Context, note)
    };
    vec![finding]
}

/// Whether this session sends `text` for the first time; remembers it.
fn first_time(session: &str, text: &str) -> bool {
    let dir = crate::once::state_dir("WAGO_GUARD_STATE_DIR", "claude-wago-verb");
    crate::once::first_time(&dir, &format!("{session}\n{text}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word<'a>(pos: &'a str, lexeme: &'a str, base: &'a str, word_type: &'a str) -> Word<'a> {
        Word {
            pos,
            lexeme,
            base,
            word_type,
        }
    }

    #[test]
    fn picks_native_verbs_once() {
        let words = vec![
            word("動詞", "要る", "要る", "和"),
            word("名詞", "確認", "確認", "漢"),
            word("動詞", "為る", "為る", "和"),
            word("動詞", "確かめる", "確かめる", "和"),
            word("動詞", "要る", "要る", "和"),
            word("動詞", "因る", "因る", "和"),
            word("動詞", "見付かる", "見つかる", "和"),
            word("動詞", "ドライブる", "*", "混"),
        ];
        assert_eq!(pick(words), vec!["要る", "確かめる", "見つかる"]);
    }

    #[test]
    fn keeps_prose_only() {
        let md =
            "説明を足す。\n```sh\nls を要る\n```\n`確かめる` と https://example.com/足す を見る";
        let text = prose("README.md", md);
        assert!(text.contains("説明を足す"));
        assert!(!text.contains("要る") && !text.contains("確かめる") && !text.contains("example"));
        let html = "<p>ボタンを押す</p><script>const a = '書く';</script><!-- 消す -->";
        let text = prose("index.html", html);
        assert!(text.contains("ボタンを押す"));
        assert!(!text.contains("書く") && !text.contains("消す"));
    }

    #[test]
    fn chooses_documents_for_people() {
        for path in [
            "README.md",
            "docs/readme.ja.md",
            "C:/x/site/index.html",
            "a.HTM",
        ] {
            assert!(for_people(path), "{path}");
        }
        for path in [
            "CLAUDE.md",
            "claude/docs/git.md",
            "skills/x/SKILL.md",
            "src/main.rs",
        ] {
            assert!(!for_people(path), "{path}");
        }
    }

    #[test]
    fn chooses_documents_for_agents() {
        let dirs = vec!["c:/work/dotfiles/claude/".to_string()];
        for path in [
            "CLAUDE.md",
            "C:\\work\\x\\AGENTS.md",
            "/c/x/skills/y/SKILL.md",
            "C:\\Users\\u\\.claude\\docs\\git.md",
            "/c/repo/.claude/hooks/rules/project.toml",
            ".claude/agents/a.md",
            "C:\\Work\\dotfiles\\claude\\docs\\bash.md",
            "/c/work/dotfiles/claude/hooks/rules/common.toml",
        ] {
            assert!(for_agents(path, &dirs), "{path}");
        }
        for path in [
            "README.md",
            "C:\\Users\\u\\.claude\\settings.json",
            "C:\\Work\\dotfiles\\claude-old\\x.md",
            "C:\\Work\\dotfiles\\README.md",
            "src/main.rs",
        ] {
            assert!(!for_agents(path, &dirs), "{path}");
        }
    }

    #[test]
    fn notes_a_document_for_agents_as_one() {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "session_id": "s",
            "tool_input": {
                "file_path": "C:\\Users\\u\\.claude\\docs\\x.md",
                "new_string": "結論から言うと、動く。",
            },
        });
        let found = run(&Input::parse(&raw.to_string()).unwrap());
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(matches!(found[0].kind, Kind::Context));
        assert!(
            found[0].message.contains("agent が読む文書"),
            "{}",
            found[0].message
        );
    }

    #[test]
    fn tells_sending_tools_apart() {
        assert!(!TYPING_TOOL.is_match("mcp__claude-in-chrome__javascript_tool"));
        for tool in [
            "mcp__beeper__send_message",
            "mcp__claude-in-chrome__computer",
        ] {
            assert!(
                TYPING_TOOL.is_match(tool) && SENDING_TOOL.is_match(tool),
                "{tool}"
            );
        }
        assert!(TYPING_TOOL.is_match("mcp__claude-in-chrome__form_input"));
        assert!(!SENDING_TOOL.is_match("mcp__claude-in-chrome__form_input"));
        assert!(!TYPING_TOOL.is_match("mcp__claude-in-chrome__navigate"));
    }

    #[test]
    fn reads_what_gh_publishes() {
        for command in [
            "gh pr create --title t --body b",
            "cd x && gh release edit v1 --notes-file n.md",
            "gh pr edit 3 -F body.md",
            "gh -R o/r pr create --title t",
            "gh --repo=o/r release edit v1",
            "gh --repo 'o/r' pr edit 3",
        ] {
            assert!(runs(&PUBLISH, command), "{command}");
        }
        for command in [
            "gh pr view 3",
            "gh release list",
            "echo 'gh pr create'",
            "gh -R o/r pr view 3",
            "gh -R pr create",
        ] {
            assert!(!runs(&PUBLISH, command), "{command}");
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("body.md"), "本文の文。").unwrap();
        std::fs::write(dir.path().join("n.md"), "ノートの文。").unwrap();
        let text = published_text(
            "grep -F x y && gh pr create --title 題 --body-file body.md && gh release create v1 --notes-file=\"n.md\" -F -",
            dir.path(),
            Dialect::Bash,
        );
        assert_eq!(text, "題\n本文の文。\nノートの文。");
        let text = published_text(
            "gh pr create -t \"重要なのは速さ\" -b '結論から言うと、動く。'",
            dir.path(),
            Dialect::Bash,
        );
        assert_eq!(text, "重要なのは速さ\n結論から言うと、動く。");
        let text = published_text(
            "gh pr create --title \"題 \\\"a\\\"\" --body \"$(cat <<'EOF'\n本文に \"引用\" がある。\nEOF\n)\"",
            dir.path(),
            Dialect::Bash,
        );
        assert!(text.contains("本文に \"引用\" がある。"), "{text}");
        assert!(text.contains("題 \"a\""), "{text}");
        // The folder that relative files are read from, too.
        assert_eq!(
            gh_dir("cd /d/x && gh -R \"o/r\" pr create", "/c/a", Dialect::Bash),
            gh_dir("cd /d/x && gh pr create", "/c/a", Dialect::Bash),
        );
        // A PowerShell here-string.
        for command in [
            "gh pr create --title 題 --body @'\n本文の \"文\"。\n二行目。\n'@",
            "$b = @\"\r\n本文の \"文\"。\n二行目。\n\"@\r\ngh -R o/r pr create -t '題' -b $b",
        ] {
            let text = published_text(command, dir.path(), Dialect::PowerShell);
            assert!(text.contains("本文の \"文\"。\n二行目。"), "{text}");
            assert!(text.contains("題"), "{text}");
            assert!(!text.contains("@"), "{text}");
        }
        let notes = phrases::notes(&published_text(
            "gh pr create --title \"重要なのは速さ\" --body \"結論から言うと、動く。いかがでしたか\"",
            dir.path(),
            Dialect::Bash,
        ));
        assert!(
            notes
                .join("")
                .contains("重要なのは・結論から言うと・いかがでしたでしょうか"),
            "{notes:?}"
        );
    }

    /// The phrase is found without a dictionary, the verb only with one.
    #[test]
    fn stops_a_send_once() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: only this test reads the variable.
        unsafe { std::env::set_var("WAGO_GUARD_STATE_DIR", dir.path()) };
        let call = |tool: &str| {
            let text = "結果を確かめる。いかがでしたでしょうか。";
            let raw = serde_json::json!({
                "hook_event_name": "PreToolUse",
                "tool_name": tool,
                "session_id": "s",
                "tool_input": { "text": text, "value": text },
            });
            run(&Input::parse(&raw.to_string()).unwrap())
        };
        let kinds = |found: Vec<Finding>| {
            found
                .iter()
                .map(|f| matches!(f.kind, Kind::Deny))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(call("mcp__beeper__send_message")),
            vec![true],
            "first send"
        );
        assert_eq!(
            kinds(call("mcp__beeper__send_message")),
            vec![false],
            "sent again"
        );
        assert_eq!(
            kinds(call("mcp__claude-in-chrome__form_input")),
            vec![false],
            "typing only"
        );
    }

    /// Runs only with a dictionary: YHOOKY_UNIDIC_DIR=<dir built by
    /// examples/build_unidic.rs> cargo test.
    #[test]
    fn analyzes_with_the_dictionary() {
        if morph::dictionary_dir().is_none() || std::env::var("YHOOKY_UNIDIC_DIR").is_err() {
            eprintln!("skipped: set YHOOKY_UNIDIC_DIR to run");
            return;
        }
        let text = "設定を確認する。足りない項目を足して、結果を確かめる。条件によって違う。";
        let words = analyze(text, &[]).unwrap();
        assert!(words.contains(&"足す".to_string()), "{words:?}");
        assert!(words.contains(&"確かめる".to_string()), "{words:?}");
        assert!(
            !words
                .iter()
                .any(|w| w == "為る" || w == "する" || w == "因る" || w == "よる"),
            "{words:?}"
        );
        // With a table, only its verbs, in any form, with what to say instead.
        let table = super::super::avoid_words::parse("確かめる\t確認する\n要る\t必要\n");
        let words = analyze("結果をたしかめた。足りない項目を足す。", &table).unwrap();
        assert_eq!(words, vec!["たしかめる → 確認する".to_string()]);
    }
}
