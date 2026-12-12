//! Slash commands of Claude Code for the chat composer: the built-in catalog, skills and custom
//! commands found on disk (read-only, fail-soft), the suggestion list and the decision what
//! sending a command does. Everything here is pure or plain file IO, so it is all tested; the
//! popup itself lives in `mod.rs`.

use std::io::Read as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::agent_history::text::one_line;

/// The popup shows at most this many suggestions.
pub const SUGGESTION_MAX: usize = 12;
/// Only the head of a skill or command file is read (the frontmatter is at the top).
const FILE_READ_MAX: u64 = 16 * 1024;
/// Safety limits of the directory walk.
const MAX_FILES: usize = 500;
const MAX_DEPTH: usize = 5;
const DESCRIPTION_MAX: usize = 160;

/// What running the command does in Claude Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdKind {
    /// Prints into the transcript.
    Inline,
    /// Opens a TUI dialog that waits for keys.
    Dialog,
    /// A dialog only when no arguments are given; with arguments it prints inline.
    DialogWithoutArgs,
    /// Starts a normal model turn.
    Prompt,
    /// Changes the session (`/clear`, `/compact`, `/resume`, `/exit`).
    Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Builtin,
    UserSkill,
    ProjectSkill,
    UserCommand,
    ProjectCommand,
}

