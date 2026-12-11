//! Turns Claude Code transcript records (one JSON object per line) into `ChatItem`s.
//! Only the needed fields are read; unknown or malformed records are skipped, never panic.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::model::*;
use crate::agent_history::text::{is_injected, one_line, parse_ms};

pub(crate) const SUMMARY_MAX: usize = 160;
pub(crate) const RESULT_MAX: usize = 20_000;
pub(crate) const PRETTY_MAX: usize = 4000;
pub(crate) const DIFF_MAX: usize = 400;
const DIFF_CONTEXT: usize = 3;

/// Incrementally builds a `Transcript` from records.
#[derive(Debug, Default)]
pub(crate) struct Builder {
    transcript: Transcript,
    tools: HashMap<String, usize>,
    keys: HashSet<String>,
    last_msg_id: Option<String>,
    seq: u64,
    rev: u64,
}

impl Builder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    /// Bumped on every change of the transcript.
    #[allow(dead_code)] // data-layer API, covered by tests
    pub fn revision(&self) -> u64 {
        self.rev
    }

    /// Marks that older history was cut off and puts the notice first.
    pub fn set_truncated_head(&mut self) {
        if self.transcript.truncated_head {
            return;
        }
        self.transcript.truncated_head = true;
        let key = self.unique_key("history-truncated");
        self.transcript.items.insert(0, ChatItem::Notice(Notice { key, kind: NoticeKind::HistoryTruncated, text: String::new() }));
        for idx in self.tools.values_mut() {
            *idx += 1;
        }
        self.rev += 1;
    }

    /// Feeds one JSONL line. Returns whether the transcript changed.
    pub fn push_line(&mut self, line: &str) -> bool {
        let line = line.trim();
        if line.is_empty() {
            return false;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else { return false };
        let before = self.rev;
        self.push_record(&value);
        self.rev != before
    }

    fn unique_key(&mut self, base: &str) -> String {
        let mut key = base.to_owned();
        while !self.keys.insert(key.clone()) {
            self.seq += 1;
            key = format!("{base}#{}", self.seq);
        }
        key
    }

    fn push(&mut self, item: ChatItem) {
        self.transcript.items.push(item);
        self.rev += 1;
    }

    fn notice(&mut self, base: &str, kind: NoticeKind, text: String) {
        let key = self.unique_key(base);
        self.push(ChatItem::Notice(Notice { key, kind, text }));
    }

    fn push_record(&mut self, v: &Value) {
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "user" | "assistant" | "system") {
            return;
        }
        if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return;
        }
        if self.transcript.session_id.is_none()
            && let Some(id) = v.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            self.transcript.session_id = Some(id.to_owned());
            self.rev += 1;
        }
        if self.transcript.cwd.is_none()
            && let Some(cwd) = v.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            self.transcript.cwd = Some(PathBuf::from(cwd));
            self.rev += 1;
        }
        let uuid = v.get("uuid").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        let base = uuid.unwrap_or_else(|| {
            self.seq += 1;
            format!("rec{}", self.seq)
        });
        let ts = v.get("timestamp").and_then(Value::as_str).and_then(parse_ms);
        match kind {
            "user" => self.user(v, &base, ts),
            "assistant" => self.assistant(v, &base, ts),
            _ => {
                let is_error = v.get("level").and_then(Value::as_str) == Some("error");
                let text = v.get("content").and_then(Value::as_str).map(str::trim).unwrap_or("");
                if is_error && !text.is_empty() {
                    self.notice(&base, NoticeKind::Error, text.to_owned());
                }
            }
        }
    }

    fn user(&mut self, v: &Value, base: &str, ts: Option<u64>) {
        if v.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
            self.notice(base, NoticeKind::Compacted, "Conversation compacted".to_owned());
            return;
        }
        let Some(content) = v.get("message").and_then(|m| m.get("content")) else { return };
        let mut texts: Vec<&str> = Vec::new();
        let mut images = 0usize;
        let mut results: Vec<&Value> = Vec::new();
        match content {
            Value::String(s) => texts.push(s),
            Value::Array(blocks) => {
                for block in blocks {
                    match block {
                        Value::String(s) => texts.push(s),
                        Value::Object(_) => match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = block.get("text").and_then(Value::as_str) {
                                    texts.push(t);
                                }
                            }
                            Some("image") => images += 1,
                            Some("tool_result") => results.push(block),
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        let patch = (results.len() == 1).then(|| v.get("toolUseResult")).flatten();
        for block in results {
            self.attach_result(block, patch);
        }
        let cleaned = clean_user_text(&texts.join("\n"));
        if let Some(cmd) = cleaned.command {
            self.notice(&format!("{base}#cmd"), NoticeKind::SlashCommand, cmd);
        }
        for out in cleaned.outputs {
            self.notice(&format!("{base}#out"), NoticeKind::CommandOutput, out);
        }
        let text = cleaned.text;
        if text.starts_with("[Request interrupted by user") {
            self.notice(&format!("{base}#int"), NoticeKind::Interrupted, text);
        } else if images > 0 || (!text.is_empty() && !is_injected(&text)) {
            let key = self.unique_key(base);
            self.push(ChatItem::User(UserMsg { key, text, images, ts_ms: ts }));
        }
    }

    fn attach_result(&mut self, block: &Value, tool_use_result: Option<&Value>) {
        let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else { return };
        let Some(&idx) = self.tools.get(id) else { return };
        let is_error = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let text = cap_result(&block_text(block.get("content")));
        let Some(ChatItem::Tool(tool)) = self.transcript.items.get_mut(idx) else { return };
        if let (ToolDetail::Edit { diff, .. }, Some(patch)) = (&mut tool.detail, tool_use_result)
            && !is_error
        {
            let lines = patch_diff(patch);
            if !lines.is_empty() {
                *diff = lines;
            }
        }
        tool.result = Some(ToolResult { text, is_error });
        self.rev += 1;
    }

    fn assistant(&mut self, v: &Value, base: &str, ts: Option<u64>) {
        let Some(message) = v.get("message") else { return };
        let model = message.get("model").and_then(Value::as_str).filter(|m| !m.is_empty() && *m != "<synthetic>").map(str::to_owned);
        let msg_id = message.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        if let Some(model) = &model
            && self.transcript.model.as_ref() != Some(model)
        {
            self.transcript.model = Some(model.clone());
            self.rev += 1;
        }
        let api_error = v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true);
        let blocks: Vec<&Value> = match message.get("content") {
            Some(Value::Array(blocks)) => blocks.iter().collect(),
            Some(s @ Value::String(_)) => vec![s],
            _ => return,
        };
        for (i, block) in blocks.into_iter().enumerate() {
            let sub = if i == 0 { base.to_owned() } else { format!("{base}#{i}") };
            if let Value::String(text) = block {
                self.assistant_text(text, &sub, msg_id.as_deref(), &model, ts, api_error);
                continue;
            }
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                    self.assistant_text(text, &sub, msg_id.as_deref(), &model, ts, api_error);
                }
                Some("thinking") => {
                    let text = block.get("thinking").and_then(Value::as_str).map(str::trim).unwrap_or("");
                    if !text.is_empty() {
                        let key = self.unique_key(&format!("{sub}#t"));
                        self.push(ChatItem::Thinking(ThinkingMsg { key, text: text.to_owned() }));
                    }
                }
                Some("tool_use") => self.tool_use(block),
                _ => {}
            }
        }
    }

    fn assistant_text(&mut self, text: &str, key: &str, msg_id: Option<&str>, model: &Option<String>, ts: Option<u64>, api_error: bool) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if api_error {
            self.notice(key, NoticeKind::Error, text.to_owned());
            return;
        }
        if let (Some(id), Some(ChatItem::Assistant(last))) = (msg_id, self.transcript.items.last_mut())
            && self.last_msg_id.as_deref() == Some(id)
        {
            last.markdown.push_str("\n\n");
            last.markdown.push_str(text);
            self.rev += 1;
            return;
        }
        let key = self.unique_key(key);
        self.last_msg_id = msg_id.map(str::to_owned);
        self.push(ChatItem::Assistant(AssistantMsg { key, markdown: text.to_owned(), model: model.clone(), ts_ms: ts }));
    }

    fn tool_use(&mut self, block: &Value) {
        let Some(id) = block.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else { return };
        if self.tools.contains_key(id) {
            return;
        }
        let name = block.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
        let empty = Value::Null;
        let input = block.get("input").unwrap_or(&empty);
        let (summary, detail) = tool_info(&name, input, self.transcript.cwd.as_deref());
        let key = self.unique_key(id);
        self.tools.insert(id.to_owned(), self.transcript.items.len());
        self.push(ChatItem::Tool(ToolCall { key, name, summary, detail, result: None }));
    }
}

