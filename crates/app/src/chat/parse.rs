//! Turns Claude Code transcript records (one JSON object per line) into `ChatItem`s.
//! Only the needed fields are read; unknown or malformed records are skipped, never panic.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use serde_json::Value;

use super::model::*;
use crate::agent_history::text::{is_injected, one_line, parse_ms};

pub(crate) const SUMMARY_MAX: usize = 160;
pub(crate) const RESULT_MAX: usize = 20_000;
pub(crate) const PRETTY_MAX: usize = 4000;
pub(crate) const DIFF_MAX: usize = 400;
const DIFF_CONTEXT: usize = 3;
/// Images larger than this (decoded) are not shown.
pub(crate) const IMAGE_MAX_BYTES: usize = 10 * 1024 * 1024;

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
        if !matches!(kind, "user" | "assistant" | "system" | "attachment") {
            return;
        }
        // Meta records are harness chatter, except messages from other agents. Two are still
        // looked at: the `/context` usage table (user) and `Unknown command` (system).
        let hidden_meta =
            v.get("isMeta").and_then(Value::as_bool) == Some(true) && origin_kind(v.get("origin")) != Some("peer");
        if hidden_meta && !matches!(kind, "user" | "system") {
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
            "user" if hidden_meta => self.context_usage(v),
            "user" => self.user(v, &base, ts),
            "assistant" => self.assistant(v, &base, ts),
            "attachment" => self.attachment(v, &base, ts),
            _ => {
                let is_error = v.get("level").and_then(Value::as_str) == Some("error");
                let text = v.get("content").and_then(Value::as_str).map(str::trim).unwrap_or("");
                if let Some(name) = unknown_command(text) {
                    let key = self.unique_key(&base);
                    let title = SystemTitle::UnknownCommand(name);
                    self.push(ChatItem::System(SystemMsg {
                        key,
                        kind: SystemKind::Other,
                        title,
                        body: String::new(),
                        status: None,
                        ts_ms: ts,
                    }));
                } else if v.get("subtype").and_then(Value::as_str) == Some("local_command") {
                    // Same tags as a user-record command, only stored as a system record.
                    let cleaned = clean_user_text(text);
                    if let Some(cmd) = cleaned.command {
                        self.notice(&format!("{base}#cmd"), NoticeKind::SlashCommand, cmd);
                    }
                    for out in cleaned.outputs {
                        self.notice(&format!("{base}#out"), NoticeKind::CommandOutput, out);
                    }
                } else if is_error && !text.is_empty() && !hidden_meta {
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
        let (texts, images, results) = collect_content(content);
        let patch = (results.len() == 1).then(|| v.get("toolUseResult")).flatten();
        let results_empty = results.is_empty();
        for block in results {
            self.attach_result(block, patch);
        }
        if let Some(kind) = origin_kind(v.get("origin")).filter(|k| *k != "human")
            && results_empty
        {
            self.system(kind, v.get("origin"), &texts.join("\n"), base, ts);
            return;
        }
        self.user_text(&texts, images, base, ts);
    }

    /// The meta record that follows `/context` carries the usage as a markdown table: it takes
    /// the place of the ANSI grid the command printed.
    fn context_usage(&mut self, v: &Value) {
        let Some(content) = v.get("message").and_then(|m| m.get("content")) else { return };
        let (texts, _, _) = collect_content(content);
        let Some(markdown) = context_markdown(&texts.join("\n")) else { return };
        let items = &mut self.transcript.items;
        let is_context = |item: Option<&ChatItem>| {
            matches!(item, Some(ChatItem::Notice(n)) if n.kind == NoticeKind::SlashCommand
                && n.text.split_whitespace().next() == Some("/context"))
        };
        let n = items.len();
        if n >= 2
            && is_context(items.get(n - 2))
            && let Some(ChatItem::Notice(out)) = items.last_mut()
            && out.kind == NoticeKind::CommandOutput
        {
            out.kind = NoticeKind::CommandMarkdown;
            out.text = markdown;
            self.rev += 1;
        } else if n >= 1 && is_context(items.last()) {
            self.notice("context-usage", NoticeKind::CommandMarkdown, markdown);
        }
    }

    /// A queued prompt the agent absorbed mid-turn: the user's own, or a task notice.
    fn attachment(&mut self, v: &Value, base: &str, ts: Option<u64>) {
        let Some(att) = v.get("attachment") else { return };
        if att.get("type").and_then(Value::as_str) != Some("queued_command") {
            return;
        }
        let Some(prompt) = att.get("prompt") else { return };
        let (texts, images, _) = collect_content(prompt);
        let origin = att.get("origin");
        let mode = att.get("commandMode").and_then(Value::as_str);
        let injected = match (origin_kind(origin), mode) {
            (Some("human"), _) | (None, None | Some("prompt")) => None,
            (Some(kind), _) => Some(kind),
            (None, Some("task-notification")) => Some("task-notification"),
            (None, Some(_)) => return,
        };
        match injected {
            None => self.user_text(&texts, images, base, ts),
            Some(kind) => self.system(kind, origin, &texts.join("\n"), base, ts),
        }
    }

    fn system(&mut self, kind: &str, origin: Option<&Value>, raw: &str, base: &str, ts: Option<u64>) {
        let (kind, title, body, status) = system_content(kind, origin, raw);
        let key = self.unique_key(base);
        self.push(ChatItem::System(SystemMsg { key, kind, title, body, status, ts_ms: ts }));
    }

    fn user_text(&mut self, texts: &[&str], mut images: Vec<ChatImage>, base: &str, ts: Option<u64>) {
        let cleaned = clean_user_text(&texts.join("\n"));
        if let Some(cmd) = cleaned.command {
            self.notice(&format!("{base}#cmd"), NoticeKind::SlashCommand, cmd);
        }
        for out in cleaned.outputs {
            self.notice(&format!("{base}#out"), NoticeKind::CommandOutput, out);
        }
        let mut text = cleaned.text;
        if images.is_empty() {
            images.extend(image_paths_in_text(&text).into_iter().map(ChatImage::Path));
        } else {
            text = strip_image_placeholders(&text);
        }
        if text.starts_with("[Request interrupted by user") {
            self.notice(&format!("{base}#int"), NoticeKind::Interrupted, text);
        } else if !images.is_empty() || (!text.is_empty() && !is_injected(&text)) {
            let key = self.unique_key(base);
            self.push(ChatItem::User(UserMsg { key, text, images, ts_ms: ts }));
        }
    }

    fn attach_result(&mut self, block: &Value, tool_use_result: Option<&Value>) {
        let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else { return };
        let Some(&idx) = self.tools.get(id) else { return };
        let is_error = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let text = cap_result(&block_text(block.get("content")));
        let images: Vec<ChatImage> = match block.get("content") {
            Some(Value::Array(blocks)) => blocks.iter().filter_map(parse_image_block).collect(),
            _ => Vec::new(),
        };
        let Some(ChatItem::Tool(tool)) = self.transcript.items.get_mut(idx) else { return };
        if let (ToolDetail::Edit { diff, .. }, Some(patch)) = (&mut tool.detail, tool_use_result)
            && !is_error
        {
            let lines = patch_diff(patch);
            if !lines.is_empty() {
                *diff = lines;
            }
        }
        tool.result = Some(ToolResult { text, is_error, images });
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

/// `origin.kind` of a record or attachment.
fn origin_kind(origin: Option<&Value>) -> Option<&str> {
    origin?.get("kind")?.as_str()
}

/// Text pieces, images and `tool_result` blocks of a message `content` (a string or blocks).
fn collect_content(content: &Value) -> (Vec<&str>, Vec<ChatImage>, Vec<&Value>) {
    let mut texts: Vec<&str> = Vec::new();
    let mut images: Vec<ChatImage> = Vec::new();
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
                        Some("image") => images.extend(parse_image_block(block)),
                        Some("tool_result") => results.push(block),
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (texts, images, results)
}

/// Kind, title, body and task status of an injected (non-human) message.
fn system_content(kind: &str, origin: Option<&Value>, raw: &str) -> (SystemKind, SystemTitle, String, Option<String>) {
    let tag = |t: &str| {
        let mut copy = raw.to_owned();
        take_tag(&mut copy, t).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    };
    match kind {
        "task-notification" => {
            let summary = tag("summary").map(|s| one_line(&s, SUMMARY_MAX));
            let status = tag("status");
            let title = SystemTitle::Task { summary, status: status.as_deref().map(|s| one_line(s, 40)) };
            let body = tag("result").unwrap_or_else(|| {
                let mut rest = raw.to_owned();
                for t in ["summary", "status", "task-id"] {
                    take_tag(&mut rest, t);
                }
                strip_tags(&rest)
            });
            (SystemKind::TaskNotification, title, body, status)
        }
        "peer" => {
            let field = |k: &str| {
                origin.and_then(|o| o.get(k)).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            };
            let name = field("name").or_else(|| field("from")).map(|s| one_line(s, SUMMARY_MAX));
            let body = field("body").map(str::to_owned).unwrap_or_else(|| strip_tags(raw));
            (SystemKind::AgentMessage, SystemTitle::Agent { name }, body, None)
        }
        _ => (SystemKind::Other, SystemTitle::Other, raw.trim().to_owned(), None),
    }
}

/// The command name (with its slash) of a `Unknown command: /x` system record.
fn unknown_command(text: &str) -> Option<String> {
    let rest = text.strip_prefix("Unknown command:")?;
    let name = rest.split_whitespace().next()?;
    Some(name.to_owned())
}

/// The `## Context Usage` markdown inside the text of a meta record, without tags and colors.
pub(crate) fn context_markdown(text: &str) -> Option<String> {
    let mut rest = text.to_owned();
    let inner = take_tag(&mut rest, "local-command-stdout").unwrap_or_else(|| text.to_owned());
    let clean = strip_ansi(&inner);
    let start = clean.find("## Context Usage")?;
    Some(clean[start..].trim().to_owned())
}

/// Removes ANSI escape sequences (CSI, OSC and two-character escapes) from terminal output.
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: parameters and intermediates, then a final byte 0x40..=0x7E.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: up to BEL or ST (`ESC \`).
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            // `ESC x`: a single follow-up character (charset selection takes one more).
            Some('(' | ')') => {
                chars.next();
            }
            _ => {}
        }
    }
    out
}

/// Removes `<tag>` / `</tag>` markers (plain names only), keeps the text between them.
pub(crate) fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let name = after.strip_prefix('/').unwrap_or(after);
        let len = name.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')).count();
        if len > 0 && name.as_bytes()[0].is_ascii_alphabetic() && name[len..].starts_with('>') {
            out.push_str(&rest[..start]);
            rest = &name[len + 1..];
        } else {
            out.push_str(&rest[..start + 1]);
            rest = after;
        }
    }
    out.push_str(rest);
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    let mut joined = String::new();
    let mut blank = 0;
    for line in lines {
        if line.is_empty() {
            blank += 1;
            continue;
        }
        if !joined.is_empty() {
            joined.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        joined.push_str(line);
    }
    joined
}

/// An `image` block with a base64 source. Anything else (url sources, bad base64, empty or
/// oversized data, a non-image media type) is skipped.
fn parse_image_block(block: &Value) -> Option<ChatImage> {
    if block.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let source = block.get("source")?;
    if source.get("type").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    let media_type = source.get("media_type").and_then(Value::as_str)?.trim().to_ascii_lowercase();
    if !media_type.starts_with("image/") {
        return None;
    }
    let data = source.get("data").and_then(Value::as_str)?.trim();
    // Reject before decoding: base64 is 4 chars per 3 bytes.
    if data.is_empty() || data.len() / 4 * 3 > IMAGE_MAX_BYTES + 3 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    if bytes.is_empty() || bytes.len() > IMAGE_MAX_BYTES {
        return None;
    }
    Some(ChatImage::Data { media_type, bytes: Arc::from(bytes) })
}

/// Removes `[Image #N]` placeholders Claude Code leaves in the text of a pasted image.
pub(crate) fn strip_image_placeholders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[Image #") {
        let after = &rest[start + "[Image #".len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            out.push_str(&rest[..start]);
            rest = &after[digits + 1..];
        } else {
            out.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
        }
    }
    out.push_str(rest);
    // A placeholder on its own line leaves blank space behind: trim line ends and the whole.
    let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    lines.join("\n").trim().to_owned()
}

const IMAGE_EXTS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

/// Absolute paths of image files mentioned in a user message (quoted or plain tokens). The
/// files are not checked here; the renderer skips the missing ones.
pub(crate) fn image_paths_in_text(text: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |token: &str| {
        let token = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')'));
        if is_abs_image_path(token) {
            let path = PathBuf::from(token);
            if !out.contains(&path) {
                out.push(path);
            }
        }
    };
    let mut rest = text;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let Some(len) = after.find('"') else { break };
        push(&after[..len]);
        rest = &after[len + 1..];
    }
    // Plain tokens; quoted paths with spaces were handled above (their pieces fail the check).
    for token in text.split_whitespace() {
        push(token);
    }
    out
}

fn is_abs_image_path(token: &str) -> bool {
    let Some((_, ext)) = token.rsplit_once('.') else { return false };
    if !IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
        return false;
    }
    let b = token.as_bytes();
    token.starts_with('/') || (b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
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
            let out = strip_ansi(&out);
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