impl Source {
    pub fn is_skill(self) -> bool {
        matches!(self, Source::UserSkill | Source::ProjectSkill)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashCommand {
    /// Without the slash.
    pub name: String,
    pub aliases: Vec<String>,
    pub args_hint: Option<String>,
    pub description: String,
    pub kind: CmdKind,
    pub source: Source,
}

impl SlashCommand {
    fn answers_to(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name) || self.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
    }

    /// The popup shows the "opens in the terminal" badge for it, given whether arguments were typed.
    pub fn opens_dialog(&self, has_args: bool) -> bool {
        match self.kind {
            CmdKind::Dialog => true,
            CmdKind::DialogWithoutArgs => !has_args,
            _ => false,
        }
    }
}

/// name, aliases, argument hint, kind, description.
type BuiltinRow = (&'static str, &'static [&'static str], Option<&'static str>, CmdKind, &'static str);

use CmdKind::{Dialog, DialogWithoutArgs, Inline, Prompt, Session};

const BUILTINS: &[BuiltinRow] = &[
    ("add-dir", &[], Some("<path>"), Inline, "Add a working directory for this session"),
    ("advisor", &[], Some("[model]"), DialogWithoutArgs, "Configure the advisor model"),
    ("agents", &[], None, Inline, "List the configured subagents"),
    ("autocompact", &[], Some("[percent]"), DialogWithoutArgs, "Set when the conversation is compacted automatically"),
    ("btw", &[], Some("<question>"), Inline, "Ask a quick side question without adding to the conversation"),
    ("bug", &[], None, Dialog, "Send feedback about Claude Code"),
    ("clear", &["reset", "new"], None, Session, "Start a new conversation with empty context"),
    ("code-review", &["review"], Some("[target]"), Prompt, "Review code changes"),
    ("color", &[], Some("[color]"), Inline, "Set the prompt bar color of this session"),
    ("compact", &[], Some("[instructions]"), Session, "Free up context by summarizing the conversation"),
    ("config", &["settings"], Some("[key=value]"), DialogWithoutArgs, "Open the settings"),
    ("context", &[], None, Inline, "Show how the context window is used"),
    ("copy", &[], None, Dialog, "Copy the last response to the clipboard"),
    ("cost", &[], None, Dialog, "Show token usage and cost"),
    ("debug", &[], Some("[description]"), Prompt, "Troubleshoot the current session"),
    ("diff", &[], None, Dialog, "View the uncommitted changes and per-turn diffs"),
    ("doctor", &[], None, Prompt, "Diagnose the Claude Code installation"),
    ("effort", &[], Some("[low|medium|high|xhigh|max|auto]"), DialogWithoutArgs, "Set the reasoning effort"),
    ("exit", &["quit"], None, Session, "Exit Claude Code"),
    ("export", &[], Some("[filename]"), DialogWithoutArgs, "Export the conversation as plain text"),
    ("fast", &[], Some("[on|off]"), Inline, "Toggle fast mode"),
    ("feedback", &[], None, Dialog, "Send feedback about Claude Code"),
    ("help", &[], None, Dialog, "Show help and the available commands"),
    ("hooks", &[], None, Dialog, "View the hook configuration"),
    ("ide", &[], None, Dialog, "Manage the IDE integration"),
    ("init", &[], None, Prompt, "Create a CLAUDE.md file for the project"),
    ("insights", &[], None, Prompt, "Generate a report about your Claude Code sessions"),
    ("loop", &[], Some("[interval] [prompt]"), Prompt, "Run a prompt repeatedly on an interval"),
    ("mcp", &[], Some("[server]"), DialogWithoutArgs, "Manage MCP servers"),
    ("memory", &[], None, Dialog, "Edit the memory files"),
    ("model", &[], Some("[model]"), DialogWithoutArgs, "Set the AI model"),
    ("permissions", &["allowed-tools"], None, Dialog, "Manage the tool permission rules"),
    ("plan", &[], Some("[description]"), Inline, "Enter plan mode"),
    ("plugin", &[], None, DialogWithoutArgs, "Manage the plugins"),
    ("recap", &[], None, Inline, "Summarize the conversation so far"),
    ("release-notes", &["changelog"], None, Dialog, "View the release notes"),
    ("reload-skills", &[], None, Inline, "Reload skills and custom commands from disk"),
    ("rename", &[], Some("[name]"), Inline, "Rename the current session"),
    ("resume", &["continue"], Some("[session]"), DialogWithoutArgs, "Resume a previous conversation"),
    ("rewind", &["checkpoint", "undo"], None, Dialog, "Rewind the conversation or the code to an earlier point"),
    ("security-review", &[], None, Prompt, "Review pending changes for security issues"),
    ("simplify", &[], Some("[focus]"), Prompt, "Review changed code for reuse, quality and efficiency"),
    ("skills", &[], None, Dialog, "List the available skills"),
    ("stats", &[], None, Dialog, "Show usage statistics and activity"),
    ("status", &[], None, Dialog, "Show version, model, account and connectivity"),
    ("tasks", &[], None, Dialog, "List and manage background tasks"),
    ("theme", &[], None, Dialog, "Change the color theme"),
    ("usage", &[], None, Dialog, "Show plan usage limits"),
];

/// The built-in commands, alphabetical.
pub fn builtin_catalog() -> Vec<SlashCommand> {
    let mut all: Vec<SlashCommand> = BUILTINS
        .iter()
        .map(|&(name, aliases, hint, kind, description)| SlashCommand {
            name: name.to_owned(),
            aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
            args_hint: hint.map(str::to_owned),
            description: description.to_owned(),
            kind,
            source: Source::Builtin,
        })
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// Built-ins first, then the discovered skills and commands. A discovered command never shadows a
/// built-in name or alias, and the first of two with the same name wins (callers list project
/// entries before user ones).
pub fn merge_catalog(discovered: Vec<SlashCommand>) -> Vec<SlashCommand> {
    let mut all = builtin_catalog();
    for cmd in discovered {
        if !all.iter().any(|c| c.answers_to(&cmd.name)) {
            all.push(cmd);
        }
    }
    all
}

/// The command a name (without the slash) or alias refers to.
pub fn find<'a>(catalog: &'a [SlashCommand], name: &str) -> Option<&'a SlashCommand> {
    catalog.iter().find(|c| c.answers_to(name))
}

/// `/name args` split into the name (no slash) and the trimmed arguments. `None` when the text
/// is not a slash command.
pub fn split_command(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (name, args) = rest.split_at(end);
    (!name.is_empty()).then_some((name, args.trim()))
}

/// The first token after the slash while it is still being typed: `Some("mo")` for `/mo`, `None`
/// once there is whitespace (arguments started) or no leading slash.
pub fn typed_token(input: &str) -> Option<&str> {
    let rest = input.strip_prefix('/')?;
    (!rest.contains(char::is_whitespace)).then_some(rest)
}

/// Suggestions for the composer text: exact matches first, then prefix matches (shorter name
/// first), then substring matches. Empty when the text is not a bare `/token`.
pub fn suggestions<'a>(catalog: &'a [SlashCommand], input: &str) -> Vec<&'a SlashCommand> {
    let Some(token) = typed_token(input) else { return Vec::new() };
    if token.is_empty() {
        // A bare slash: the catalog in its own (alphabetical) order.
        return catalog.iter().take(SUGGESTION_MAX).collect();
    }
    let token = token.to_ascii_lowercase();
    let mut ranked: Vec<((u8, usize), &SlashCommand)> =
        catalog.iter().filter_map(|c| rank(c, &token).map(|r| (r, c))).collect();
    ranked.sort_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| a.name.cmp(&b.name)));
    ranked.into_iter().take(SUGGESTION_MAX).map(|(_, c)| c).collect()
}

/// (0 exact, 1 prefix, 2 substring; length of the matching name or alias).
fn rank(cmd: &SlashCommand, token: &str) -> Option<(u8, usize)> {
    std::iter::once(cmd.name.as_str())
        .chain(cmd.aliases.iter().map(String::as_str))
        .filter_map(|candidate| {
            let c = candidate.to_ascii_lowercase();
            let class = if c == token {
                0
            } else if c.starts_with(token) {
                1
            } else if c.contains(token) {
                2
            } else {
                return None;
            };
            Some((class, c.len()))
        })
        .min()
}

/// The part of `name` the typed token matched (for bold text); `None` when only an alias matched.
pub fn match_span(name: &str, token: &str) -> Option<Range<usize>> {
    if token.is_empty() {
        return None;
    }
    // ASCII lowercasing keeps byte offsets.
    let at = name.to_ascii_lowercase().find(&token.to_ascii_lowercase())?;
    Some(at..at + token.len())
}