struct Cleaned {
    command: Option<String>,
    outputs: Vec<String>,
    text: String,
}

/// Cuts the first `<tag>…</tag>` out of `text`; returns the inner text.
fn take_tag(text: &mut String, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)?;
    let inner_start = start + open.len();
    let (inner_end, end) = match text[inner_start..].find(&close) {
        Some(i) => (inner_start + i, inner_start + i + close.len()),
        None => (text.len(), text.len()),
    };
    let inner = text[inner_start..inner_end].to_owned();
    text.replace_range(start..end, "");
    Some(inner)
}

fn clean_user_text(raw: &str) -> Cleaned {
    let mut text = raw.to_owned();
    while take_tag(&mut text, "system-reminder").is_some() {}
    let name = take_tag(&mut text, "command-name");
    let args = take_tag(&mut text, "command-args");
    while take_tag(&mut text, "command-message").is_some() {}
    let command = name.map(|n| {
        let n = n.trim();
        match args.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            Some(a) => format!("{n} {a}"),
            None => n.to_owned(),
        }
    }).filter(|c| !c.is_empty());
    let mut outputs = Vec::new();
    for tag in ["local-command-stdout", "local-command-stderr"] {
        while let Some(out) = take_tag(&mut text, tag) {
            let out = out.trim();
            if !out.is_empty() {
                outputs.push(out.to_owned());
            }
        }
    }
    Cleaned { command, outputs, text: text.trim().to_owned() }
}

