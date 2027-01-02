# yhooky

Runs Claude Code hooks from a single executable (Rust).

Hooks written as shell scripts start several scripts on every tool call, and each script starts jq or grep in turn. Starting a process is slow on Windows Git Bash, 0.5 to 1.5 seconds each, and some processes can keep using CPU after their parent has exited.

yhooky reads the input JSON once, checks every rule that applies to the event inside one process, and returns a single answer. It can be started without a shell (exec form).

- Simple rules ("if this input field matches this regular expression, add a note / stop") are written in TOML files. Adding or changing one needs no rebuild.
- Checks a pattern cannot express (parsing quotes, looking at files, reading the transcript) are built in.
- It never gets in the way when it fails. A damaged character in the input (half of a surrogate pair, a byte that is not UTF-8) is read as U+FFFD, so that it does not turn the rules off. On unreadable input or a panic, it prints nothing, exits with status 0, and writes the reason to `~/.claude/logs/yhooky.log`. A rule that cannot be read (an unknown field, a missing one) and a rule file that is not TOML are left out on their own, with the reason in the same log; the other rules still run. A hook compiles a pattern only when it needs it, so a pattern that is not a valid regular expression may go unnoticed for a while: its rule never finds anything, and the reason is logged only on a call that gets as far as that pattern. `yhooky check` tests every pattern and lists what is left out.

## Install

```sh
git clone https://github.com/ycookiey/yhooky
cd yhooky
cargo install --path .
```

The checks that need to know whether a repository is public (`public-repo-writing-reminder`, `push-check-reminder`, `wago-verb-reminder`) use git and an authenticated GitHub CLI (`gh`).

The built-in checks `wago-verb-reminder` and `avoid-words-reminder` use a dictionary (a folder of about 120 MB built from UniDic). Put it in a `unidic` folder next to the executable, or in the folder named by the environment variable `YHOOKY_UNIDIC_DIR`. Without it, `wago-verb-reminder` lists no verbs (its verb table is not used either) but still notes the phrases, and `avoid-words-reminder` matches its words as text. To build it:

```sh
# From an unpacked unidic-mecab-2.1.2. context_id_freq.txt is in the lindera-unidic crate (optional).
cargo run --release --example build_unidic -- <unidic-mecab-2.1.2> <output>/unidic [context_id_freq.txt]
```

The dictionary uses UniDic (© The UniDic Consortium) under the BSD license; the license text is placed in the dictionary folder as `UNIDIC-BSD`.

## Setup

Register yhooky once per event under `hooks` in `settings.json`. With `args`, it starts without a shell.

```json
{
  "hooks": {
    "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "yhooky", "args": ["hook"], "timeout": 10 }] }],
    "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "yhooky", "args": ["hook"], "timeout": 10 }] }],
    "PostToolUseFailure": [{ "matcher": "Bash|Edit|Write|MultiEdit|NotebookEdit", "hooks": [{ "type": "command", "command": "yhooky", "args": ["hook"], "timeout": 10 }] }],
    "Stop": [{ "hooks": [{ "type": "command", "command": "yhooky", "args": ["hook"], "timeout": 15 }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "yhooky", "args": ["hook"], "timeout": 10 }] }]
  }
}
```

### Time limit

Claude Code stops a hook at its `timeout` and then uses nothing of its answer. So that one slow check does not cost the answers of the others, yhooky answers within 7 seconds at the latest, with what the checks have found by then (`YHOOKY_TIME_LIMIT_MS` sets another limit, in milliseconds; `0` sets none). The checks run one after another; one that takes more than 2 seconds (a third of the limit, when that is less) is left running while the next ones start. A check that did not finish stops nothing that time; it is named in a note added to the answer (not for Stop and SubagentStop, where a note would keep Claude from stopping) and in `~/.claude/logs/yhooky.log`. Keep the `timeout` in `settings.json` a few seconds longer than the limit.

### Priority

On Windows, `yhooky hook` and `yhooky commit-check` raise themselves to the normal priority when they were started at a lower one. Otherwise, on a busy machine, a Claude Code session that runs at a low priority makes yhooky and the git it starts wait behind other work. The start of yhooky itself can still be delayed.

### Pointers to your documents

Some built-in checks name a document for details in their messages (`bash.md`, `git.md`, `public-repo.md`, `external-japanese.md`). These documents do not ship with yhooky: they are the user's own notes, and a message may point into them down to a section title or a rule number. The author's notes are at <https://github.com/ycookiey/dotfiles/tree/main/claude/docs>.

Set `YHOOKY_DOCS_DIR` to the folder that holds them, and the messages name `<dir>/<file>`; without it, the pointer is left out. A hook inherits Claude Code's environment, so the `env` block of `settings.json` can set it:

```json
{
  "env": { "YHOOKY_DOCS_DIR": "~/.claude/docs" }
}
```

`avoid-words-reminder` also reads its table, `avoid-words.tsv`, from this folder; `AVOID_WORDS_FILE` names another file instead. `wago-verb-reminder` reads `wago-verbs.tsv` from it (`WAGO_VERBS_FILE` names another file); with that table it lists only the verbs in it, and without it, or when it cannot be read or is empty, it lists every native verb.

`~` can stay as it is: messages show the value as written, and the table is opened with `~` as the home folder.

`stage-own-edit-reminder`, `git-add-own-check` and `yhooky commit-check` mention `git stage-own-edit`, which does not ship with yhooky either: it is a separate script, at <https://github.com/ycookiey/dotfiles/blob/main/bin/git-stage-own-edit>.

Messages from the built-in checks are in Japanese.

### Documents an agent reads

