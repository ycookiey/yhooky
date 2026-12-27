//! The variables a Bash command sets for itself (`P=a/b; … -- $P/x.md`),
//! filled in where that is sure to be what bash does.
//!
//! [`expand`] gives the command with `$P` and `${P}` replaced by the value.
//! Anything that leaves a doubt leaves the text as written, so that the
//! checks that read it go on as they do for a name they cannot know:
//!
//! - only a command made of assignments alone (also after `export`) sets a
//!   value, at the top level of the command: not in a subshell, `$(…)`,
//!   group, branch or loop, not in a pipe or the background, not after `||`;
//!   one after `&&` counts only up to the end of its chain;
//! - a name written any other way anywhere (`P=b cmd`, `P+=b`, `read P`,
//!   `for P in`, `unset P`, `export P`, a second assignment that is not sure)
//!   is filled in nowhere;
//! - `eval`, `source`, `.`, `case`, `function`, `f()`, `declare`, `trap`,
//!   backquotes, `${P:-…}` and other forms of `${…}`, or `IFS`, leave the
//!   whole command as written;
//! - a value made with `$(…)`, a backslash or a quoted `~` is not known, and
//!   one with glob characters or other blanks than spaces is not filled in
//!   outside quotes. One with spaces is filled in where bash splits it into
//!   the same words: not on the right of an assignment, after `cd`, `pushd`
//!   or `-C`, or as the target of a redirection;
//! - text in single quotes and heredoc bodies stays as written.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::shell::heredoc_ranges;

/// `command` (Bash) with the variables it sets itself filled in.
pub(crate) fn expand(command: &str) -> Cow<'_, str> {
    if !command.contains('$') || !command.contains('=') {
        return Cow::Borrowed(command);
    }
    let mut reading = Reading {
        text: command,
        pos: 0,
        bodies: heredoc_ranges(command),
        vars: HashMap::new(),
        doubted: HashSet::new(),
        uses: Vec::new(),
        depth: 0,
        whole: false,
        gave_up: false,
    };
    reading.list(None);
    let Reading {
        vars,
        doubted,
        mut uses,
        gave_up,
        ..
    } = reading;
    uses.retain(|u| !doubted.contains(&u.name));
    let splits = vars.contains_key("IFS") || doubted.contains("IFS");
    if gave_up || splits || uses.is_empty() {
        return Cow::Borrowed(command);
    }
    uses.sort_by_key(|u| u.start);
    let mut out = String::with_capacity(command.len());
    let mut last = 0;
    for u in uses {
        out.push_str(&command[last..u.start]);
        out.push_str(&u.value);
        last = u.end;
    }
    out.push_str(&command[last..]);
    Cow::Owned(out)
}

/// A `$P` to fill in: where it is and the value there.
struct Use {
    start: usize,
    end: usize,
    name: String,
    value: String,
}

/// What stands between two commands.
#[derive(Clone, Copy, PartialEq)]
enum Sep {
    /// The start of a list, `;` or a line end.
    Semi,
    And,
    Or,
    Pipe,
    Amp,
}

#[derive(Default)]
struct Word {
    /// The word with its quotes taken off.
    text: String,
    /// The name it assigns to (`P=…`), when it stands where one may.
    name: Option<String>,
}

/// One command being read.
#[derive(Default)]
struct Segment {
    words: Vec<Word>,
    /// Whether a subshell or a redirection is part of it.
    mixed: bool,
}

/// Names set in the chain of `&&`, `||` and `|` being read.
#[derive(Default)]
struct Chain {
    /// Those set after a `&&`, which may not have run.
    conditional: Vec<String>,
    all: Vec<String>,
}

struct Reading<'a> {
    text: &'a str,
    pos: usize,
    /// The heredoc bodies, which are not commands.
    bodies: Vec<(usize, usize)>,
    /// The value of each name set so far; None when it is not known.
    vars: HashMap<String, Option<String>>,
    /// Names that are filled in nowhere.
    doubted: HashSet<String>,
    uses: Vec<Use>,
    /// How many subshells and substitutions are open.
    depth: usize,
    /// Whether the word being read is one that splitting would change.
    whole: bool,
    gave_up: bool,
}

/// Deeper nesting than this is not followed.
const DEEPEST: usize = 32;

