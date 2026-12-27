//! The files a command may change without naming them: those named in the
//! scripts it runs (a part of `shell_edits`).
//!
//! A script is read from the disk (`python fix.py`, `./fix.sh`), from a
//! heredoc that writes it in the same command (`cat > fix.py <<'EOF' …;
//! python fix.py`), or is the code an interpreter is given (`python -
//! <<'EOF'`, `node -e '…'`). Of its text, the string literals and the words
//! with an extension that name a file are taken, from the folder the part
//! runs in, the top of that folder's repository, the folders the same text
//! names, and the folders a script is given as arguments (`python fix.py
//! docs`, where the script writes `root / "plan.md"`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::git_add_own::{named_file, words};
use crate::repo::{Part, resolve};
use crate::text::windows_path;

/// How much of a script is read.
const MAX_BYTES: usize = 256 * 1024;
/// How many scripts and pieces of code are read for one command.
const MAX_TEXTS: usize = 8;
/// How many files are taken from the texts.
pub(super) const MAX_FOUND: usize = 60;
/// How many folders are listed and names looked up on the disk.
const MAX_LOOKS: usize = 1500;
/// How many folders named in a text paths are tried from.
const MAX_FOLDERS: usize = 6;

/// What a part does with a program that runs code.
#[derive(Default)]
struct Runs {
    /// The script file it names.
    script: Option<String>,
    /// Whether the part holds the code (`-c`, `-e`).
    inline: bool,
    /// Whether it reads the code from its input.
    stdin: bool,
}

#[derive(Clone, Copy)]
enum Language {
    Python,
    Node,
    Shell,
    Perl,
    Ruby,
}

/// What the program `head` starts runs, when it is one that runs code.
fn runs(head: &[String]) -> Option<Runs> {
    static PYTHON: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(py|pythonw?[0-9.]*)$").unwrap());
    static SCRIPT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\.(py|sh|bash|js|mjs|cjs|ts|mts|pl|rb)$").unwrap());
    let first = head.first()?;
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    let mut rest = head[1..].iter().map(String::as_str);
    let language = match name {
        "node" | "nodejs" | "tsx" | "ts-node" => Language::Node,
        "bun" => {
            if head.get(1).is_some_and(|word| word == "run") {
                rest.next();
            }
            Language::Node
        }
        "deno" => {
            if rest.next() != Some("run") {
                return None;
            }
            Language::Node
        }
        "npx" => {
            if rest.find(|word| !word.starts_with('-')) != Some("tsx") {
                return None;
            }
            Language::Node
        }
        "bash" | "sh" => Language::Shell,
        "perl" => Language::Perl,
        "ruby" => Language::Ruby,
        name if PYTHON.is_match(name) => Language::Python,
        // A script run by its own path.
        _ => {
            return (first.contains(['/', '\\']) && SCRIPT.is_match(first)).then(|| Runs {
                script: Some(first.clone()),
                ..Runs::default()
            });
        }
    };
    let mut found = Runs::default();
    while let Some(word) = rest.next() {
        // A redirection is no argument.
        if word.starts_with(['<', '>']) || word.starts_with("2>") {
            if word.ends_with(['<', '>']) {
                rest.next();
            }
            continue;
        }
        let code = match language {
            Language::Python => word == "-c",
            Language::Node => matches!(word, "-e" | "--eval" | "-p" | "--print"),
            // The shell's own reading of `-c` gives its commands.
            Language::Shell => false,
            Language::Perl => matches!(word, "-e" | "-E") || word.ends_with('e'),
            Language::Ruby => word == "-e",
        };
        if word.starts_with('-') && code {
            found.inline = true;
            return Some(found);
        }
        let takes_value = match language {
            Language::Python => matches!(word, "-X" | "-W"),
            Language::Node => matches!(word, "-r" | "--require" | "--import" | "--loader"),
            Language::Shell => matches!(word, "-o" | "+o"),
            Language::Perl => word == "-I",
            Language::Ruby => matches!(word, "-I" | "-r"),
        };
        if takes_value {
            rest.next();
        } else if word == "-" {
            break;
        } else if match language {
            // A module, and the shell's `-c`: no script of its own.
            Language::Python => word == "-m",
            Language::Shell => word.starts_with('-') && word.contains('c'),
            _ => false,
        } {
            return None;
        } else if !word.starts_with('-') {
            found.script = Some(word.to_string());
            return Some(found);
        }
    }
    found.stdin = true;
    Some(found)
}