/// The next highlighted row, wrapping around.
pub fn step_selection(selected: usize, len: usize, down: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let selected = selected.min(len - 1);
    if down { (selected + 1) % len } else { (selected + len - 1) % len }
}

/// What Enter or a click on a suggestion does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnterAction {
    /// Not a completion: send the composer text as it is.
    Send,
    /// Put the command into the composer and keep editing (it takes arguments).
    Complete(String),
    /// Put the command into the composer and send it (it takes no arguments).
    CompleteAndSend(String),
}

/// The composer text a command completes to: `/name`, plus a space when it takes arguments.
pub fn completion_text(cmd: &SlashCommand) -> String {
    if cmd.args_hint.is_some() { format!("/{} ", cmd.name) } else { format!("/{}", cmd.name) }
}

/// Completing `cmd` (a click, or Enter on a different command than the typed one).
pub fn complete_action(cmd: &SlashCommand) -> EnterAction {
    let text = completion_text(cmd);
    if cmd.args_hint.is_some() { EnterAction::Complete(text) } else { EnterAction::CompleteAndSend(text) }
}

/// Enter while the popup is open: when the highlighted command is exactly what was typed (or
/// nothing is highlighted) the text is sent, else the command is completed first.
pub fn enter_action(input: &str, selected: Option<&SlashCommand>) -> EnterAction {
    let Some(cmd) = selected else { return EnterAction::Send };
    match typed_token(input.trim()) {
        Some(token) if token.eq_ignore_ascii_case(&cmd.name) => EnterAction::Send,
        _ => complete_action(cmd),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picker {
    Model,
    Effort,
}

/// What sending the composer text does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashPlan {
    /// Type it into the terminal like any message.
    Send,
    /// Do not send: the toolbar picker covers it.
    OpenPicker(Picker),
    /// Send it, then show the terminal: the command opens a dialog there.
    SendThenTerminal { command: String },
}

pub fn slash_plan(text: &str, catalog: &[SlashCommand]) -> SlashPlan {
    let Some((name, args)) = split_command(text) else { return SlashPlan::Send };
    let Some(cmd) = find(catalog, name) else { return SlashPlan::Send };
    if cmd.source == Source::Builtin && args.is_empty() {
        match cmd.name.as_str() {
            "model" => return SlashPlan::OpenPicker(Picker::Model),
            "effort" => return SlashPlan::OpenPicker(Picker::Effort),
            _ => {}
        }
    }
    if cmd.opens_dialog(!args.is_empty()) {
        return SlashPlan::SendThenTerminal { command: format!("/{name}") };
    }
    SlashPlan::Send
}

// ---- discovery of skills and custom commands ------------------------------------------------

/// The interesting keys of a `---` frontmatter block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub argument_hint: Option<String>,
    /// `user-invocable: false` hides the skill from the slash menu.
    pub user_invocable: bool,
    /// Byte offset where the text after the frontmatter starts.
    pub body_start: usize,
}

impl Default for Frontmatter {
    fn default() -> Self {
        Self { name: None, description: None, argument_hint: None, user_invocable: true, body_start: 0 }
    }
}

fn unquote(value: &str) -> String {
    let v = value.trim();
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return v[1..v.len() - 1].to_owned();
        }
    }
    v.to_owned()
}

/// Parses YAML-ish frontmatter: only when `---` is the first line and a closing `---` follows;
/// anything else (including a missing end) is "no frontmatter". Indented lines continue the
/// previous value, so folded/literal scalars come out as one line.
pub fn parse_frontmatter(text: &str) -> Frontmatter {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else { return Frontmatter::default() };
    if first.trim_end() != "---" {
        return Frontmatter::default();
    }
    let mut offset = first.len();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut closed = false;
    for line in lines {
        offset += line.len();
        let t = line.trim_end_matches(['\r', '\n']);
        if t.trim_end() == "---" {
            closed = true;
            break;
        }
        if t.starts_with([' ', '\t']) {
            if let Some((_, value)) = entries.last_mut() {
                if !value.is_empty() {
                    value.push(' ');
                }
                value.push_str(t.trim());
            }
        } else if let Some((key, value)) = t.split_once(':') {
            let value = value.trim();
            let value = if matches!(value, ">" | "|" | ">-" | "|-" | ">+" | "|+") { "" } else { value };
            entries.push((key.trim().to_ascii_lowercase(), value.to_owned()));
        }
    }
    if !closed {
        return Frontmatter::default();
    }
    let mut fm = Frontmatter { body_start: offset, ..Frontmatter::default() };
    for (key, value) in entries {
        let value = unquote(&value);
        match key.as_str() {
            "name" if !value.is_empty() => fm.name = Some(value),
            "description" if !value.is_empty() => fm.description = Some(value),
            "argument-hint" | "argument_hint" if !value.is_empty() => fm.argument_hint = Some(value),
            "user-invocable" | "user_invocable" => fm.user_invocable = !value.eq_ignore_ascii_case("false"),
            _ => {}
        }
    }
    fm
}