/// Text of a `tool_result` content: a string or a list of text blocks.
fn block_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| match b {
                Value::String(s) => Some(s.as_str()),
                _ => b.get("text").and_then(Value::as_str),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn cap_result(text: &str) -> String {
    match text.char_indices().nth(RESULT_MAX) {
        Some((cut, _)) => format!("{}\n…", &text[..cut]),
        None => text.to_owned(),
    }
}

fn cap_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

/// Diff lines from `toolUseResult.structuredPatch` hunks.
fn patch_diff(tool_use_result: &Value) -> Vec<DiffLine> {
    let Some(hunks) = tool_use_result.get("structuredPatch").and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for hunk in hunks {
        let Some(lines) = hunk.get("lines").and_then(Value::as_array) else { continue };
        for line in lines.iter().filter_map(Value::as_str) {
            let mut chars = line.chars();
            let kind = match chars.next() {
                Some('+') => DiffKind::Add,
                Some('-') => DiffKind::Del,
                Some(_) => DiffKind::Ctx,
                None => DiffKind::Ctx,
            };
            out.push(DiffLine { kind, text: chars.as_str().to_owned() });
            if out.len() >= DIFF_MAX {
                return out;
            }
        }
    }
    out
}

/// Simple line diff: common prefix/suffix as (trimmed) context, the middle as del + add.
pub(crate) fn simple_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old.iter().rev().zip(new.iter().rev()).take(max_suffix).take_while(|(a, b)| a == b).count();
    let mut out = Vec::new();
    let ctx = |s: &str| DiffLine { kind: DiffKind::Ctx, text: s.to_owned() };
    out.extend(old[prefix.saturating_sub(DIFF_CONTEXT)..prefix].iter().map(|s| ctx(s)));
    out.extend(old[prefix..old.len() - suffix].iter().map(|s| DiffLine { kind: DiffKind::Del, text: (*s).to_owned() }));
    out.extend(new[prefix..new.len() - suffix].iter().map(|s| DiffLine { kind: DiffKind::Add, text: (*s).to_owned() }));
    let tail = &old[old.len() - suffix..];
    out.extend(tail.iter().take(DIFF_CONTEXT).map(|s| ctx(s)));
    out
}