/// The full path of `path` from `dir`, as one text for one file.
fn full(dir: &str, path: &str) -> String {
    let joined = windows_path(&resolve(dir, path).replace('\\', "/"));
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "." => {}
            ".." if parts.last().is_some_and(|last| !matches!(*last, "" | "..")) => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

/// The file a heredoc's command writes: `cat > f`, `cat >> f`, `tee f`. The
/// second value is whether it adds to the file.
fn written(head: &str) -> Option<(String, bool)> {
    static REDIRECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|\s)1?(>>?)\|?\s*("[^"]+"|'[^']+'|[^\s<>&|;"']+)"#).unwrap()
    });
    let words = words(head);
    let first = words.first()?;
    if first != "cat" && first != "tee" {
        return None;
    }
    if let Some(c) = REDIRECT.captures(head) {
        let file = c[2].trim_matches(['"', '\'']).to_string();
        return (file != "/dev/null").then(|| (file, &c[1] == ">>"));
    }
    let file = words[1..]
        .iter()
        .find(|word| !word.starts_with(['-', '<', '>']) && first == "tee")?;
    Some((file.clone(), words.iter().any(|word| word == "-a")))
}

/// The first [`MAX_BYTES`] of the file at `path`.
fn read(path: &str) -> Option<String> {
    // Asked before it is opened: opening a named pipe waits for a writer.
    if !fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Code a part runs.
struct Text<'a> {
    code: String,
    /// The folder the part runs in.
    dir: &'a str,
    /// What the script is given as arguments, which may name folders it
    /// writes under.
    given: Vec<String>,
}

impl<'a> Text<'a> {
    fn new(code: String, dir: &'a str) -> Self {
        Self {
            code,
            dir,
            given: Vec::new(),
        }
    }
}

/// The code the parts run.
fn texts(parts: &[Part]) -> Vec<Text<'_>> {
    // What the command writes with a heredoc, by the file's full path.
    let mut heredocs: HashMap<String, String> = HashMap::new();
    // The bodies given to `cat` without a file, which may pipe on.
    let mut piped: Vec<&str> = Vec::new();
    let mut texts: Vec<Text> = Vec::new();
    for part in parts {
        if texts.len() >= MAX_TEXTS {
            break;
        }
        let head = &part.run.text;
        let dir = part.dir.as_str();
        let bodies = part.run.heredocs();
        if let Some((file, adds)) = written(head)
            && !bodies.is_empty()
        {
            let path = full(dir, &file);
            let mut text = if adds {
                heredocs
                    .remove(&path)
                    .or_else(|| read(&path))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            for body in bodies {
                text.push('\n');
                text.push_str(&body.text);
            }
            heredocs.insert(path, text);
            continue;
        }
        let words = words(head);
        if words.first().is_some_and(|word| word == "cat") {
            piped.extend(bodies.iter().map(|body| body.text.as_str()));
            continue;
        }
        let Some(runs) = runs(&words) else {
            continue;
        };
        if runs.inline {
            texts.push(Text::new(head.clone(), dir));
        }
        if let Some(script) = &runs.script {
            let path = full(dir, script);
            if let Some(code) = heredocs.get(&path).cloned().or_else(|| read(&path)) {
                let given = words
                    .iter()
                    .skip_while(|word| *word != script)
                    .skip(1)
                    .filter(|word| !word.starts_with(['-', '<', '>']))
                    .cloned()
                    .collect();
                texts.push(Text { code, dir, given });
            }
        }
        texts.extend(bodies.iter().map(|body| Text::new(body.text.clone(), dir)));
        if runs.stdin && bodies.is_empty() {
            texts.extend(piped.drain(..).map(|body| Text::new(body.to_string(), dir)));
        }
    }
    texts
}

/// The string literals and then the path-like words of `text`, once each.
fn candidates(text: &str) -> Vec<&str> {
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"'([^'\n]{1,260})'|"([^"\n]{1,260})"|`([^`\n]{1,260})`"#).unwrap()
    });
    static WORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?:\b[A-Za-z]:)?[^\s'"`()<>|;:,=\[\]{}*?$、。「」]+\.[A-Za-z0-9]*[A-Za-z][A-Za-z0-9]*"#,
        )
        .unwrap()
    });
    let literals = LITERAL
        .captures_iter(text)
        .filter_map(|c| c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)))
        .map(|m| m.as_str());
    let words = WORD.find_iter(text).map(|m| m.as_str());
    let mut seen = HashSet::new();
    literals
        .chain(words)
        .filter(|found| !found.contains(['<', '>', '|', '*', '?', '"']) && !found.contains("://"))
        // A URL without its scheme, or a share: looking one up can wait for
        // the network.
        .filter(|found| !found.starts_with("//") && !found.starts_with(r"\\"))
        .filter(|found| seen.insert(*found))
        .collect()
}