fn starts_name(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn in_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The name `word` may change (`P`, `P=`, `P+=`, `P[0]`, `P++`, `-vP`).
fn changed_name(word: &str) -> Option<&str> {
    let word = word.strip_prefix("-v").unwrap_or(word);
    if !word.bytes().next().is_some_and(starts_name) {
        return None;
    }
    let end = word.bytes().position(|b| !in_name(b)).unwrap_or(word.len());
    let rest = &word[end..];
    let changes = ["=", "+=", "-=", "[", "++", "--"];
    (rest.is_empty() || changes.iter().any(|s| rest.starts_with(s))).then(|| &word[..end])
}

impl Reading<'_> {
    fn peek(&self, at: usize) -> Option<u8> {
        self.text.as_bytes().get(at).copied()
    }

    fn give_up(&mut self) {
        self.gave_up = true;
        self.pos = self.text.len();
    }

    /// The character at `pos`, stepped over.
    fn take(&mut self) -> Option<char> {
        let c = self.text.get(self.pos..)?.chars().next()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Past the heredoc bodies that start here.
    fn skip_bodies(&mut self) {
        while let Some(&(_, end)) = self
            .bodies
            .iter()
            .find(|(start, end)| *start == self.pos && *end > self.pos)
        {
            self.pos = end;
        }
    }

    /// Reads a list of commands up to `close` or the end.
    fn list(&mut self, close: Option<u8>) {
        let mut segment = Segment::default();
        let mut before = Sep::Semi;
        // Groups, branches and loops open in this list.
        let mut blocks = 0usize;
        let mut chain = Chain::default();
        // Whether the next word is the target of a redirection.
        let mut target = false;
        while !self.gave_up {
            let here = self.peek(self.pos);
            let next = self.peek(self.pos + 1);
            let (sep, width) = match here {
                None => (Sep::Semi, 0),
                Some(b) if Some(b) == close => (Sep::Semi, 0),
                Some(b'\n' | b';') => (Sep::Semi, 1),
                Some(b'&') if next == Some(b'&') => (Sep::And, 2),
                Some(b'&') if next != Some(b'>') => (Sep::Amp, 1),
                Some(b'|') if next == Some(b'|') => (Sep::Or, 2),
                Some(b'|') if next == Some(b'&') => (Sep::Pipe, 2),
                Some(b'|') => (Sep::Pipe, 1),
                Some(b' ' | b'\t' | b'\r') => {
                    self.pos += 1;
                    continue;
                }
                Some(b'\\') if matches!(next, Some(b'\n' | b'\r')) => {
                    self.pos += 2;
                    continue;
                }
                Some(b'#') => {
                    while !matches!(self.peek(self.pos), None | Some(b'\n')) {
                        self.pos += 1;
                    }
                    continue;
                }
                Some(b'(') => {
                    // A function's definition: its body runs when called.
                    if self.text[self.pos + 1..].trim_start().starts_with(')') {
                        return self.give_up();
                    }
                    segment.mixed = true;
                    self.pos += 1;
                    self.nested();
                    continue;
                }
                Some(b')') => return self.give_up(),
                Some(b'<' | b'>' | b'&') => {
                    segment.mixed = true;
                    target = true;
                    self.pos += 1;
                    if next == Some(b'(') {
                        self.pos += 1;
                        self.nested();
                    } else {
                        while matches!(self.peek(self.pos), Some(b'<' | b'>' | b'&' | b'|')) {
                            self.pos += 1;
                        }
                    }
                    continue;
                }
                Some(_) => {
                    let assigns = segment
                        .words
                        .iter()
                        .all(|w| w.name.is_some() || w.text == "export");
                    let folder = segment
                        .words
                        .iter()
                        .any(|w| matches!(w.text.as_str(), "cd" | "pushd"))
                        || segment.words.last().is_some_and(|w| w.text == "-C");
                    let whole = std::mem::take(&mut target) || folder;
                    let word = self.word(close, assigns, whole);
                    segment.words.push(word);
                    continue;
                }
            };
            let newline = here == Some(b'\n');
            self.pos += width;
            if newline {
                self.skip_bodies();
            }
            let empty = segment.words.is_empty() && !segment.mixed;
            // A line end after `&&`, `||` or `|` goes on with the chain.
            if !(empty && newline && matches!(before, Sep::And | Sep::Or | Sep::Pipe)) {
                let segment = std::mem::take(&mut segment);
                self.command(segment, before, sep, &mut blocks, &mut chain);
                before = sep;
            }
            if width == 0 {
                if close.is_some() && here.is_some() {
                    self.pos += 1;
                }
                return;
            }
        }
    }

    /// Reads a subshell or a substitution, from after its `(`.
    fn nested(&mut self) {
        if self.depth >= DEEPEST {
            return self.give_up();
        }
        self.depth += 1;
        self.list(Some(b')'));
        self.depth -= 1;
    }

    /// Takes in a command that stands between `before` and `after`.
    fn command(
        &mut self,
        segment: Segment,
        before: Sep,
        after: Sep,
        blocks: &mut usize,
        chain: &mut Chain,
    ) {
        let mut words = segment.words.as_slice();
        let mut keywords = false;
        while let Some(first) = words.first() {
            match first.text.as_str() {
                "if" | "while" | "until" | "for" | "{" => *blocks += 1,
                "fi" | "done" | "}" => *blocks = blocks.saturating_sub(1),
                "then" | "do" | "else" | "elif" | "!" | "time" => {}
                _ => break,
            }
            keywords = true;
            words = &words[1..];
        }
        let command = words
            .iter()
            .find(|w| w.name.is_none() && w.text != "command" && w.text != "builtin");
        if command.is_some_and(|w| {
            matches!(
                w.text.as_str(),
                "eval"
                    | "source"
                    | "."
                    | "case"
                    | "esac"
                    | "function"
                    | "trap"
                    | "declare"
                    | "typeset"
                    | "select"
                    | "coproc"
            )
        }) {
            return self.give_up();
        }
        let assigned = match words {
            [first, rest @ ..] if first.text == "export" => rest,
            _ => words,
        };
        let plain =
            !segment.mixed && !assigned.is_empty() && assigned.iter().all(|w| w.name.is_some());
        let sure = plain
            && !keywords
            && *blocks == 0
            && self.depth == 0
            && matches!(before, Sep::Semi | Sep::And | Sep::Amp)
            && !matches!(after, Sep::Pipe | Sep::Amp);
        if sure {
            for name in assigned.iter().filter_map(|w| w.name.clone()) {
                if before == Sep::And || !chain.conditional.is_empty() {
                    chain.conditional.push(name.clone());
                }
                chain.all.push(name);
            }
        } else {
            for word in &segment.words {
                if let Some(name) = changed_name(&word.text) {
                    self.doubted.insert(name.to_string());
                }
            }
        }
        match after {
            Sep::Semi => {
                for name in chain.conditional.drain(..) {
                    self.vars.insert(name, None);
                }
                chain.all.clear();
            }
            Sep::Or => {
                for name in &chain.conditional {
                    self.vars.insert(name.clone(), None);
                }
            }
            // The whole chain goes to the background, a shell of its own.
            Sep::Amp => {
                chain.conditional.clear();
                self.doubted.extend(chain.all.drain(..));
            }
            Sep::And | Sep::Pipe => {}
        }
    }

    /// Reads one word; `assigns` when it stands where an assignment may.
    fn word(&mut self, close: Option<u8>, assigns: bool, whole: bool) -> Word {
        let mut word = Word::default();
        let rest = &self.text[self.pos..];
        let name_end = rest.bytes().position(|b| !in_name(b)).unwrap_or(rest.len());
        let name = (rest.bytes().next().is_some_and(starts_name)
            && rest[name_end..].starts_with('='))
        .then(|| rest[..name_end].to_string());
        self.whole = whole || name.is_some();
        // The value, while it is known.
        let mut value = name.as_ref().map(|_| String::new());
        if let Some(name) = &name {
            word.text = format!("{name}=");
            self.pos += name_end + 1;
        }
        let mut at_start = true;
        while let Some(b) = self.peek(self.pos) {
            if matches!(
                b,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')'
            ) || Some(b) == close
            {
                // `P=(a b)` sets an array.
                if b == b'(' && at_start {
                    value = None;
                }
                break;
            }
            match b {
                b'\'' => {
                    self.pos += 1;
                    let rest = &self.text[self.pos..];
                    let end = rest.find('\'').unwrap_or(rest.len());
                    let text = &rest[..end];
                    word.text.push_str(text);
                    if at_start && text.starts_with('~') {
                        value = None;
                    }
                    if let Some(value) = &mut value {
                        value.push_str(text);
                    }
                    self.pos = (self.pos + end + 1).min(self.text.len());
                }
                b'"' => {
                    self.pos += 1;
                    self.double(&mut word.text, &mut value, at_start);
                }
                b'$' => self.dollar(&mut word.text, &mut value, false),
                b'\\' => {
                    self.pos += 1;
                    match self.take() {
                        Some('\n' | '\r') | None => {}
                        Some(c) => word.text.push(c),
                    }
                    value = None;
                }
                b'`' => self.give_up(),
                _ => {
                    if let Some(c) = self.take() {
                        word.text.push(c);
                        if let Some(value) = &mut value {
                            value.push(c);
                        }
                    }
                }
            }
            at_start = false;
        }
        // Elsewhere (`--x a=1`, `P=b cmd`) the text stays as it is, and
        // counts as a change of the name in [`changed_name`].
        if let Some(name) = name
            && assigns
        {
            self.vars.insert(name.clone(), value);
            word.name = Some(name);
        }
        word
    }

    /// Reads the inside of double quotes.
    fn double(&mut self, text: &mut String, value: &mut Option<String>, at_start: bool) {
        let mut first = true;
        while let Some(b) = self.peek(self.pos) {
            match b {
                b'"' => {
                    self.pos += 1;
                    return;
                }
                b'\\' => {
                    self.pos += 1;
                    if let Some(c) = self.take() {
                        text.push(c);
                    }
                    *value = None;
                }
                b'$' => self.dollar(text, value, true),
                b'`' => return self.give_up(),
                _ => {
                    let Some(c) = self.take() else { return };
                    text.push(c);
                    if at_start && first && c == '~' {
                        *value = None;
                    }
                    if let Some(value) = value {
                        value.push(c);
                    }
                }
            }
            first = false;
        }
    }

    /// Reads what starts with `$` at `pos`.
    fn dollar(&mut self, text: &mut String, value: &mut Option<String>, quoted: bool) {
        let start = self.pos;
        let next = self.peek(start + 1);
        let braced = next == Some(b'{');
        let from = start + if braced { 2 } else { 1 };
        if next == Some(b'(') {
            *value = None;
            self.pos = start + 2;
            self.nested();
            return;
        }
        if !quoted && next == Some(b'\'') {
            *value = None;
            self.pos = start + 2;
            while let Some(b) = self.peek(self.pos) {
                self.pos += if b == b'\\' { 2 } else { 1 };
                if b == b'\'' {
                    break;
                }
            }
            self.pos = self.pos.min(self.text.len());
            return;
        }
        if !self.peek(from).is_some_and(starts_name) {
            if braced {
                return self.give_up();
            }
            // `$1`, `$?` and the like are not known; a `$` alone is text.
            text.push('$');
            if next.is_some_and(|b| b.is_ascii_digit() || b"@*#?$!-".contains(&b)) {
                *value = None;
            } else if let Some(value) = value {
                value.push('$');
            }
            self.pos = start + 1;
            return;
        }
        let mut end = from;
        while self.peek(end).is_some_and(in_name) {
            end += 1;
        }
        let name = self.text[from..end].to_string();
        if braced {
            if self.peek(end) != Some(b'}') {
                return self.give_up();
            }
            end += 1;
        }
        self.pos = end;
        text.push_str(&self.text[start..end]);
        let known = self.vars.get(&name).cloned().flatten();
        match (&mut *value, &known) {
            (Some(value), Some(known)) => value.push_str(known),
            _ => *value = None,
        }
        let Some(known) = known else { return };
        let fits = if quoted {
            !known.contains(['"', '$', '`']) && !known.ends_with('\\')
        } else {
            // Split at spaces by bash, and no part of it taken as a home.
            let split = known.contains(' ')
                && !self.whole
                && !known.split(' ').any(|part| part.starts_with('~'));
            !known.is_empty()
                && !known.ends_with('\\')
                && (split || !known.contains(' '))
                && !known.contains(|c: char| {
                    (c.is_whitespace() && c != ' ') || "*?[]{}()<>;&|'\"`$#".contains(c)
                })
        };
        if fits {
            self.uses.push(Use {
                start,
                end,
                name,
                value: known,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_in_what_is_sure() {
        for (command, want) in [
            ("P=a/b; x $P/c", "P=a/b; x a/b/c"),
            ("P=a\nx ${P}/c", "P=a\nx a/c"),
            ("P=\"a b\"; x \"$P/c\"", "P=\"a b\"; x \"a b/c\""),
            ("P='a/b'; R=$P/r; x $R", "P='a/b'; R=a/b/r; x a/b/r"),
            ("export P=a; x $P", "export P=a; x a"),
            ("P=a && x $P && y $P", "P=a && x a && y a"),
            ("cd d && P=a && x $P", "cd d && P=a && x a"),
            ("P=a; (x $P); y \"$(z $P)\"", "P=a; (x a); y \"$(z a)\""),
            ("P=a; x $P; P=b; x $P", "P=a; x a; P=b; x b"),
            ("P=a; x '$P' $P", "P=a; x '$P' a"),
            ("P=a; x \\$P $P", "P=a; x \\$P a"),
            (
                "P=a; cat <<'EOF' >f\n$P\nEOF\nx $P",
                "P=a; cat <<'EOF' >f\n$P\nEOF\nx a",
            ),
            ("P=a; x $P # P=b", "P=a; x a # P=b"),
            ("P=a; x 2>&1 | y; x $P", "P=a; x 2>&1 | y; x a"),
            ("P=a &&\nx $P", "P=a &&\nx a"),
            // Split into the same words as bash splits it.
            ("P='a b'; x $P", "P='a b'; x a b"),
            ("P=\"a  b\"; x $P/c \"$P\"", "P=\"a  b\"; x a  b/c \"a  b\""),
            ("P='a b'; M=$P; x $M", "P='a b'; M=$P; x a b"),
            ("P='a b'; export M=$P", "P='a b'; export M=$P"),
            // A commit message given by `$(cat <<'EOF' …)`.
            (
                "P=a; g -m \"$(cat <<'EOF'\nit's (x\nEOF\n)\" -- $P/x",
                "P=a; g -m \"$(cat <<'EOF'\nit's (x\nEOF\n)\" -- a/x",
            ),
        ] {
            assert_eq!(expand(command), want, "{command}");
        }
    }

    #[test]
    fn leaves_what_is_not_sure() {
        for command in [
            "x $P",
            "x $P; P=a",
            "(P=a); x $P",
            "a=$(P=a); x $P",
            "if t; then P=a; fi; x $P",
            "for i in 1; do P=a; done; x $P",
            "{ P=a; }; x $P",
            "t && P=a; x $P",
            "t || P=a; x $P",
            "t && P=a || x $P",
            "t && Q=1 && x || P=a; x $P",
            "t &&\nP=a\nx $P",
            "P=a | t; x $P",
            "t | P=a; x $P",
            "P=a & x $P",
            "P=a && t & x $P",
            "P=a x $P",
            "P=old; P=new B=2; (P=c); x $P",
            "P=old; P=new x; x $P",
            "P=a; P+=b; x $P",
            "P=a; read P; x $P",
            "P=a; for P in b; do t; done; x $P",
            "P=a; unset P; x $P",
            "P=a; local P; x $P",
            "P=a; printf -v P b; x $P",
            "P=a; ((P=1)); x $P",
            "P=a; x ${P:-b}",
            "P=a; : ${Q:=b}; x $P",
            "P=a; source f; x $P",
            "P=a; . f; x $P",
            "P=a; eval t; x $P",
            "P=a; case x in y) t;; esac; x $P",
            "f() { x $P; }; P=a; f",
            "P=a; IFS=/; x $P",
            "P=$(pwd); x $P",
            "P=`pwd`; x $P",
            "P=$1; x $P",
            "P=$Q/a; x $P",
            "P=a\\ b; x \"$P\"",
            "P='a\nb'; x $P",
            "P='a\tb'; x $P",
            "P='a b'; cd $P",
            "P='a b'; pushd -n $P",
            "P='a b'; git -C $P log",
            "P='a b'; x > $P",
            "P='a ~/b'; x $P",
            "P='a *'; x $P",
            "P='a b'; IFS=:; x $P",
            "P='*.md'; x $P",
            "P='~/a'; x $P",
            "P=(a b); x $P",
            "P=; x $P",
            "P=a; bash -c 'x $P'",
            "P=a; x \\$P",
        ] {
            assert_eq!(expand(command), command, "{command}");
        }
    }
}