fn input_diff(name: &str, input: &Value) -> Vec<DiffLine> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let mut out = Vec::new();
    if name == "MultiEdit" {
        for edit in input.get("edits").and_then(Value::as_array).into_iter().flatten() {
            out.extend(simple_diff(&s(edit, "old_string"), &s(edit, "new_string")));
        }
    } else {
        out.extend(simple_diff(&s(input, "old_string"), &s(input, "new_string")));
    }
    out.truncate(DIFF_MAX);
    out
}

fn rel_path(path: &str, cwd: Option<&Path>) -> String {
    match cwd.and_then(|cwd| Path::new(path).strip_prefix(cwd).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => path.to_owned(),
    }
}

fn todo_status(s: &str) -> TodoStatus {
    match s {
        "in_progress" => TodoStatus::InProgress,
        "completed" | "done" => TodoStatus::Done,
        _ => TodoStatus::Pending,
    }
}

/// Questions of an AskUserQuestion input; entries without text are skipped, everything else is optional.
fn parse_questions(input: &Value) -> Vec<Question> {
    let text = |v: &Value, k: &str| {
        v.get(k).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned)
    };
    input
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let question = text(q, "question")?;
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|o| {
                    Some(QuestionOption { label: text(o, "label")?, description: text(o, "description") })
                })
                .collect();
            Some(Question {
                header: text(q, "header"),
                question,
                options,
                multi_select: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

/// One-line summary and typed detail of a tool call.
fn tool_info(name: &str, input: &Value, cwd: Option<&Path>) -> (String, ToolDetail) {
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_owned);
    let sum = |t: &str| one_line(t, SUMMARY_MAX);
    match name {
        "Bash" => {
            let command = s("command").unwrap_or_default();
            let first = command.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            (sum(first), ToolDetail::Bash { command, description: s("description").filter(|d| !d.trim().is_empty()) })
        }
        "Edit" | "MultiEdit" => {
            let path = rel_path(&s("file_path").unwrap_or_default(), cwd);
            (sum(&path), ToolDetail::Edit { path, diff: input_diff(name, input) })
        }
        "Write" => {
            let path = rel_path(&s("file_path").unwrap_or_default(), cwd);
            let lines = s("content").map(|c| c.lines().count()).unwrap_or(0);
            (sum(&path), ToolDetail::Write { path, lines })
        }
        "Read" => {
            let path = rel_path(&s("file_path").unwrap_or_default(), cwd);
            (sum(&path), ToolDetail::Read { path })
        }
        "Grep" | "Glob" => {
            let pattern = s("pattern").unwrap_or_default();
            (sum(&pattern), ToolDetail::Search { pattern, path: s("path").filter(|p| !p.is_empty()) })
        }
        "TodoWrite" => {
            let todos: Vec<TodoItem> = input
                .get("todos")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|t| TodoItem {
                    text: t.get("content").and_then(Value::as_str).unwrap_or("").to_owned(),
                    status: todo_status(t.get("status").and_then(Value::as_str).unwrap_or("")),
                })
                .collect();
            (sum(&format!("{} todos", todos.len())), ToolDetail::Todo(todos))
        }
        "Task" | "Agent" => {
            let description = s("description").unwrap_or_default();
            let detail = ToolDetail::Task {
                agent_type: s("subagent_type").filter(|a| !a.is_empty()),
                description: description.clone(),
                prompt: s("prompt").unwrap_or_default(),
            };
            (sum(&description), detail)
        }
        "WebFetch" | "WebSearch" => {
            let target = s(if name == "WebFetch" { "url" } else { "query" }).unwrap_or_default();
            (sum(&target), ToolDetail::Web { target })
        }
        "AskUserQuestion" if !parse_questions(input).is_empty() => {
            let questions = parse_questions(input);
            (sum(&questions[0].question), ToolDetail::Question(questions))
        }
        _ => {
            let first = input
                .as_object()
                .and_then(|o| o.values().find_map(Value::as_str))
                .unwrap_or("");
            let pretty = if input.is_null() { String::new() } else { serde_json::to_string_pretty(input).unwrap_or_default() };
            (sum(first), ToolDetail::Other { input_pretty: cap_chars(&pretty, PRETTY_MAX) })
        }
    }
}

#[cfg(test)]
mod tests;