/// What the looks on the disk found so far.
#[derive(Default)]
struct Looks {
    count: usize,
    /// The names in each folder asked about, in lower case; None when it
    /// cannot be listed. A text names hundreds of words that are no file,
    /// and one listing answers for all of those in a folder.
    listed: HashMap<String, Option<HashSet<String>>>,
    /// Whether each folder is in a repository.
    tracked: HashMap<String, bool>,
    /// The share (`//host/name`) the part runs in, when it runs in one.
    share: Option<String>,
}

/// The `//host/name` a path starts with.
fn share_of(path: &str) -> Option<String> {
    let mut parts = path.strip_prefix("//")?.split('/');
    Some(format!("//{}/{}", parts.next()?, parts.next()?))
}

impl Looks {
    /// Whether the folder above `path` holds its last name, in any case.
    fn holds(&mut self, path: &str) -> bool {
        // A look-up on another machine can use up the hook's time, and a
        // text names such paths without meaning a file (`url=//host/x`).
        if path.starts_with("//") && share_of(path) != self.share {
            return false;
        }
        // A folder may be named with a slash after it (`D = 'docs/'`).
        let Some((parent, name)) = path.trim_end_matches('/').rsplit_once('/') else {
            return false;
        };
        if !self.listed.contains_key(parent) {
            if self.count >= MAX_LOOKS {
                return false;
            }
            self.count += 1;
            // `C:` alone is the drive's current folder, not its root.
            let names = fs::read_dir(format!("{parent}/")).ok().map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                    .collect()
            });
            self.listed.insert(parent.to_string(), names);
        }
        self.listed[parent]
            .as_ref()
            .is_some_and(|names| names.contains(&name.to_lowercase()))
    }

    /// Takes one from the looks left, if any is.
    fn look(&mut self) -> bool {
        let left = self.count < MAX_LOOKS;
        self.count += usize::from(left);
        left
    }

    fn folder(&mut self, path: &str) -> bool {
        self.holds(path) && self.look() && Path::new(path).is_dir()
    }

    /// Whether `path` is a file in a repository.
    fn file(&mut self, path: &str) -> bool {
        if !(self.holds(path) && self.look() && Path::new(path).is_file()) {
            return false;
        }
        let Some((parent, _)) = path.rsplit_once('/') else {
            return false;
        };
        *self
            .tracked
            .entry(parent.to_string())
            .or_insert_with(|| top_of(parent).is_some())
    }
}

/// The nearest folder at or above `dir` with a `.git` entry.
fn top_of(dir: &str) -> Option<String> {
    Path::new(dir)
        .ancestors()
        .find(|folder| folder.join(".git").exists())
        .map(|folder| folder.to_string_lossy().replace('\\', "/"))
}

/// The folders `text` names: literals, and what is set or gone to without
/// quotes (`D=docs`, `cd docs`).
fn folders(
    dir: &str,
    top: Option<&str>,
    found: &[&str],
    text: &str,
    looks: &mut Looks,
) -> Vec<String> {
    static SET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)(?:\b[A-Za-z_]\w*=|(?:^|[;&|]\s*)cd\s+)([^\s'";$&|()<>]+)"#).unwrap()
    });
    let set = SET
        .captures_iter(text)
        .filter_map(|c| c.get(1))
        .map(|m| m.as_str());
    let mut folders: Vec<String> = Vec::new();
    for name in set.chain(found.iter().copied()).take(200) {
        if folders.len() >= MAX_FOLDERS {
            break;
        }
        if matches!(name, "." | ".." | "/") {
            continue;
        }
        let name = name.replace("\\\\", "/").replace('\\', "/");
        for base in [Some(dir), top].into_iter().flatten() {
            let path = full(base, &name);
            if looks.folder(&path) {
                if !folders.contains(&path) {
                    folders.push(path);
                }
                break;
            }
        }
    }
    folders
}

