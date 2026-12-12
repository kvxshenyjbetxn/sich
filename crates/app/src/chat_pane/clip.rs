//! Pure helpers for copying chat text and quoting a selection into the composer: the text each
//! row kind copies, the quote format and where the "ask about selection" pill goes.

use crate::chat::{ChatItem, DiffKind, TodoStatus, ToolCall, ToolDetail};

/// A quoted selection is cut at this many characters (then "…").
pub const MAX_QUOTE_CHARS: usize = 8000;

/// How long the copy button shows its check mark.
pub const COPIED_FLASH_MS: u64 = 1500;

/// Selection text with `\r\n` / `\r` turned into `\n`.
fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The markdown quote to put into the composer, or `None` when the selection is blank.
/// Every line gets a `> ` prefix (blank lines a bare `>`, without a trailing space); the quote
/// ends with an empty line so the caret lands below it. A composer that already has text keeps it,
/// the quote follows after a blank line.
pub fn quote_for_composer(existing: &str, selection: &str) -> Option<String> {
    let text = normalize(selection);
    let text = text.trim_start_matches('\n').trim_end();
    if text.trim().is_empty() {
        return None;
    }
    let cut: String = if text.chars().count() > MAX_QUOTE_CHARS {
        let mut head: String = text.chars().take(MAX_QUOTE_CHARS).collect();
        head.truncate(head.trim_end().len());
        head.push('\u{2026}');
        head
    } else {
        text.to_string()
    };
    let quoted: Vec<String> =
        cut.split('\n').map(|line| if line.trim().is_empty() { ">".to_string() } else { format!("> {line}") }).collect();
    let quote = quoted.join("\n");
    let before = existing.trim_end();
    Some(if before.trim().is_empty() { format!("{quote}\n\n") } else { format!("{before}\n\n{quote}\n\n") })
}

/// Raw text of a user message.
pub fn user_copy(text: &str) -> String {
    normalize(&super::logic::strip_paste_markers(text)).trim_end().to_string()
}