`wago-verb-reminder` and `avoid-words-reminder` also look at what is written into the documents an agent reads, in any repository, public or not, or outside one: `CLAUDE.md`, `AGENTS.md` and `SKILL.md` anywhere, and `.md` and `.toml` files under a `.claude` folder. An agent takes up the words of what it reads in what it writes, so these words reach the text that goes out later. When the documents are kept somewhere else (a dotfiles repository that `~/.claude` links to, say), name those folders in `YHOOKY_AGENT_DOC_DIRS`, separated as in `PATH` (`;` on Windows, `:` elsewhere); every file under them counts. `~` is read as the home folder; give other folders as absolute paths (a relative path matches nothing). For example:

```json
{
  "env": { "YHOOKY_AGENT_DOC_DIRS": "~/dotfiles/claude;~/dotfiles/skills" }
}
```

Like every Write and Edit, these are only noted; the note names the file as a document an agent reads. Writing either word table (`avoid-words.tsv`, `wago-verbs.tsv`) is not noted, since a table lists the words it notes.

## Rules

Rules are read from the `*.toml` files in these folders, in this order (files within a folder by name):

1. `~/.claude/hooks/rules/` (`HOME`, else `USERPROFILE`)
2. `.claude/hooks/rules/` of the project (project rules; skipped when it is the same folder as 1). The project is `$CLAUDE_PROJECT_DIR`, or, when it has no such folder, the nearest folder above it that has one, looking no higher than the top of its git repository (outside a repository, up to the root of the drive). So a session started in a subfolder of a repository gets the repository's rules, and a repository nested inside another does not get the outer repository's rules.

```toml
# Built-in checks to run
builtins = ["language-guard", "rm-junction-guard"]

[[rule]]
id = "push-check-reminder"
event = "PreToolUse"                 # PreToolUse, PostToolUse, Stop, ...
tools = '^Bash$'                     # regular expression the tool name must match
fields = ["tool_input.command"]      # fields to read (dot-separated); the first that is not empty
all = ['(^|\s)git\s+push(\s|$)']     # each must match some line
none = ['--dry-run']                 # none may match any line
action = "context"                   # context (add a note), context-once (add the note once per session and value read from fields; sent again, it adds nothing; see `once_per`), deny (stop), deny-once (stop once per session and value read from fields; sent again, it only adds the note; see `once_per`), block (stop at Stop), rewrite-command (change the command's name in place; see "Rewriting a command")
message = '''Did you run the same checks as CI before pushing?'''
```

Other fields:

| Field | Meaning |
|---|---|
| `equals` | The field's value equals this string (compared in the form `jq -r` prints). Example: `{ "tool_input.run_in_background" = "true" }`. `""` holds for a field that is missing, `null` or `false`; `"false"` only for one given as `false` |
| `transform` | Changes the text before matching: `slashes` (`\` to `/`), `squeeze-slashes` (runs of `/` to one) |
| `also` | Further conditions, each on fields of its own (`fields`, `all`, `none`, `transform`, as above); every one must hold as well. Use it when a rule on one field must look at another, such as a rule on text written to a file that leaves out Markdown files. Example: `[{ fields = ["tool_input.file_path"], none = ['[.]md$'] }]`. A field that is missing reads as empty, so `none` holds and a pattern in `all` does not |
| `repo_dir_in` | The folder the command works in (the last `git -C <dir>`, else the last `cd <dir>`, else the hook's cwd) is one of these |
| `repo_dir_in_env` | Environment variable used instead of `repo_dir_in` when set (space-separated) |
| `repo_remote` | Regular expression the `origin` URL of that folder must match |
| `group` | Of the rules in one group, only the first that matches counts |
| `once_per` | For `context-once` and `deny-once`, what counts as the first time. `value` (default): once per session and value read from `fields`. `session`: once per session, whatever the value; for a note that does not depend on which file or command matched. With `deny-once`, `session` stops only the first matching call of the session; later calls, whatever their value, get the note only |

In `message`, `{repo_dir}` is replaced by that folder, and `{repo_name}` by the last part of the `origin` URL (without `.git`).

Regular expressions are Rust regex. As with `grep -E` in shell hooks, they are matched one line at a time (`^` and `$` are the start and end of each line).

When several rules match, the call is stopped if any of them stops it, with the reasons joined; notes to add are joined as well.

A reason for stopping a call, or for keeping Claude from stopping, ends with the name of the built-in check, or the `id` of the rule, in brackets (`[rm-junction-guard]`), so a finding that is wrong can be reported by that name. The first such reason of a session also adds one line (in Japanese) that asks Claude, when a finding is wrong, to follow it anyway, say so in one line with the name and the reason, and propose fixing or removing the rule at a break in the work. The reason is to come from the rule's definition (its rule file, or for a built-in check its source in [src/builtin](https://github.com/ycookiey/yhooky/tree/main/src/builtin)), not from a guess. Notes are not named. Which sessions have had the line is kept under `$YHOOKY_REFUSAL_NOTE_STATE_DIR`, else `claude-yhooky-refusal-note` in the system temporary folder.

### Rewriting a command

A rule with `action = "rewrite-command"` changes the name of a command in place instead of stopping the call, for a command whose fix is always the same (a drop-in replacement that takes the same arguments). In this example `sed-keep-eol` stands for such a command of your own; it does not ship with yhooky:

```toml
[[rule]]
id = "inplace-edit"
event = "PreToolUse"
tools = '^Bash$'
fields = ["tool_input.command"]       # the command only; no `transform`
all = ['(^|[[:space:];&|(])sed[[:space:]]+([^|;&]*[[:space:]])?(-[A-Za-z]*i|--in-place)']
action = "rewrite-command"
rewrite = { from = "sed", to = "sed-keep-eol", note = "Line ends are kept." }
message = '''Use sed-keep-eol instead of sed -i.'''
```

- `all` and `none` are matched against one command at a time, as the shell runs it (see "How commands are read"), not against the whole text, so another command's `sed -n` is not taken in.
- Only the command's name, `from`, is replaced by `to`; every other character of the command stays. The hook answers with `hookSpecificOutput.updatedInput` (the tool's whole input with the command changed) and an `additionalContext` that says what was changed. It adds no `permissionDecision`, so the call goes through the permission flow as it would have. In auto mode, Claude Code may deny the changed call, as it reviewed the input Claude wrote ([PreToolUse `updatedInput` in auto mode](https://code.claude.com/docs/en/hooks.md#pretooluse-updatedinput-in-auto-mode)).
- The name is changed only where the shell reads a command at the top level of the text. A command the rule finds anywhere else (in quotes, a heredoc body or a comment; after `xargs`, `find -exec`, `ssh`, `sudo`, `timeout`, `time` or `wsl`; in a subshell, a substitution or a shell started inside; after a continued line; or in PowerShell) is not changed, and the rule acts as `deny-once` with its `message`. So does a call where `all` still matches the rewritten command.
- If any rule stops the call, nothing is rewritten and the notes of the rewrites are left out. Rewrites that overlap stop the call.
- `once_per` applies to the `deny-once` fallback.

### Built-in checks

| Name | Event | What it does |
|---|---|---|
| `rm-junction-guard` | PreToolUse (Bash) | Stops `rm -r` on a folder that is, or holds within three levels, a node_modules folder (it can delete through a junction). It stops every time, and the message gives a Windows command (cmd's `rmdir`) to use instead, so turn it on only on Windows. The folder is looked for where the `cd` commands before the `rm` lead. A target named by a variable, a glob or a substitution is not looked at |
| `askuser-label-guard` | PreToolUse (AskUserQuestion) | Stops when an option label does not start with an ID A, B, C, ... (one or two digits may follow the letter, as in `A10`; only the first line of a label is read), or when an option of a question with a preview has a description (it is not shown). Asks for long explanations to go to a ysidepaney note |
| `sendfile-to-ysidepaney` | PreToolUse (SendUserFile) | Puts images in ysidepaney. For videos (mp4, mov, webm, mkv, avi, m4v, wmv), opens their folder in Explorer with the file selected, keeps other windows from taking input while it opens, and minimizes it right after (Windows only; the window shows for a moment). Then stops SendUserFile. For files it could not place or open, and for other files, asks to send them again |
| `stage-own-edit-reminder` | PreToolUse (Edit, Write, MultiEdit, NotebookEdit, Bash), PostToolUse (Edit, Write, MultiEdit, NotebookEdit, Bash), PostToolUseFailure (Bash) | Stops the first edit of a tracked file that differs from HEAD, and asks to take a copy with `git stage-own-edit begin` before sending it again (once per session and file; the edit sent again goes through; a copy counts as begun only while it matches the current file). It marks the tracked files it checks, once per session, and after each Edit, Write or MultiEdit of a marked file, the mark records a hash of the file as the edit left it, for `git-add-own-check`. The mark notes instead that the file changed, and no later edit in the session records a hash for it, when the session's first edit of the file was stopped or went through on a `begin` copy (in both cases the file already held changes), or when an edit begins on a marked file that no longer has the recorded hash. A file a Bash command changes counts as the session's own change as well: before a call that may write (not `ls`, `cat`, `grep`, `git diff` and the like), up to 20 tracked files the command may change are noted as in HEAD, as the session's last edit left them, or neither; after the call (also one that failed, when the hook is registered for PostToolUseFailure), a file whose content changed and that was one of the first two gets its mark written with the new hash, as an Edit would. A file that was neither (it may hold another session's lines), a mark that says the file changed, a call that took more than a minute (`duration_ms`) and a call in the background write nothing. The files are those named on the command line, then those named in the code the command runs: a script it names (`python fix.py`, `./fix.sh`; also `node`, `bash`, `perl`, `ruby`, `deno run`, `bun`, `npx tsx`; the first 256 KB), a script a heredoc of the same command writes and runs, and code given to an interpreter (`python - <<'EOF'`, `python -c`, `node -e`). From that text the string literals and words with an extension that name a file are taken, seen from the folder the command runs in, the top of its repository, folders the text names. Variables the command sets itself (`P=docs; … $P/plan.md`) are filled in when that is sure: set by an assignment on its own, outside subshells, groups, branches, loops and pipes, in a command that uses nothing such as `eval`, `source` or `case`. A file the command changes without naming it in any of these (a name put together from parts, a module a script imports) is not looked at. A known weakness: a file named and not changed by the command, which another session changes while the call runs, gets this session's mark. The mark's key holds the repository's top as well as the file's path, so the same path in another repository is another file. It also records which session changed which file, for [`yhooky commit-check`](#commit-check) |
| `git-add-own-check` | PreToolUse (Bash) | Stops `git add <file>` (or `git stage <file>`) of a tracked file that differs from HEAD, unless the mark and hash `stage-own-edit-reminder` leaves (so enable both) let it through: the file was as in HEAD when the session first edited it with Edit or Write, and it is still as the session's last Edit, Write or MultiEdit left it. A file that already held changes at the session's first edit (whether that edit was stopped or went through on a `begin` copy), or that changed from the shell or by another session after one of the session's edits, is stopped even when the session edited it afterwards. It stops once per session and file to check the diff first (the command sent again goes through), and every time for a file with a `git stage-own-edit begin` copy that the mark does not let through (a copy left from earlier work on a file the session found as in HEAD does not stop it), asking to stage the session's own lines with `git stage-own-edit stage` |
| `push-check-reminder` | PreToolUse (Bash) | Stops `git push` the first time for each session, repository and HEAD, with the checks to run before a push. The same push sent again goes through. When the command runs other commands too (`git add … && git push`; `cd` and commands that only filter the output aside), the message starts by saying that none of them ran either, and asks to check with `git status` and `git log -1` before sending it again. A push chained after a `git commit` in the same command is stopped every time, asking to send the commit first: a hook sees the command before it runs, so the commit made there could not be checked (by this check or by `private-word-guard`) before it is pushed. For a push to a public repository whose commits to push (since the upstream, else since origin's default branch) change text for readers (README, CHANGELOG, CONTRIBUTING or LICENSE files, Markdown (`.md`/`.mdx`), `package.json`, or added comment lines; counted as changed when the base to compare with is unknown), it also asks for a subagent to review that text, reading it as an intended user who does not know the author and checking that it does not assume the author's setup, the history of the work, or terms used only in the author's conversations with the agent |
| `public-repo-writing-reminder` | PreToolUse (Edit, Write, Bash, PowerShell) | In a public repository, notes that it is a product for other people, and asks to decide first who the intended users are and what they are promised (what it does, supported environments, install and removal, limits), to write for them without assuming the author's setup, the history of the work or terms used only in the author's conversations with the agent, to use the language of the README and existing commits, and to compare with the usual form of public repositories of its kind. Once per session and repository at each of two points: the first file written, and the first `gh pr create` or `gh release create` (the repository named by `-R`/`--repo`, else where the command runs). At the second point it adds that the description cannot be made private afterwards. Whether a repository is public is found as in `wago-verb-reminder` |
| `private-word-guard` | PreToolUse (Bash) | Before `git push`, looks for words that could identify a person in the added lines and commit messages of commits no remote has yet (`HEAD --not --remotes`). On a match, stops once to think it over (once per session, repository and set of words and places found; the same push sent again goes through), and, like `push-check-reminder`, says when other commands chained with the push did not run either. It is not a deny list, so the list can be broad. Words and repositories to skip go in `~/.claude/private-words.toml` (`PRIVATE_WORDS_FILE`) as `words = [...]` and `skip_repos = ["owner/repo"]`. Words of ASCII letters and digits only match at word boundaries, and the name of the repository pushed to is not matched. Without the file it does nothing |
| `heredoc-size-guard` | PreToolUse (Bash) | Stops once per session and command when a heredoc body is longer than 100 lines and holds single quotes, since the Bash tool's wrapping of the command can fail with `unexpected EOF` and run nothing. Asks to write the file with the Write tool and run it (sent again, it goes through) |
| `other-repo-rules` | PreToolUse (Read, Edit, Write, MultiEdit, NotebookEdit, Bash, PowerShell), SessionStart | Hands over the `CLAUDE.md` of a repository other than the one the session started in, which Claude Code does not read itself, the first time a file there is read or edited or a command runs there. Stops nothing. Does nothing until you list the folders that hold your repositories (see "other-repo-rules" below) |
| `python-empty-heredoc-guard` | PreToolUse (Bash) | `python -` given a heredoc with nothing in it starts python's interactive mode in Git Bash, which does not end. The python command (its name, or its path written without quotes, and its options up to the `-`) is run as `true` instead (an empty script does nothing either); the heredoc and the rest of the command stay, and a note says so. A heredoc with a script is let through. A command that goes on by its exit status is not rewritten (`true` always succeeds): a `||` on the rest of the line whose next command is not `true` or `:`, or `if`, `elif`, `while`, `until`, `then`, `do`, `case` or `!` in the command; it is stopped as below. Where the command cannot be changed in place (in a quote, subshell or substitution, after `timeout` or `sudo`, or with several heredocs) it stops once per session and command as `deny-once` does |
| `post-push-reminder` | PostToolUse (Bash) | After a successful push, notes the repository's post-push script |
| `head-truncation-reminder` | PostToolUse (Bash) | When the output reaches the limit of the last `\| head` (lines, or bytes with `-c`), asks to count the results |
| `cut-truncation-reminder` | PostToolUse (Bash) | When an output line is as long as the width of the last `cut -c<from>-<to>` (or `-b`), so the rest of the line may have been cut off, asks to read those lines in full before concluding from them. The width is compared in bytes, as GNU `cut -c` counts; where `cut -c` counts characters (BSD, macOS), lines of multibyte text may be noted though they were not cut. Like `head-truncation-reminder`, it reads only a command that is one pipeline (with at most `cd <dir> &&` before it), since after `;`, `&`, `&&`, `\|\|` or a new line the output may come from other commands (a redirection such as `2>&1` is not taken for `&`). In it, only a `cut` run as a command counts: at the start or after `\|` or `(`, outside quotes; a `cut` inside double quotes, as in `"$(… \| cut -c1-8)"`, is not counted either |
| `pending-marker-reminder` | UserPromptSubmit | On every prompt, reminds a session of work it left pending. yhooky does not write markers: your own script writes one when it leaves work pending and deletes it when the work is done. A marker is a JSON file in `.claude/hooks/pending/`, next to the project's `.claude/hooks/rules/` (found as in "Rules"; the rules folder must exist, even if empty), with `remind` (the note for the session that wrote it; required), `session_id` (that session, as in `CLAUDE_CODE_SESSION_ID`), `transcript` (that session's transcript file, as in the hook input's `transcript_path`; optional), `orphan` (the note for other sessions; optional; without it, other sessions are never told) and `stale_hours` (a non-negative number; default 3). While that session is still active, other sessions are told nothing, since the work belongs to it. When the marker's `transcript` (or, without one, the marker file itself) has not changed for `stale_hours` hours, or the marker has no `session_id`, every other session gets `orphan` once per marker file name (which sessions were told is remembered under `$PENDING_MARKER_STATE_DIR`, else `claude-pending-marker` in the system temporary folder) |
| `label-guard` | Stop | Stops once when the last reply uses Greek letters or Roman numerals as labels. A Roman numeral counts at the start of a line with a space after its `.` or `)` (`i. `, `ii) `), so `i.e.` and `vi.mock` are not labels. A rewrite is never stopped again |
| `label-undefined-guard` | Stop | Stops once when the last reply uses an option ID (one to three capital letters and one or two digits, such as `A1` or `DH2`) without saying in the same reply what the option is, and asks to explain each ID. An ID counts as explained when it starts a list item, heading or table cell, or an explanation follows it; in bold with words after it (`**A3** both`), a short explanation is enough. So is a name after the ID and a space in a run of options (`(A1 keep / A2 drop)`), and a name of four characters or more just before the ID within parentheses (`(the width S2)`, `(the way to answer A1, the place C1)`); a line that starts with an ID, a space and its name explains it too. Digits that a Japanese counter follows (`VC1つ`, `PC5列`) are not IDs. An ID used only inside 「」 (on one line) is not read, as it repeats what someone said (`「A1 B1」と答えた`) or shows how to answer (`「A1・B1・…」`); an ID that is also used outside the brackets is read. Code, quotes and links are not read. Words such as `UTF8`, `MP3`, `F5` and `RQ2`, and paper sizes with a word about paper after them (`A4 用紙`), are skipped; add other names that take this shape (product names, for example) to `LABEL_UNDEFINED_GUARD_SKIP` (separated by commas or spaces) |
| `label-series-guard` | Stop | Stops once when the options of the last reply, read as list items (`-`, `*`, `+` or `1.`) that start with an option ID (one to three capital letters and one or two digits, maybe in bold), do not number each letter series from 1 without a gap, or when a series has only its first option (`E1` alone). An `A2` and an `A3` with no `A1`, as when numbers are carried on from an earlier reply, are stopped; a single item with another number than 1 passes, as it is more often a name (`R2`, `PR12`) than an option. Asks to number each series from 1, and to leave a lone proposal unnumbered. IDs inside sentences, code blocks, quoted lines and inline code are not read, and the words `label-undefined-guard` skips (`UTF8`, `F5`, `RQ2`, ..., and `LABEL_UNDEFINED_GUARD_SKIP`) are not IDs here either, unless an item of the same letters that is not skipped stands beside them (`D1` listed with `D2` is an option even when `D1` is skipped). A paper size with a word about paper after it (`A4 用紙`) is not an ID, unless it fills a gap in its series. A rewrite is never stopped again |
| `label-reply-guard` | UserPromptSubmit | When a short prompt (up to `LABEL_REPLY_GUARD_MAX` characters, default 300; a longer one is usually pasted text) names an option ID that the last three replies did not use, asks Claude to ask which option is meant instead of reading it as a typo for a nearby ID, and lists the IDs those replies used. IDs have the shape and skipped words of `label-undefined-guard`; a word in a path, name, file name or version (`docs/A1`, `intro-A1`, `A1.md`) is not read, while the second of two IDs joined by `/` or `-` (`A1/C2`, `A1-A3`) is. The replies are read from the end of the transcript, code and quotes included: all texts of the last three turns that have text, including those before a tool call (options are often followed by a tool call and a short closing line, or by a turn that only answers a notification such as a background task finishing) |
| `language-guard` | Stop | Stops when the last reply is mostly English |
| `turn-state` | Stop, PostToolUse (Monitor) | At the end of a turn, writes the background work still running to `<session>.stop.json` (see "turn-state" below). Returns nothing |
| `wago-verb-reminder` | PreToolUse (input to a browser page, sending a message, Write, Edit, Bash, PowerShell) | In Japanese text that goes out, or that an agent reads, lists verbs that are not Sino-Japanese compounds (native Japanese verbs). Auxiliary words (為る, 有る, 居る, 置く, 因る) are left out. With a verb table (`WAGO_VERBS_FILE`, else `wago-verbs.tsv` in `YHOOKY_DOCS_DIR`; tab-separated: the verb and what to say instead, other columns ignored, lines starting with `#` are comments), it lists only the verbs in the table, each with what to say instead. A verb is matched by its lexeme, so one line covers its inflected forms and kana spelling (確かめる also finds たしかめた); write the verb as UniDic's lexeme, usually in kanji (確かめる, not たしかめる), as a kana line matches only kana spellings. It also notes phrases that make the text read as machine-written or translated from English (translated terms and metaphors, words that seldom say anything, set phrases), with the cases where each may stay; quoted phrases (「…」, `>`) are not noted. The phrase patterns come from [yomiyasu](https://github.com/nanaism/yomiyasu) (see `THIRD-PARTY-NOTICES.md`). Actions that may send or publish something (sending a message, computer on a page, `gh pr create`/`edit` and `gh release create`/`edit`) cannot be taken back once seen, so it stops once per session and text (sent again, it goes through). Scripts run on a page (javascript_tool) are code and are not read. For Write and Edit, the README and HTML of a public repository (found with `gh api` and remembered for a day; counted as public when it cannot be found), and the documents an agent reads (see "Documents an agent reads"); Write and Edit are only noted. For gh, only a public repository (the one named by `-R`/`--repo`, else where the command runs); it reads the title, body and notes given in the command (inline or in a heredoc) and the files named by `--body-file`, `--notes-file` or `-F`. The dictionary is described under "Install" |
| `avoid-words-reminder` | PreToolUse (same as `wago-verb-reminder`) | In the same text as `wago-verb-reminder`, and stopping or noting in the same way, lists the words a table says not to use, with what to say instead and a note. The table is `AVOID_WORDS_FILE`, else `avoid-words.tsv` in `YHOOKY_DOCS_DIR`. It is tab-separated: word, what to say instead, a note shown after the word (free text, such as a reason or a source), and exceptions separated by `\|` (longer words that hold the word and may stay, such as 時間帯 (time slot), which holds 帯 (band)); only the word is required, and lines starting with `#` are comments. Words written only in ASCII match ignoring case and not inside a longer word of letters and digits. With the dictionary (see "Install"), other words match as words compared by lexeme: 並ぶ also finds 並んだ, ならんで and 並べば, and の側 finds 保存先の側 but not 側面, which is one word, so fewer exceptions are needed; without it, they match as text. Without the table, or when it cannot be read, it does nothing |