/// The files in a repository that the code the parts run names, at most
/// [`MAX_FOUND`].
pub(super) fn named(parts: &[Part]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut looks = Looks::default();
    for Text { code, dir, given } in texts(parts) {
        let found = candidates(&code);
        let dir = full(dir, ".");
        looks.share = share_of(&dir);
        let top = top_of(&dir);
        // Ahead of the folders the code names, which have a limit of their own.
        let mut folders: Vec<String> = given
            .iter()
            .map(|word| full(&dir, word))
            .filter(|path| looks.folder(path) && top_of(path).is_some())
            .take(MAX_FOLDERS)
            .collect();
        folders.extend(self::folders(
            &dir,
            top.as_deref(),
            &found,
            &code,
            &mut looks,
        ));
        for name in &found {
            if files.len() >= MAX_FOUND || looks.count >= MAX_LOOKS {
                return files;
            }
            let name = name.replace("\\\\", "/").replace('\\', "/");
            // `D + '/a.md'` and `f'{D}/a.md'` leave `/a.md`.
            let below = name.trim_start_matches('/');
            let mut paths = vec![full(&dir, &name)];
            paths.extend(top.iter().map(|top| full(top, &name)));
            paths.extend(folders.iter().map(|folder| full(folder, below)));
            paths.dedup();
            for path in paths {
                if looks.file(&path)
                    && let Some(file) = named_file(&dir, &path)
                    && !files.contains(&file)
                {
                    files.push(file);
                }
            }
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_as(command: &str) -> Option<(Option<String>, bool, bool)> {
        runs(&words(command)).map(|r| (r.script, r.inline, r.stdin))
    }

    #[test]
    fn finds_what_a_program_runs() {
        let script = |name: &str| Some((Some(name.to_string()), false, false));
        for command in [
            "python x.py a",
            "python.exe -E -B -X utf8 x.py",
            "py -3.11 -W ignore x.py",
            "/usr/bin/python3 -u x.py",
        ] {
            assert_eq!(read_as(command), script("x.py"), "{command}");
        }
        for (command, name) in [
            ("node -r m x.mjs", "x.mjs"),
            ("bash -x -o pipefail x.sh", "x.sh"),
            ("deno run -A x.ts", "x.ts"),
            ("bun run x.ts", "x.ts"),
            ("bun x.ts", "x.ts"),
            ("npx -y tsx x.ts", "x.ts"),
            ("perl x.pl", "x.pl"),
            ("ruby -I lib x.rb", "x.rb"),
            ("./x.sh a", "./x.sh"),
            ("C:/r/x.py", "C:/r/x.py"),
        ] {
            assert_eq!(read_as(command), script(name), "{command}");
        }
        for command in [
            "python -c 'x' a.py",
            "node -e 'x'",
            "perl -pi -e 's/a/b/' f",
        ] {
            assert_eq!(read_as(command), Some((None, true, false)), "{command}");
        }
        for command in ["python - a", "python <<'EOF'", "python -X utf8 2>/dev/null"] {
            assert_eq!(read_as(command), Some((None, false, true)), "{command}");
        }
        for command in [
            "python -m pytest a.py",
            "cp x.py y.py",
            "npx eslint x.js",
            "bash -lc 'x'",
        ] {
            assert_eq!(read_as(command), None, "{command}");
        }
    }

    #[test]
    fn looks_nothing_up_on_another_machine() {
        let mut looks = Looks::default();
        assert!(!looks.folder("//host.invalid/share/a"));
        assert!(!looks.file("//host.invalid/share/a.md"));
        assert_eq!(looks.count, 0);
        assert_eq!(share_of("//h/s/a/b"), Some("//h/s".to_string()));
        assert_eq!(share_of("C:/a"), None);
    }

    #[test]
    fn reads_literals_and_words() {
        let found = candidates(
            "p = 'a b.md'\n# see docs/c.md, 1.5\nopen(D + \"/d\")\n# https://x.invalid/y.js",
        );
        assert_eq!(found, ["a b.md", "/d", "b.md", "docs/c.md"]);
    }

    #[test]
    fn reads_the_file_a_heredoc_is_written_to() {
        let at = |head: &str| written(head);
        assert_eq!(at("cat > a.py <<'EOF'"), Some(("a.py".into(), false)));
        assert_eq!(at("cat <<EOF >> \"a b.py\""), Some(("a b.py".into(), true)));
        assert_eq!(at("tee a.py <<EOF"), Some(("a.py".into(), false)));
        assert_eq!(at("cat <<EOF"), None);
        assert_eq!(at("python - <<EOF > log"), None);
    }
}