/// The first meaningful line of a file body, used when there is no `description`.
fn first_body_line(body: &str) -> Option<String> {
    body.lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty() && *l != "---")
        .map(|l| one_line(l, DESCRIPTION_MAX))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(char::is_whitespace) && !name.contains(['/', '\\'])
}

/// One skill or command file found on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    path: PathBuf,
    /// The slash name when the file has no `name`: the directory (skill) or the stem (command),
    /// `dir:name` for commands in subfolders.
    fallback_name: String,
    source: Source,
}

fn sorted_entries(dir: &Path) -> Vec<std::fs::DirEntry> {
    let mut entries: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    entries
}

fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_none_or(|n| n.starts_with('.'))
}

fn scan_skills(root: &Path, source: Source, out: &mut Vec<Candidate>) {
    for entry in sorted_entries(root) {
        if out.len() >= MAX_FILES {
            return;
        }
        if is_hidden(&entry.file_name()) {
            continue;
        }
        let file = entry.path().join("SKILL.md");
        if file.is_file() {
            out.push(Candidate { path: file, fallback_name: entry.file_name().to_string_lossy().into_owned(), source });
        }
    }
}

fn scan_commands(dir: &Path, prefix: &str, depth: usize, source: Source, out: &mut Vec<Candidate>) {
    if depth > MAX_DEPTH {
        return;
    }
    for entry in sorted_entries(dir) {
        if out.len() >= MAX_FILES {
            return;
        }
        let file_name = entry.file_name();
        if is_hidden(&file_name) {
            continue;
        }
        let path = entry.path();
        let name = file_name.to_string_lossy();
        if path.is_dir() {
            scan_commands(&path, &format!("{prefix}{name}:"), depth + 1, source, out);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("md"))
            && path.is_file()
        {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(Candidate { path, fallback_name: format!("{prefix}{stem}"), source });
        }
    }
}

/// All skill and command files, project ones before user ones.
fn scan(claude_dir: Option<&Path>, cwd: Option<&Path>) -> Vec<Candidate> {
    let mut out = Vec::new();
    if let Some(cwd) = cwd {
        let root = cwd.join(".claude");
        scan_skills(&root.join("skills"), Source::ProjectSkill, &mut out);
        scan_commands(&root.join("commands"), "", 0, Source::ProjectCommand, &mut out);
    }
    if let Some(dir) = claude_dir {
        scan_skills(&dir.join("skills"), Source::UserSkill, &mut out);
        scan_commands(&dir.join("commands"), "", 0, Source::UserCommand, &mut out);
    }
    out
}