### commit-check

Sessions that work in one working tree can commit each other's lines (`git commit -a`, `git add <folder>`, `git commit -- <path>`). `yhooky commit-check` runs as git's pre-commit hook, where the index holds exactly what is about to be committed, however the command was written. `yhooky commit-check settle` runs as the post-commit hook and forgets the changes that are now committed.

Set it up in this order:

1. Install a yhooky that has `commit-check`
2. Turn on `stage-own-edit-reminder`, which records who changed what, and register `yhooky hook` for PreToolUse, PostToolUse and PostToolUseFailure as under "Setup"
3. Add the two hooks. To one repository, as `.git/hooks/pre-commit`:

   ```sh
   #!/bin/sh
   command -v yhooky >/dev/null || exit 0
   yhooky commit-check
   [ $? -ne 79 ]
   ```

   and `.git/hooks/post-commit`:

   ```sh
   #!/bin/sh
   command -v yhooky >/dev/null || exit 0
   exec yhooky commit-check settle
   ```

   Or, with git 2.54 or later, to every repository at once, beside the hooks each one has:

   ```sh
   git config --global hook.yhooky-check.command 'command -v yhooky >/dev/null || exit 0; yhooky commit-check; [ $? -ne 79 ]'
   git config --global hook.yhooky-check.event pre-commit
   git config --global hook.yhooky-settle.command 'command -v yhooky >/dev/null || exit 0; yhooky commit-check settle'
   git config --global hook.yhooky-settle.event post-commit
   ```