fn input_text(tool: &ToolCall) -> String {
    match &tool.detail {
        ToolDetail::Bash { command, .. } => command.clone(),
        ToolDetail::Edit { path, diff } => {
            let lines = diff.iter().map(|l| {
                let prefix = match l.kind {
                    DiffKind::Add => "+ ",
                    DiffKind::Del => "- ",
                    DiffKind::Ctx => "  ",
                };
                format!("{prefix}{}", l.text)
            });
            std::iter::once(path.clone()).chain(lines).collect::<Vec<_>>().join("\n")
        }
        ToolDetail::Write { path, .. } | ToolDetail::Read { path } => path.clone(),
        ToolDetail::Search { pattern, path } => match path.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => format!("{pattern}\n{p}"),
            None => pattern.clone(),
        },
        ToolDetail::Task { description, prompt, .. } => format!("{description}\n{prompt}"),
        ToolDetail::Web { target } => target.clone(),
        ToolDetail::Question(questions) => questions
            .iter()
            .map(|q| {
                let options = q.options.iter().enumerate().map(|(i, o)| match &o.description {
                    Some(d) => format!("{}. {} \u{2014} {d}", i + 1, o.label),
                    None => format!("{}. {}", i + 1, o.label),
                });
                std::iter::once(q.question.clone()).chain(options).collect::<Vec<_>>().join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        ToolDetail::Other { input_pretty } => input_pretty.clone(),
        ToolDetail::Todo(items) => items
            .iter()
            .map(|i| {
                let mark = match i.status {
                    TodoStatus::Done => "[x]",
                    TodoStatus::InProgress => "[~]",
                    TodoStatus::Pending => "[ ]",
                };
                format!("{mark} {}", i.text)
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// What a tool card copies: its input (command, path, diff...) and its output after a blank line.
/// Falls back to the one-line summary when the input has nothing to show.
pub fn tool_copy(tool: &ToolCall) -> String {
    let mut input = input_text(tool);
    if input.trim().is_empty() {
        input = tool.summary.clone();
    }
    let output = tool.result.as_ref().map(|r| r.text.trim_end()).filter(|t| !t.trim().is_empty());
    match output {
        Some(out) => format!("{}\n\n{out}", input.trim_end()),
        None => input.trim_end().to_string(),
    }
}

/// What the hover copy button of a row copies; `None` for rows without a copy button.
pub fn copy_text(item: &ChatItem) -> Option<String> {
    let text = match item {
        ChatItem::User(m) => user_copy(&m.text),
        ChatItem::Assistant(m) => m.markdown.trim_end().to_string(),
        ChatItem::Tool(t) => tool_copy(t),
        ChatItem::Thinking(_) | ChatItem::Notice(_) | ChatItem::System(_) => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

const PILL_GAP: f32 = 8.;
const PILL_MARGIN: f32 = 4.;
pub const PILL_H: f32 = 28.;

/// Estimated pill width for a label (icon, padding and `chars` characters of text).
pub fn pill_width(label: &str) -> f32 {
    40. + label.chars().count() as f32 * 7.
}

/// Half a text line: the press/release points sit mid-line, the pill must clear the whole line.
const HALF_LINE: f32 = 11.;

/// The point the pill is placed above: the release x, and the top of the selection's first line
/// (the higher of the press and release points), so the pill never covers selected text.
pub fn pill_anchor(down: (f32, f32), up: (f32, f32)) -> (f32, f32) {
    (up.0, down.1.min(up.1) - HALF_LINE)
}

/// Top-left of the pill in the coordinates of `area` = (x, y, w, h): centered over the mouse-up
/// point `(mx, my)` and just above it, below it when there is no room above, and kept
/// `PILL_MARGIN` inside the area (pinned to the left edge when the area is narrower than the pill).
pub fn pill_position(mouse: (f32, f32), area: (f32, f32, f32, f32), pill: (f32, f32)) -> (f32, f32) {
    let (ax, ay, aw, ah) = area;
    let (pw, ph) = pill;
    let lx = mouse.0 - ax;
    let ly = mouse.1 - ay;
    let max_x = (aw - pw - PILL_MARGIN).max(PILL_MARGIN);
    let x = (lx - pw / 2.).clamp(PILL_MARGIN, max_x);
    let above = ly - ph - PILL_GAP;
    let y = if above >= PILL_MARGIN { above } else { ly + PILL_GAP };
    let max_y = (ah - ph - PILL_MARGIN).max(PILL_MARGIN);
    (x, y.clamp(PILL_MARGIN, max_y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{AssistantMsg, DiffLine, Question, QuestionOption, ThinkingMsg, TodoItem, ToolResult, UserMsg};

    fn tool(detail: ToolDetail, summary: &str, result: Option<&str>) -> ToolCall {
        ToolCall {
            key: "t".into(),
            name: "T".into(),
            summary: summary.into(),
            detail,
            result: result.map(|t| ToolResult { text: t.into(), is_error: false, images: Vec::new() }),
        }
    }

    #[test]
    fn quote_prefixes_every_line() {
        assert_eq!(quote_for_composer("", "a\nb").unwrap(), "> a\n> b\n\n");
    }

    #[test]
    fn quote_blank_selection_is_none() {
        assert_eq!(quote_for_composer("x", ""), None);
        assert_eq!(quote_for_composer("x", " \n\t\r\n "), None);
    }

    #[test]
    fn quote_normalizes_crlf_and_trims_trailing_whitespace() {
        assert_eq!(quote_for_composer("", "a\r\nb\r\n\r\n  ").unwrap(), "> a\n> b\n\n");
        assert_eq!(quote_for_composer("", "a\rb").unwrap(), "> a\n> b\n\n");
        assert_eq!(quote_for_composer("", "\n\nhello  \n").unwrap(), "> hello\n\n");
    }

    #[test]
    fn quote_keeps_inner_blank_lines_without_trailing_space() {
        assert_eq!(quote_for_composer("", "a\n\nb").unwrap(), "> a\n>\n> b\n\n");
    }

    #[test]
    fn quote_keeps_indentation() {
        assert_eq!(quote_for_composer("", "  fn x() {\n    1\n  }").unwrap(), ">   fn x() {\n>     1\n>   }\n\n");
    }

    #[test]
    fn quote_appends_after_existing_text() {
        assert_eq!(quote_for_composer("hello", "a").unwrap(), "hello\n\n> a\n\n");
        assert_eq!(quote_for_composer("hello\n\n  ", "a").unwrap(), "hello\n\n> a\n\n");
    }

    #[test]
    fn quote_ignores_whitespace_only_existing_text() {
        assert_eq!(quote_for_composer("  \n", "a").unwrap(), "> a\n\n");
    }

    #[test]
    fn quote_truncates_long_selection() {
        let long = "x".repeat(MAX_QUOTE_CHARS + 500);
        let q = quote_for_composer("", &long).unwrap();
        assert_eq!(q, format!("> {}\u{2026}\n\n", "x".repeat(MAX_QUOTE_CHARS)));
        let exact = "y".repeat(MAX_QUOTE_CHARS);
        assert_eq!(quote_for_composer("", &exact).unwrap(), format!("> {exact}\n\n"));
    }

    #[test]
    fn quote_truncation_counts_chars_not_bytes() {
        let long = "\u{44e}".repeat(MAX_QUOTE_CHARS + 1);
        let q = quote_for_composer("", &long).unwrap();
        assert!(q.ends_with("\u{2026}\n\n"));
        assert_eq!(q.chars().filter(|c| *c == '\u{44e}').count(), MAX_QUOTE_CHARS);
    }

    #[test]
    fn user_copy_omits_paste_wrappers() {
        assert_eq!(user_copy("<pasted_content id=\"aa\">\nhello\n</pasted_content id=\"aa\">"), "hello");
    }

    #[test]
    fn user_copy_is_raw_text() {
        assert_eq!(user_copy("a\r\nb\n\n"), "a\nb");
    }

    #[test]
    fn tool_copy_bash_is_command_then_output() {
        let t = tool(ToolDetail::Bash { command: "ls -la".into(), description: Some("list".into()) }, "ls", Some("a\nb\n"));
        assert_eq!(tool_copy(&t), "ls -la\n\na\nb");
    }

    #[test]
    fn tool_copy_without_result_is_only_input() {
        let t = tool(ToolDetail::Bash { command: "ls".into(), description: None }, "ls", None);
        assert_eq!(tool_copy(&t), "ls");
        let blank = tool(ToolDetail::Bash { command: "ls".into(), description: None }, "ls", Some("  \n"));
        assert_eq!(tool_copy(&blank), "ls");
    }

    #[test]
    fn tool_copy_edit_has_path_and_prefixed_diff() {
        let diff = vec![
            DiffLine { kind: DiffKind::Ctx, text: "c".into() },
            DiffLine { kind: DiffKind::Del, text: "old".into() },
            DiffLine { kind: DiffKind::Add, text: "new".into() },
        ];
        let t = tool(ToolDetail::Edit { path: "src/a.rs".into(), diff }, "edit", None);
        assert_eq!(tool_copy(&t), "src/a.rs\n  c\n- old\n+ new");
    }

    #[test]
    fn tool_copy_falls_back_to_summary() {
        let t = tool(ToolDetail::Other { input_pretty: "  ".into() }, "Doing a thing", Some("done"));
        assert_eq!(tool_copy(&t), "Doing a thing\n\ndone");
    }

    #[test]
    fn tool_copy_search_task_web_todo_question() {
        let s = tool(ToolDetail::Search { pattern: "foo".into(), path: Some("src".into()) }, "s", None);
        assert_eq!(tool_copy(&s), "foo\nsrc");
        let s = tool(ToolDetail::Search { pattern: "foo".into(), path: Some(String::new()) }, "s", None);
        assert_eq!(tool_copy(&s), "foo");
        let t = tool(ToolDetail::Task { agent_type: None, description: "d".into(), prompt: "p".into() }, "s", None);
        assert_eq!(tool_copy(&t), "d\np");
        let w = tool(ToolDetail::Web { target: "https://x".into() }, "s", None);
        assert_eq!(tool_copy(&w), "https://x");
        let todo = tool(
            ToolDetail::Todo(vec![
                TodoItem { text: "a".into(), status: TodoStatus::Done },
                TodoItem { text: "b".into(), status: TodoStatus::Pending },
            ]),
            "s",
            None,
        );
        assert_eq!(tool_copy(&todo), "[x] a\n[ ] b");
        let q = tool(
            ToolDetail::Question(vec![Question {
                header: None,
                question: "Which?".into(),
                options: vec![
                    QuestionOption { label: "A".into(), description: Some("first".into()) },
                    QuestionOption { label: "B".into(), description: None },
                ],
                multi_select: false,
            }]),
            "s",
            None,
        );
        assert_eq!(tool_copy(&q), "Which?\n1. A \u{2014} first\n2. B");
    }

    #[test]
    fn copy_text_per_row_kind() {
        let user = ChatItem::User(UserMsg { key: "u".into(), text: "hi\n".into(), images: Vec::new(), ts_ms: None });
        assert_eq!(copy_text(&user).as_deref(), Some("hi"));
        let asst = ChatItem::Assistant(AssistantMsg { key: "a".into(), markdown: "**x**\n".into(), model: None, ts_ms: None });
        assert_eq!(copy_text(&asst).as_deref(), Some("**x**"));
        let empty = ChatItem::User(UserMsg { key: "u".into(), text: " ".into(), images: Vec::new(), ts_ms: None });
        assert_eq!(copy_text(&empty), None);
        let think = ChatItem::Thinking(ThinkingMsg { key: "k".into(), text: "t".into() });
        assert_eq!(copy_text(&think), None);
        let tl = ChatItem::Tool(tool(ToolDetail::Read { path: "/p".into() }, "s", Some("body")));
        assert_eq!(copy_text(&tl).as_deref(), Some("/p\n\nbody"));
    }

    const AREA: (f32, f32, f32, f32) = (100., 50., 600., 400.);

    #[test]
    fn pill_anchor_is_above_the_first_selected_line() {
        // Dragged downwards: the press is the top line.
        assert_eq!(pill_anchor((100., 200.), (300., 260.)), (300., 200. - HALF_LINE));
        // Dragged upwards: the release is the top line.
        assert_eq!(pill_anchor((100., 260.), (300., 200.)), (300., 200. - HALF_LINE));
        // One line.
        assert_eq!(pill_anchor((100., 230.), (300., 230.)), (300., 230. - HALF_LINE));
    }

    #[test]
    fn pill_sits_centered_above_the_point() {
        let (x, y) = pill_position((400., 250.), AREA, (100., 28.));
        assert_eq!(x, 300. - 50.);
        assert_eq!(y, 200. - 28. - PILL_GAP);
    }

    #[test]
    fn pill_is_clamped_to_the_left_and_right_edges() {
        let (x, _) = pill_position((100., 250.), AREA, (100., 28.));
        assert_eq!(x, PILL_MARGIN);
        let (x, _) = pill_position((700., 250.), AREA, (100., 28.));
        assert_eq!(x, 600. - 100. - PILL_MARGIN);
    }

    #[test]
    fn pill_goes_below_when_there_is_no_room_above() {
        let (_, y) = pill_position((300., 55.), AREA, (100., 28.));
        assert_eq!(y, 5. + PILL_GAP);
    }

    #[test]
    fn pill_stays_inside_a_tiny_area() {
        let (x, y) = pill_position((10., 10.), (0., 0., 50., 20.), (100., 28.));
        assert_eq!((x, y), (PILL_MARGIN, PILL_MARGIN));
        let (_, y) = pill_position((300., 900.), AREA, (100., 28.));
        assert!(y <= 400. - 28. - PILL_MARGIN);
    }

    #[test]
    fn pill_width_grows_with_the_label() {
        assert!(pill_width("Запитати") > pill_width("Ask"));
    }
}