fn read_head(path: &Path) -> Option<String> {
    let mut buf = Vec::new();
    std::fs::File::open(path).ok()?.take(FILE_READ_MAX).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn parse_candidate(c: &Candidate) -> Option<SlashCommand> {
    let text = read_head(&c.path)?;
    let fm = parse_frontmatter(&text);
    if !fm.user_invocable {
        return None;
    }
    let name = fm.name.filter(|n| valid_name(n)).unwrap_or_else(|| c.fallback_name.clone());
    if !valid_name(&name) {
        return None;
    }
    let description = fm
        .description
        .map(|d| one_line(&d, DESCRIPTION_MAX))
        .filter(|d| !d.is_empty())
        .or_else(|| first_body_line(&text[fm.body_start.min(text.len())..]))
        .unwrap_or_default();
    Some(SlashCommand {
        name,
        aliases: Vec::new(),
        args_hint: fm.argument_hint.map(|h| one_line(&h, 60)).filter(|h| !h.is_empty()),
        description,
        kind: CmdKind::Prompt,
        source: c.source,
    })
}

type Stamp = Vec<(PathBuf, Option<SystemTime>)>;

fn stamp_of(candidates: &[Candidate]) -> Stamp {
    candidates
        .iter()
        .map(|c| (c.path.clone(), std::fs::metadata(&c.path).and_then(|m| m.modified()).ok()))
        .collect()
}

/// The skills and custom commands on disk (not the built-ins), project ones first.
#[cfg(test)]
fn discover(claude_dir: Option<&Path>, cwd: Option<&Path>) -> Vec<SlashCommand> {
    scan(claude_dir, cwd).iter().filter_map(parse_candidate).collect()
}

/// Remembers what the last scan saw (files and their mtimes) so a rescan only re-reads files
/// when something changed. Blocking IO: call it off the UI thread.
#[derive(Default)]
pub struct DiscoveryCache {
    primed: bool,
    stamp: Stamp,
    claude_dir: Option<PathBuf>,
    cwd: Option<PathBuf>,
}

impl DiscoveryCache {
    /// The new list of discovered commands, or `None` when nothing changed since the last call.
    pub fn refresh(&mut self, claude_dir: Option<&Path>, cwd: Option<&Path>) -> Option<Vec<SlashCommand>> {
        let candidates = scan(claude_dir, cwd);
        let stamp = stamp_of(&candidates);
        let same_roots = self.claude_dir.as_deref() == claude_dir && self.cwd.as_deref() == cwd;
        if self.primed && same_roots && stamp == self.stamp {
            return None;
        }
        self.primed = true;
        self.stamp = stamp;
        self.claude_dir = claude_dir.map(Path::to_path_buf);
        self.cwd = cwd.map(Path::to_path_buf);
        Some(candidates.iter().filter_map(parse_candidate).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat() -> Vec<SlashCommand> {
        builtin_catalog()
    }

    fn names<'a>(v: &[&'a SlashCommand]) -> Vec<&'a str> {
        v.iter().map(|c| c.name.as_str()).collect()
    }

    fn custom(name: &str, source: Source) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            aliases: vec![],
            args_hint: None,
            description: String::new(),
            kind: CmdKind::Prompt,
            source,
        }
    }

    #[test]
    fn builtin_table_is_sane() {
        let all = cat();
        assert!(all.len() >= 45);
        let mut seen = std::collections::HashSet::new();
        for c in &all {
            assert!(valid_name(&c.name), "{}", c.name);
            assert!(!c.description.is_empty(), "{} has no description", c.name);
            assert!(seen.insert(c.name.clone()), "duplicate {}", c.name);
            for a in &c.aliases {
                assert!(seen.insert(a.clone()), "alias {a} clashes");
            }
            assert_eq!(c.source, Source::Builtin);
        }
        assert!(all.windows(2).all(|w| w[0].name < w[1].name), "sorted");
        for omitted in ["todos", "ship"] {
            assert!(find(&all, omitted).is_none(), "{omitted} must not be built in");
        }
    }

    #[test]
    fn lookup_by_name_and_alias() {
        let all = cat();
        assert_eq!(find(&all, "clear").unwrap().name, "clear");
        for alias in ["reset", "new"] {
            assert_eq!(find(&all, alias).unwrap().name, "clear");
        }
        assert_eq!(find(&all, "settings").unwrap().name, "config");
        assert_eq!(find(&all, "QUIT").unwrap().name, "exit");
        assert_eq!(find(&all, "undo").unwrap().name, "rewind");
        assert_eq!(find(&all, "changelog").unwrap().name, "release-notes");
        assert!(find(&all, "nope").is_none());
        assert!(find(&all, "").is_none());
    }

    #[test]
    fn kinds_of_known_commands() {
        let all = cat();
        let kind = |n: &str| find(&all, n).unwrap().kind;
        assert_eq!(kind("model"), CmdKind::DialogWithoutArgs);
        assert_eq!(kind("help"), CmdKind::Dialog);
        assert_eq!(kind("context"), CmdKind::Inline);
        assert_eq!(kind("clear"), CmdKind::Session);
        assert_eq!(kind("init"), CmdKind::Prompt);
        assert_eq!(find(&all, "model").unwrap().args_hint.as_deref(), Some("[model]"));
        assert_eq!(find(&all, "help").unwrap().args_hint, None);
    }

    #[test]
    fn split_command_cases() {
        assert_eq!(split_command("/model opus"), Some(("model", "opus")));
        assert_eq!(split_command("  /model   opus  4 \n"), Some(("model", "opus  4")));
        assert_eq!(split_command("/help"), Some(("help", "")));
        assert_eq!(split_command("/"), None);
        assert_eq!(split_command("/ x"), None);
        assert_eq!(split_command("hello /x"), None);
        assert_eq!(split_command(""), None);
    }

    #[test]
    fn typed_token_cases() {
        assert_eq!(typed_token("/"), Some(""));
        assert_eq!(typed_token("/mo"), Some("mo"));
        assert_eq!(typed_token("/model "), None);
        assert_eq!(typed_token("/model x"), None);
        assert_eq!(typed_token("/a\nb"), None);
        assert_eq!(typed_token("mo"), None);
        assert_eq!(typed_token(" /mo"), None);
    }

    #[test]
    fn suggestions_rank_exact_prefix_then_substring() {
        let all = cat();
        assert_eq!(suggestions(&all, "/plan")[0].name, "plan");
        assert_eq!(suggestions(&all, "/undo")[0].name, "rewind");
        let s = suggestions(&all, "/re");
        let n = names(&s);
        // Prefix matches (names and aliases), shorter match first, then substring matches.
        assert_eq!(&n[..2], ["clear", "recap"], "{n:?}");
        for prefix in ["release-notes", "reload-skills", "rename", "resume", "rewind", "code-review"] {
            assert!(n.contains(&prefix), "{prefix} missing from {n:?}");
        }
        assert_eq!(n.last(), Some(&"security-review"), "{n:?}");
        assert_eq!(n.len(), 9, "{n:?}");
    }

    #[test]
    fn exact_beats_longer_prefix_and_prefix_beats_substring() {
        let all = vec![custom("x:init", Source::UserSkill), custom("initial", Source::UserSkill), custom("init", Source::UserSkill)];
        assert_eq!(names(&suggestions(&all, "/init")), ["init", "initial", "x:init"]);
    }

    #[test]
    fn suggestions_are_case_insensitive_and_capped() {
        let all = cat();
        assert_eq!(suggestions(&all, "/HEL")[0].name, "help");
        let s = suggestions(&all, "/");
        assert_eq!(s.len(), SUGGESTION_MAX);
        assert_eq!(s[0].name, "add-dir");
    }

    #[test]
    fn suggestions_only_for_a_bare_token() {
        let all = cat();
        for input in ["", "hello", "/model ", "/model opus", "/zzzz", " /help", "/usr/bin/x", "/a\nb"] {
            assert!(suggestions(&all, input).is_empty(), "{input:?}");
        }
    }

    #[test]
    fn match_span_marks_the_typed_part() {
        assert_eq!(match_span("compact", "com"), Some(0..3));
        assert_eq!(match_span("security-review", "rev"), Some(9..12));
        assert_eq!(match_span("Compact", "COM"), Some(0..3));
        assert_eq!(match_span("clear", "reset"), None);
        assert_eq!(match_span("clear", ""), None);
    }

    #[test]
    fn selection_wraps() {
        assert_eq!(step_selection(0, 3, true), 1);
        assert_eq!(step_selection(2, 3, true), 0);
        assert_eq!(step_selection(0, 3, false), 2);
        assert_eq!(step_selection(1, 3, false), 0);
        assert_eq!(step_selection(5, 3, true), 0);
        assert_eq!(step_selection(4, 0, true), 0);
        assert_eq!(step_selection(0, 1, false), 0);
    }

    #[test]
    fn completion_adds_a_space_only_for_commands_with_arguments() {
        let all = cat();
        assert_eq!(completion_text(find(&all, "model").unwrap()), "/model ");
        assert_eq!(completion_text(find(&all, "help").unwrap()), "/help");
        assert_eq!(complete_action(find(&all, "model").unwrap()), EnterAction::Complete("/model ".into()));
        assert_eq!(complete_action(find(&all, "help").unwrap()), EnterAction::CompleteAndSend("/help".into()));
    }

    #[test]
    fn enter_completes_a_different_command_and_sends_the_typed_one() {
        let all = cat();
        let help = find(&all, "help").unwrap();
        let compact = find(&all, "compact").unwrap();
        assert_eq!(enter_action("/he", Some(help)), EnterAction::CompleteAndSend("/help".into()));
        assert_eq!(enter_action("/help", Some(help)), EnterAction::Send);
        assert_eq!(enter_action("/HELP", Some(help)), EnterAction::Send);
        assert_eq!(enter_action("/comp", Some(compact)), EnterAction::Complete("/compact ".into()));
        assert_eq!(enter_action("/compact", Some(compact)), EnterAction::Send);
        // An alias typed in full still completes to the real name.
        let clear = find(&all, "clear").unwrap();
        assert_eq!(enter_action("/reset", Some(clear)), EnterAction::CompleteAndSend("/clear".into()));
        assert_eq!(enter_action("/he", None), EnterAction::Send);
    }

    fn plan(text: &str) -> SlashPlan {
        slash_plan(text, &cat())
    }

    #[test]
    fn plan_model_and_effort_without_arguments_open_the_pickers() {
        assert_eq!(plan("/model"), SlashPlan::OpenPicker(Picker::Model));
        assert_eq!(plan("  /model  "), SlashPlan::OpenPicker(Picker::Model));
        assert_eq!(plan("/effort"), SlashPlan::OpenPicker(Picker::Effort));
        assert_eq!(plan("/model opus"), SlashPlan::Send);
        assert_eq!(plan("/effort high"), SlashPlan::Send);
    }

    #[test]
    fn plan_dialogs_switch_to_the_terminal() {
        for cmd in ["/help", "/cost", "/usage", "/stats", "/status", "/hooks", "/theme", "/tasks", "/skills", "/memory"] {
            assert_eq!(plan(cmd), SlashPlan::SendThenTerminal { command: cmd.into() }, "{cmd}");
        }
        // Aliases keep what the user typed.
        assert_eq!(plan("/settings"), SlashPlan::SendThenTerminal { command: "/settings".into() });
        assert_eq!(plan("/changelog"), SlashPlan::SendThenTerminal { command: "/changelog".into() });
        // Dialog only without arguments.
        assert_eq!(plan("/config"), SlashPlan::SendThenTerminal { command: "/config".into() });
        assert_eq!(plan("/config verbose=true"), SlashPlan::Send);
        assert_eq!(plan("/resume"), SlashPlan::SendThenTerminal { command: "/resume".into() });
        assert_eq!(plan("/resume abc"), SlashPlan::Send);
        assert_eq!(plan("/mcp"), SlashPlan::SendThenTerminal { command: "/mcp".into() });
        // A plain Dialog command stays a dialog even with arguments.
        assert_eq!(plan("/help me"), SlashPlan::SendThenTerminal { command: "/help".into() });
    }

    #[test]
    fn plan_everything_else_is_sent() {
        for text in ["/context", "/compact", "/compact keep tests", "/clear", "/exit", "/init", "/btw why", "/agents", "/nope", "hello", "/", "", "fix /help text"] {
            assert_eq!(plan(text), SlashPlan::Send, "{text:?}");
        }
    }

    #[test]
    fn plan_custom_commands_are_prompts_and_never_hit_builtin_special_cases() {
        let all = merge_catalog(vec![custom("deploy", Source::ProjectCommand), custom("model", Source::UserSkill)]);
        assert_eq!(slash_plan("/deploy", &all), SlashPlan::Send);
        // A user skill named like a built-in does not shadow it.
        assert_eq!(slash_plan("/model", &all), SlashPlan::OpenPicker(Picker::Model));
        assert_eq!(all.iter().filter(|c| c.name == "model").count(), 1);
    }

    #[test]
    fn merge_keeps_the_first_of_duplicates_and_builtin_aliases_win() {
        let mut a = custom("deploy", Source::ProjectCommand);
        a.description = "project".into();
        let mut b = custom("deploy", Source::UserCommand);
        b.description = "user".into();
        let all = merge_catalog(vec![a, b, custom("reset", Source::UserSkill)]);
        let deploys: Vec<_> = all.iter().filter(|c| c.name == "deploy").collect();
        assert_eq!(deploys.len(), 1);
        assert_eq!(deploys[0].description, "project");
        assert!(all.iter().all(|c| c.name != "reset"));
        assert_eq!(all.len(), builtin_catalog().len() + 1);
    }

    #[test]
    fn dialog_badge_follows_kind_and_arguments() {
        let all = cat();
        let help = find(&all, "help").unwrap();
        let model = find(&all, "model").unwrap();
        let ctx = find(&all, "context").unwrap();
        assert!(help.opens_dialog(false) && help.opens_dialog(true));
        assert!(model.opens_dialog(false) && !model.opens_dialog(true));
        assert!(!ctx.opens_dialog(false));
    }

    // ---- frontmatter ----

    #[test]
    fn frontmatter_basic_keys() {
        let text = "---\nname: deploy\ndescription: \"Ship it\"\nargument-hint: [env]\nuser-invocable: true\n---\nBody here\n";
        let fm = parse_frontmatter(text);
        assert_eq!(fm.name.as_deref(), Some("deploy"));
        assert_eq!(fm.description.as_deref(), Some("Ship it"));
        assert_eq!(fm.argument_hint.as_deref(), Some("[env]"));
        assert!(fm.user_invocable);
        assert_eq!(&text[fm.body_start..], "Body here\n");
    }

    #[test]
    fn frontmatter_hidden_skill_and_crlf() {
        let fm = parse_frontmatter("---\r\nname: x\r\nuser-invocable: false\r\n---\r\nbody");
        assert!(!fm.user_invocable);
        assert_eq!(fm.name.as_deref(), Some("x"));
        let fm = parse_frontmatter("---\nuser-invocable: False\n---\n");
        assert!(!fm.user_invocable);
    }

    #[test]
    fn frontmatter_folded_and_continued_values() {
        let fm = parse_frontmatter("---\ndescription: >\n  first part\n  second part\nname: n\n---\n");
        assert_eq!(fm.description.as_deref(), Some("first part second part"));
        assert_eq!(fm.name.as_deref(), Some("n"));
        let fm = parse_frontmatter("---\ndescription: plain\n  more\n---\n");
        assert_eq!(fm.description.as_deref(), Some("plain more"));
    }

    #[test]
    fn frontmatter_missing_or_malformed_is_ignored() {
        for text in ["", "no frontmatter", "\n---\nname: x\n---\n", "---\nname: x\nno end", "---", "# Title\n---\nname: x\n---\n"] {
            assert_eq!(parse_frontmatter(text), Frontmatter::default(), "{text:?}");
        }
        // Junk lines inside a closed block are skipped.
        let fm = parse_frontmatter("---\n???\n: no key\nname: ok\n---\n");
        assert_eq!(fm.name.as_deref(), Some("ok"));
        let fm = parse_frontmatter("\u{feff}---\nname: bom\n---\n");
        assert_eq!(fm.name.as_deref(), Some("bom"));
        let fm = parse_frontmatter("---\nname:\ndescription: ''\n---\n");
        assert_eq!((fm.name, fm.description), (None, None));
    }

    // ---- discovery (temp dirs only) ----

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        claude: PathBuf,
        cwd: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join("claude");
        let cwd = tmp.path().join("proj");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        Fixture { _tmp: tmp, claude, cwd }
    }

    #[test]
    fn discovers_skills_and_commands_from_user_and_project() {
        let f = fixture();
        write(&f.claude.join("skills/pdf/SKILL.md"), "---\nname: pdf-tools\ndescription: Work with PDFs\n---\n# PDF\n");
        write(&f.claude.join("skills/plain/SKILL.md"), "# Plain skill\nlong text");
        write(&f.claude.join("skills/hidden/SKILL.md"), "---\nuser-invocable: false\n---\nx");
        write(&f.claude.join("skills/.dot/SKILL.md"), "x");
        write(&f.claude.join("skills/no-skill-file/readme.md"), "x");
        write(&f.claude.join("commands/review.md"), "---\ndescription: Review it\nargument-hint: <pr>\n---\nDo it");
        write(&f.claude.join("commands/git/sync.md"), "Sync the repo\nmore");
        write(&f.claude.join("commands/notes.txt"), "not a command");
        write(&f.cwd.join(".claude/skills/proj-skill/SKILL.md"), "---\ndescription: Project thing\n---\n");
        write(&f.cwd.join(".claude/commands/deploy.md"), "Deploy to prod");

        let found = discover(Some(&f.claude), Some(&f.cwd));
        let by = |n: &str| found.iter().find(|c| c.name == n).unwrap_or_else(|| panic!("{n} missing in {found:?}"));

        let pdf = by("pdf-tools");
        assert_eq!((pdf.source, pdf.kind), (Source::UserSkill, CmdKind::Prompt));
        assert_eq!(pdf.description, "Work with PDFs");
        assert_eq!(by("plain").description, "Plain skill");
        assert_eq!(by("review").source, Source::UserCommand);
        assert_eq!(by("review").args_hint.as_deref(), Some("<pr>"));
        assert_eq!(by("git:sync").description, "Sync the repo");
        assert_eq!(by("proj-skill").source, Source::ProjectSkill);
        assert_eq!(by("deploy").source, Source::ProjectCommand);
        for absent in ["hidden", ".dot", "no-skill-file", "notes"] {
            assert!(found.iter().all(|c| c.name != absent), "{absent} must not be listed");
        }
        // Project entries come before user ones.
        let pos = |n: &str| found.iter().position(|c| c.name == n).unwrap();
        assert!(pos("proj-skill") < pos("pdf-tools") && pos("deploy") < pos("review"));
    }

    #[test]
    fn discovery_without_dirs_or_cwd_is_empty_and_never_panics() {
        let f = fixture();
        assert!(discover(None, None).is_empty());
        assert!(discover(Some(&f.claude), None).is_empty());
        assert!(discover(Some(&f.claude.join("missing")), Some(&f.cwd.join("missing"))).is_empty());
    }

    #[test]
    fn discovery_skips_bad_files_and_names() {
        let f = fixture();
        std::fs::create_dir_all(f.claude.join("commands")).unwrap();
        std::fs::write(f.claude.join("commands/binary.md"), [0xff, 0xfe, 0x00, 0x41]).unwrap();
        write(&f.claude.join("commands/with space.md"), "x");
        write(&f.claude.join("skills/s/SKILL.md"), "---\nname: has space\n---\nbody line");
        let found = discover(Some(&f.claude), None);
        // A bad frontmatter name falls back to the directory name; a spaced file name is dropped.
        assert!(found.iter().any(|c| c.name == "s" && c.description == "body line"));
        assert!(found.iter().all(|c| c.name != "with space"));
    }

    #[test]
    fn discovery_respects_depth_and_count_limits() {
        let f = fixture();
        let deep = (0..MAX_DEPTH + 3).fold(f.claude.join("commands"), |p, i| p.join(format!("d{i}")));
        write(&deep.join("deep.md"), "x");
        write(&f.claude.join("commands/top.md"), "x");
        let found = discover(Some(&f.claude), None);
        assert!(found.iter().any(|c| c.name == "top"));
        assert!(found.iter().all(|c| !c.name.ends_with("deep")));
        for i in 0..MAX_FILES + 20 {
            write(&f.claude.join(format!("commands/c{i:04}.md")), "x");
        }
        assert!(discover(Some(&f.claude), None).len() <= MAX_FILES);
    }

    #[test]
    fn cache_reports_changes_only() {
        let f = fixture();
        write(&f.claude.join("commands/a.md"), "first");
        let mut cache = DiscoveryCache::default();
        let first = cache.refresh(Some(&f.claude), Some(&f.cwd)).expect("first scan always reports");
        assert_eq!(first.len(), 1);
        assert!(cache.refresh(Some(&f.claude), Some(&f.cwd)).is_none());
        // A new file shows up.
        write(&f.claude.join("commands/b.md"), "second");
        let next = cache.refresh(Some(&f.claude), Some(&f.cwd)).expect("changed");
        assert_eq!(next.len(), 2);
        assert!(cache.refresh(Some(&f.claude), Some(&f.cwd)).is_none());
        // A different working dir is a change even if the files are the same.
        assert!(cache.refresh(Some(&f.claude), None).is_some());
        // A removed file too.
        std::fs::remove_file(f.claude.join("commands/a.md")).unwrap();
        assert_eq!(cache.refresh(Some(&f.claude), None).expect("removed").len(), 1);
    }

    #[test]
    fn cache_first_refresh_of_an_empty_setup_still_reports() {
        let mut cache = DiscoveryCache::default();
        assert_eq!(cache.refresh(None, None), Some(Vec::new()));
        assert_eq!(cache.refresh(None, None), None);
    }
}