The pre-commit hook fails a commit only when `yhooky commit-check` exits with 79, which it does to stop one. A yhooky that is not on `PATH`, cannot be started, does not know the command (an older one) or crashes exits otherwise, so the commit goes through unchecked, with whatever it wrote to standard error left in sight.

Remove the files, or the settings, to turn it off.

A change stays on record until the file in the working tree is the same as in HEAD, or HEAD holds the file as the change left it, or its session puts back what was there before. A commit of only a part of a file leaves it on record.

- A commit is stopped when it takes a file that another session has such a record of, or that a command still running in another session has changed. The same session committing the same change to those files again goes through, and names them. It is stopped once even when the other session has since thrown its change away (`git restore .`, `git reset --hard`, `git stash` and the like), since the record stands until a commit
- A file no session has a record of, or that changed after the committing session's record, is named, and the commit goes through. So is a file that already held something HEAD does not when the committing session changed it (a change without a record underneath)
- The check does nothing outside Claude Code (no `CLAUDE_CODE_SESSION_ID`) and with `YHOOKY_OWN_LINES_ONLY=1` (set it where only a session's own lines are committed). While a merge or a cherry-pick is being committed, it looks only at the files that differ from the other side too
- When git fails or the check takes more than 4 seconds (`YHOOKY_COMMIT_CHECK_LIMIT_MS`), the commit is stopped once, saying that it was not checked. The post-commit hook takes 2 seconds at the most (`YHOOKY_SETTLE_LIMIT_MS`) and never fails; on a busy machine it may not get to every file, which then stays on record
- Records are kept under `$YHOOKY_CHANGED_STATE_DIR`, else `claude-yhooky-changed` in the system temporary folder, for 14 days; what was let through once, under `$YHOOKY_COMMIT_CHECK_STATE_DIR`, else `claude-yhooky-commit-check` there. Without the post-commit hook, a record ends only when a check finds HEAD holding it (by its bytes, or with `\n` for `\r\n`), or after the 14 days

What is recorded: the files an Edit, Write, MultiEdit or NotebookEdit changes, and those a Bash command changes and names, on its command line (also `{a,b}`, a redirect into a folder the command makes, `cp -t`, `dd of=`, and the files under a folder `cp` or `mv` is given) or in a script it runs. The matchers of the hooks must take in Bash and these edit tools.

What it misses (such a change is named, not stopped):

- Changes by hand, by the PowerShell tool or other tools, by a Bash call in the background or longer than a minute, and to files a command does not name (a glob, `git apply`, `git stash pop`, `rm -r <folder>`, a name put together from parts, a script the same command writes other than by a heredoc)
- Content of another session that a command of the committing session moves or copies, the committing command itself or an earlier one (`mv theirs own`, then a commit): it is this session's change, and is not named
- What the index holds apart from the working tree: the check reads who changed a file by what the working tree holds, so lines another session staged and then took out of the working tree are committed, named or not as the working tree's content says
- A change without a record that lands while a Bash call of the committing session runs, to a file that call names: it is recorded as that session's
- A change that lands while a call of the committing session is still held as running: a call refused by another hook or by the user ends unseen, and is held for up to 15 minutes
- A submodule's commit that another session moved (no file of the superproject changed)
- `git commit --no-verify`, `rebase`, `cherry-pick` and `revert` do not run the check

`git rebase` and `git cherry-pick` run the post-commit hook for each commit they make, so both take longer by that much per commit.

It may stop a commit where nothing is wrong: a command running in another session that only names a file which the committing session changes meanwhile; also for 15 minutes after such a command was interrupted, since its end is not seen.

### turn-state

At the end of a turn, writes to a file whether background work that lets Claude continue on its own (shells and Monitors awaiting completion, subagents, scheduled wakeups) is still running. Tools that read it (plugins, for example) can tell whether Claude is waiting for the user's input or for background work to finish.

- Location: `$TURN_STATE_DIR`, else `~/.claude/state/turn-state`
- `<session>.stop.json` (rewritten at every Stop): `{ "at": <ms>, "tasks": [...], "dropped": [...], "crons": <count> }`
  - `tasks`: the `background_tasks` of the Stop input that can finish on their own and wake Claude (`id`, `type`, `description`, `command`)
  - `dropped`: commands that run until stopped (development servers, watch, ...) and work matching `ignore_task` (such as watching a published page for comments, which only a person's input wakes). They do not wake Claude by finishing, so they are left out
  - `crons`: the number of `session_crons` (ScheduleWakeup, CronCreate, /loop)
- `<session>.monitors`: the task IDs of Monitors. The Stop input lists a Monitor as `type: "shell"`, so they are remembered from `tool_response.taskId` at PostToolUse and kept out of `dropped`

Commands that run until stopped, and work not to count, go in `~/.claude/hooks/turn-state.toml` (outside the rules folders, since rule files accept only rules).

```toml
[[resident]]
pattern = '(pnpm|npm|yarn|bun)(\s+run)?\s+(dev|start|serve|preview)(\s|$)'  # matched from the start of the command
except = ['\bbuild\b']                                                     # none may match

[[ignore_task]]
type = 'monitor'                                  # the same string as the type in background_tasks
description = '^live updates for artifact '       # regular expression matching somewhere in the description
```

A command is matched part by part: the commands it runs, as described under "How commands are read" below. Parts that only prepare (`cd`, `sleep`, `rm`, `echo`, ...) are skipped. Matching is done against the part as written, quotes included.

### other-repo-rules

Claude Code reads the `CLAUDE.md` of the folder a session starts in, of the folders above it, and of those below it. When a session works on another repository, that repository's `CLAUDE.md` is not read. This check adds its text as a note, once per session and file; a subagent gets it for itself, as it does not see what the session was given. The note arrives with the result of the first call there, so that call runs before Claude has read the rules.

To turn it on, add `"other-repo-rules"` to `builtins` in a rule file, and list the folders that hold your repositories in `~/.claude/hooks/other-repo-rules.toml` (or the file `OTHER_REPO_RULES_FILE` names). What a `CLAUDE.md` says is followed as instructions, so list only folders whose contents you trust.

```toml
folders = ["~/work"]      # the folders that hold your repositories, not the repositories themselves
owners = ["your-name"]    # optional: leave out repositories whose origin is not one of these GitHub owners'
skip = ["~/work/big"]     # optional: folders to leave out
```

- Paths in this file are absolute or start with `~/`
- `owners` does not apply to a repository without an `origin` or to a folder outside any repository: their rules are handed over
- Files: `CLAUDE.md`, `.claude/CLAUDE.md` and `CLAUDE.local.md`, in the folder of the file (or the one a command runs in) and in the folders above it, up to but not including the listed folder. Lines that import another file (`@path`) are handed over as written, and files under `.claude/rules/` are not handed over
- When a file is reached through a link, a read looks from the path given, and an edit from where the link leads
- A worktree that has none (when git ignores the file) gets the main checkout's. A worktree of the repository the session started in gets nothing, as the session already has its rules
- One note carries up to 8,000 characters of these files, all together. For a file that does not fit it gives the headings and asks to read the whole file before a change
- Compacting a conversation drops the notes. To hand the rules over again after it, run `yhooky hook` for `SessionStart` too:

```json
"SessionStart": [
  { "matcher": "compact", "hooks": [{ "type": "command", "command": "yhooky", "args": ["hook"], "timeout": 10 }] }
]
```

### How commands are read

The built-in checks that ask what a Bash or PowerShell command runs (`rm-junction-guard`, `push-check-reminder`, `private-word-guard`, `post-push-reminder`, `public-repo-writing-reminder`, `wago-verb-reminder`, `git-add-own-check`, `python-empty-heredoc-guard`, `other-repo-rules`, `stage-own-edit-reminder` (for a Bash call) and `turn-state`) read it in two ways. Rules in the rule files match the command's text as written instead, except `rewrite-command` rules, which match each command the first way (see "Rewriting a command"). The reading also says where a command starts in the text, when that is sure, and which heredoc bodies it opens; that is what a rewrite and `python-empty-heredoc-guard` use.

**Which commands run, and in which folder.** The command is read as the shell would read it:

- It is split at `&&`, `||`, `;`, `|`, `&`, parentheses and line ends outside quotes, and lines continued with `\` are joined. Words that only start the rest of a command (`VAR=value`, `sudo`, `env`, `nohup`, `timeout <n>`, `time`, `if`, `!` and the like) are taken off its start. An unclosed quote or parenthesis is read to the end of the command (bash would reject the command and run nothing).
- Quoted text, comments and heredoc bodies are data, not commands: a commit message or a PR body that mentions `git push` or `cd` runs nothing. Substitutions (`$(…)`, backquotes, `<(…)`, `>(…)`) run, also inside double quotes and in a heredoc whose delimiter is not quoted (`<<EOF`, unlike `<<'EOF'`).
- What is handed to a shell runs:
  - a quoted argument after `-c`, `/c` or `-Command` (`bash -c "…"`, `cmd /c "…"`, `pwsh -Command "…"`), but not after a command whose `-c` means something else (`grep -c`);
  - a heredoc given to a shell that reads its input (`bash <<'EOF'`, `cat <<'EOF' | bash`);
  - a heredoc written to a file that a later command runs (`cat > s.sh <<'EOF'`, then `bash s.sh`).
- The folder of a `git push` or a `gh pr`/`gh release` command starts from the hook's working folder. It follows the `cd` commands run before it (also `pushd`, `popd` and `Set-Location`), a relative one from the folder reached so far, then a `git -C <dir>` at the command's start (other options of git, such as `-c <key=value>`, may come before it). A `cd` inside a subshell, a substitution, a shell started inside or a function's body counts only there: `(cd x) && git push` pushes from the working folder. So does `cd x && y & git push`, as `&` sends all of `cd x && y` to the background. A folder named by a variable or a substitution (`cd "$dir"`) is not followed.
- A command given to the PowerShell tool is read with PowerShell's rules: a backquote escapes the next character, `@'…'@` and `@"…"@` are strings, `<# … #>` is a comment, and there are no heredocs.

**Whether a push or a `gh pr`/`gh release` command runs at all.** A shell can be handed text in more ways than the reading above follows, so these commands are also matched against the whole command with quoted text taken out. Text quoted after `-c`, `/c` or `-Command` is read too, except after a command for which `-c` takes no code (`grep -c`, `tar -c`). A push found only this way runs in the folder that the `cd`s before it reach, with the command split at `&&`, `||`, `;`, `|` and line ends outside quotes and heredoc bodies.

This match leaves out only text that is surely data, and only in a Bash command where every command run leaves the shell as it is and runs nothing it is given. Such commands are `cat`, `grep`, `rm`, `cd`, `echo`, `git add`, `git commit` and `git push` without an editor or a program option, `gh pr`, `gh issue`, `gh release`, `gh api` and the like. The command must also hold no assignment, no arithmetic, and no comment after other text on its line. The text left out is:

- comments that take a whole line;
- the body of a heredoc that holds no substitution and goes only to one of these:
  - a command that reads it as text (`git commit -F -`, `gh pr create --body-file -`);
  - an argument of `git commit` or `gh` (`gh pr create --body "$(cat <<'EOF' …)"`);
  - the output;
  - a text file (`.md`, `.txt` and the like) named as written.

So a PR body or a commit message that mentions `git push` is not taken for a push. A heredoc given to a script (`bash x.sh <<'EOF'`) or written to a script file still counts.

## Checking a draft before it is sent

A hook sees a draft only when a tool writes or sends it, and the built-in word checks look at a written file only when it is the README or an HTML page of a public repository, or a document an agent reads. A draft of a chat message or a pull request body kept in another file is therefore checked only when a tool sends it, and not at all when a person copies and sends it. `yhooky text-lint` checks such files on demand, wherever they are, like a linter in CI:

```sh
yhooky text-lint drafts/reply.md drafts/pr-body.md
```

For each finding it prints the file, the lines a rule's patterns matched (a built-in check names what it found in its message instead), the rule's id, and its message. A file with nothing found prints nothing:

```
drafts/reply.md:2: [text-lint-space]
Remove the space between Japanese text and Latin letters or digits.
```

It exits 0 when nothing was found and 1 when anything was found, whatever the rule's action; 2 when no file is given or a file cannot be read (the other files are still checked). Problems in rule files go to stderr as `problem: …`. A script that shows or sends the draft can stop on any status other than 0.

Rules are read from the same folders as for a hook (see "Rules"). When `CLAUDE_PROJECT_DIR` is not set, as when run from a shell, the project is found from the working folder.

Each file is checked as an input whose event is `TextLint`, with its path in `tool_input.file_path` and its text in `tool_input.content` (read as UTF-8; a byte order mark is removed and CRLF is read as LF). The input has no tool name, so a rule with `tools` does not match. A rule takes part by naming the event:

```toml
[[rule]]
id = "text-lint-space"
event = "TextLint"
fields = ["tool_input.content"]
all = ['[\p{Hiragana}\p{Katakana}\p{Han}] [A-Za-z0-9]|[A-Za-z0-9] [\p{Hiragana}\p{Katakana}\p{Han}]']
action = "context"
message = "Remove the space between Japanese text and Latin letters or digits."
```

The built-in word checks `wago-verb-reminder` and `avoid-words-reminder` take part when a rule file turns them on (`builtins = [...]`); the other built-in checks ignore a `TextLint` input. They read the file as they read a pull request body, leaving out Markdown code and URLs (in an `.html` file, tags), while rules read the file as it is. They only note what they find. Their tables and settings (`YHOOKY_DOCS_DIR`, `AVOID_WORDS_FILE`, `WAGO_VERBS_FILE`, `YHOOKY_UNIDIC_DIR`) come from the environment; the `env` block of Claude Code's `settings.json` reaches the commands Claude Code runs, but not a shell you open yourself. Without a verb table, `wago-verb-reminder` lists every native Japanese verb, so almost any Japanese text exits 1.

In a `yhooky test` case file, give the event in the case's input: `input = { hook_event_name = "TextLint", tool_input = { file_path = "draft.md", content = "これは AI の話" } }`.

## Commands

```sh
yhooky hook                   # run as a hook: input on stdin, answer on stdout
yhooky explain                # for the input on stdin, print what each rule returns, as JSON lines
yhooky check                  # read the rule files and report the rules that cannot be used, or whose action has no effect at their event
yhooky test <cases.toml>...   # check rules against example inputs (format in src/cases.rs)
yhooky text-lint <file>...    # check draft files with the TextLint rules and the built-in word checks; exits 1 when anything is found, 2 when a file cannot be read
yhooky language-check <f>     # list the turns of past transcripts that language-guard would stop
yhooky show-file <path>...    # open each file's folder in Explorer with the file selected, then minimize it (started by sendfile-to-ysidepaney)
yhooky notices                # print THIRD-PARTY-NOTICES.md and DEPENDENCY-LICENSES.txt, the licenses of code taken from other projects and of the crates yhooky is built from
```

## License

MIT OR Apache-2.0

Code taken from other projects keeps its own license: see `THIRD-PARTY-NOTICES.md`. The crates yhooky is built from keep theirs: see `DEPENDENCY-LICENSES.txt`, made with [cargo-about](https://github.com/EmbarkStudios/cargo-about). `yhooky notices` prints both.
