use serde_json::{Value, json};

use super::*;

fn build(lines: &[Value]) -> Transcript {
    let mut b = Builder::new();
    for l in lines {
        b.push_line(&l.to_string());
    }
    b.transcript().clone()
}

fn user(uuid: &str, content: Value) -> Value {
    json!({"type": "user", "uuid": uuid, "sessionId": "s1", "cwd": "/w/proj", "timestamp": "2026-01-01T00:00:01.500Z",
           "message": {"role": "user", "content": content}})
}

fn asst(uuid: &str, mid: &str, block: Value) -> Value {
    json!({"type": "assistant", "uuid": uuid, "sessionId": "s1", "cwd": "/w/proj",
           "message": {"id": mid, "role": "assistant", "model": "m-1", "content": [block]}})
}

fn tool_use(uuid: &str, id: &str, name: &str, input: Value) -> Value {
    asst(uuid, &format!("m-{uuid}"), json!({"type": "tool_use", "id": id, "name": name, "input": input}))
}

fn tool_result(uuid: &str, id: &str, content: Value, is_error: bool) -> Value {
    user(uuid, json!([{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error}]))
}

fn only_tool(t: &Transcript) -> &ToolCall {
    match &t.items[..] {
        [ChatItem::Tool(tc)] => tc,
        other => panic!("{other:?}"),
    }
}

#[test]
fn user_text_and_metadata() {
    let t = build(&[user("u1", json!("hello"))]);
    assert_eq!(t.session_id.as_deref(), Some("s1"));
    assert_eq!(t.cwd, Some(PathBuf::from("/w/proj")));
    match &t.items[..] {
        [ChatItem::User(m)] => {
            assert_eq!((m.text.as_str(), m.images.len(), m.ts_ms), ("hello", 0, Some(1_767_225_601_500)));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn assistant_blocks_of_one_message_merge() {
    let t = build(&[
        asst("a1", "m1", json!({"type": "text", "text": "one"})),
        asst("a2", "m1", json!({"type": "text", "text": "two"})),
        asst("a3", "m2", json!({"type": "text", "text": "three"})),
    ]);
    assert_eq!(t.items.len(), 2);
    match (&t.items[0], &t.items[1]) {
        (ChatItem::Assistant(a), ChatItem::Assistant(b)) => {
            assert_eq!(a.markdown, "one\n\ntwo");
            assert_eq!(b.markdown, "three");
            assert_eq!(a.model.as_deref(), Some("m-1"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(t.model.as_deref(), Some("m-1"));
}

#[test]
fn text_around_a_tool_use_is_not_merged() {
    let t = build(&[
        asst("a1", "m1", json!({"type": "text", "text": "before"})),
        asst("a2", "m1", json!({"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "/x"}})),
        asst("a3", "m1", json!({"type": "text", "text": "after"})),
    ]);
    assert_eq!(t.items.len(), 3);
}

#[test]
fn thinking_blocks() {
    let t = build(&[
        asst("a1", "m1", json!({"type": "thinking", "thinking": "  pondering ", "signature": "x"})),
        asst("a2", "m1", json!({"type": "thinking", "thinking": "", "signature": "x"})),
        asst("a3", "m1", json!({"type": "redacted_thinking", "data": "xx"})),
    ]);
    match &t.items[..] {
        [ChatItem::Thinking(m)] => assert_eq!(m.text, "pondering"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn synthetic_model_is_not_the_transcript_model() {
    let mut a = asst("a1", "m1", json!({"type": "text", "text": "x"}));
    a["message"]["model"] = json!("<synthetic>");
    let t = build(&[asst("a0", "m0", json!({"type": "text", "text": "y"})), a]);
    assert_eq!(t.model.as_deref(), Some("m-1"));
}

#[test]
fn bash_detail_and_summary() {
    let t = build(&[tool_use("a1", "t1", "Bash", json!({"command": "\nls -la\necho hi", "description": "list"}))]);
    let tc = only_tool(&t);
    assert_eq!(tc.key, "t1");
    assert_eq!(tc.summary, "ls -la");
    assert_eq!(tc.detail, ToolDetail::Bash { command: "\nls -la\necho hi".into(), description: Some("list".into()) });
    assert!(tc.pending());
}

#[test]
fn summary_is_capped() {
    let t = build(&[tool_use("a1", "t1", "Bash", json!({"command": "x".repeat(500)}))]);
    assert!(only_tool(&t).summary.chars().count() <= SUMMARY_MAX);
}

#[test]
fn paths_are_relative_to_cwd() {
    let t = build(&[
        user("u1", json!("hi")),
        tool_use("a1", "t1", "Read", json!({"file_path": "/w/proj/src/a.rs"})),
        tool_use("a2", "t2", "Write", json!({"file_path": "/elsewhere/b.txt", "content": "a\nb\nc\n"})),
    ]);
    match (&t.items[1], &t.items[2]) {
        (ChatItem::Tool(r), ChatItem::Tool(w)) => {
            assert_eq!(r.summary, "src/a.rs");
            assert!(matches!(&r.detail, ToolDetail::Read { path } if path == &r.summary));
            assert_eq!(w.summary, "/elsewhere/b.txt");
            assert_eq!(w.detail, ToolDetail::Write { path: "/elsewhere/b.txt".into(), lines: 3 });
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn search_task_web_other_details() {
    let t = build(&[
        tool_use("a1", "t1", "Grep", json!({"pattern": "foo.*", "path": "src"})),
        tool_use("a2", "t2", "Glob", json!({"pattern": "**/*.rs"})),
        tool_use("a3", "t3", "Task", json!({"description": "Explore", "prompt": "look", "subagent_type": "Explore"})),
        tool_use("a4", "t4", "WebFetch", json!({"url": "https://example.test", "prompt": "p"})),
        tool_use("a5", "t5", "WebSearch", json!({"query": "rust gpui"})),
        tool_use("a6", "t6", "Mystery", json!({"zeta": 1, "alpha": "first string"})),
        tool_use("a7", "t7", "Mystery", json!(null)),
    ]);
    let tools: Vec<&ToolCall> = t.items.iter().map(|i| match i { ChatItem::Tool(t) => t, o => panic!("{o:?}") }).collect();
    assert_eq!(tools[0].detail, ToolDetail::Search { pattern: "foo.*".into(), path: Some("src".into()) });
    assert_eq!(tools[0].summary, "foo.*");
    assert_eq!(tools[1].detail, ToolDetail::Search { pattern: "**/*.rs".into(), path: None });
    assert_eq!(tools[2].summary, "Explore");
    assert_eq!(tools[2].detail, ToolDetail::Task { agent_type: Some("Explore".into()), description: "Explore".into(), prompt: "look".into() });
    assert_eq!((tools[3].summary.as_str(), &tools[3].detail), ("https://example.test", &ToolDetail::Web { target: "https://example.test".into() }));
    assert_eq!(tools[4].detail, ToolDetail::Web { target: "rust gpui".into() });
    assert_eq!(tools[5].summary, "first string");
    assert!(matches!(&tools[5].detail, ToolDetail::Other { input_pretty } if input_pretty.contains("alpha")));
    assert_eq!((tools[6].summary.as_str(), &tools[6].detail), ("", &ToolDetail::Other { input_pretty: String::new() }));
}

#[test]
fn other_input_is_capped() {
    let t = build(&[tool_use("a1", "t1", "Mystery", json!({"blob": "y".repeat(10_000)}))]);
    match &only_tool(&t).detail {
        ToolDetail::Other { input_pretty } => {
            assert_eq!(input_pretty.chars().count(), PRETTY_MAX + 1);
            assert!(input_pretty.ends_with('…'));
        }
        o => panic!("{o:?}"),
    }
}

#[test]
fn todo_statuses() {
    let t = build(&[tool_use("a1", "t1", "TodoWrite", json!({"todos": [
        {"content": "a", "status": "pending", "activeForm": "A"},
        {"content": "b", "status": "in_progress", "activeForm": "B"},
        {"content": "c", "status": "completed", "activeForm": "C"},
        {"content": "d", "status": "weird"}
    ]}))]);
    let ToolDetail::Todo(items) = &only_tool(&t).detail else { panic!() };
    let st: Vec<_> = items.iter().map(|i| (i.text.as_str(), i.status)).collect();
    assert_eq!(st, [("a", TodoStatus::Pending), ("b", TodoStatus::InProgress), ("c", TodoStatus::Done), ("d", TodoStatus::Pending)]);
}

#[test]
fn tool_result_attaches_string_and_blocks() {
    let t = build(&[
        tool_use("a1", "t1", "Bash", json!({"command": "ls"})),
        tool_use("a2", "t2", "Bash", json!({"command": "bad"})),
        tool_result("u1", "t1", json!("out"), false),
        tool_result("u2", "t2", json!([{"type": "text", "text": "l1"}, {"type": "text", "text": "l2"}]), true),
        tool_result("u3", "unknown", json!("ignored"), false),
    ]);
    assert_eq!(t.items.len(), 2);
    let (ChatItem::Tool(a), ChatItem::Tool(b)) = (&t.items[0], &t.items[1]) else { panic!() };
    assert_eq!(a.result, Some(ToolResult { text: "out".into(), is_error: false, images: vec![] }));
    assert_eq!(b.result, Some(ToolResult { text: "l1\nl2".into(), is_error: true, images: vec![] }));
    assert!(t.last_pending_tool().is_none());
}

#[test]
fn result_is_capped_with_ellipsis_line() {
    let t = build(&[
        tool_use("a1", "t1", "Bash", json!({"command": "ls"})),
        tool_result("u1", "t1", json!("z".repeat(RESULT_MAX + 50)), false),
    ]);
    let text = &only_tool(&t).result.as_ref().unwrap().text;
    assert_eq!(text.chars().count(), RESULT_MAX + 2);
    assert!(text.ends_with("\n…"));
}

#[test]
fn last_pending_tool_is_the_last_unanswered_tool() {
    let t = build(&[
        tool_use("a1", "t1", "Bash", json!({"command": "one"})),
        tool_result("u1", "t1", json!("ok"), false),
        tool_use("a2", "t2", "Bash", json!({"command": "two"})),
    ]);
    assert_eq!(t.last_pending_tool().map(|t| t.key.as_str()), Some("t2"));
    assert!(Transcript::default().last_pending_tool().is_none());
}

#[test]
fn edit_diff_from_structured_patch() {
    let mut res = tool_result("u1", "t1", json!("edited"), false);
    res["toolUseResult"] = json!({"structuredPatch": [
        {"oldStart": 1, "lines": [" ctx", "-old", "+new", "+new2"]},
        {"oldStart": 9, "lines": ["", " tail"]}
    ]});
    let t = build(&[tool_use("a1", "t1", "Edit", json!({"file_path": "/w/proj/f.rs", "old_string": "zzz", "new_string": "yyy"})), res]);
    let ToolDetail::Edit { path, diff } = &only_tool(&t).detail else { panic!() };
    assert_eq!(path.replace('\\', "/"), "f.rs");
    let got: Vec<_> = diff.iter().map(|d| (d.kind, d.text.as_str())).collect();
    assert_eq!(got, [
        (DiffKind::Ctx, "ctx"), (DiffKind::Del, "old"), (DiffKind::Add, "new"), (DiffKind::Add, "new2"),
        (DiffKind::Ctx, ""), (DiffKind::Ctx, "tail")
    ]);
}

#[test]
fn edit_diff_falls_back_to_old_new_strings() {
    let t = build(&[tool_use("a1", "t1", "Edit", json!({"file_path": "f", "old_string": "a\nb\nc\nd\ne\nf\ng", "new_string": "a\nb\nc\nd\nX\nY\nf\ng"}))]);
    let ToolDetail::Edit { diff, .. } = &only_tool(&t).detail else { panic!() };
    let got: Vec<_> = diff.iter().map(|d| (d.kind, d.text.as_str())).collect();
    assert_eq!(got, [
        (DiffKind::Ctx, "b"), (DiffKind::Ctx, "c"), (DiffKind::Ctx, "d"),
        (DiffKind::Del, "e"), (DiffKind::Add, "X"), (DiffKind::Add, "Y"),
        (DiffKind::Ctx, "f"), (DiffKind::Ctx, "g")
    ]);
}

#[test]
fn multi_edit_concatenates_and_diff_is_capped() {
    let t = build(&[tool_use("a1", "t1", "MultiEdit", json!({"file_path": "f", "edits": [
        {"old_string": "a", "new_string": "b"},
        {"old_string": "c", "new_string": "d"}
    ]}))]);
    let ToolDetail::Edit { diff, .. } = &only_tool(&t).detail else { panic!() };
    assert_eq!(diff.len(), 4);
    let big = "l\n".repeat(1000);
    let t = build(&[tool_use("a1", "t1", "Edit", json!({"file_path": "f", "old_string": "", "new_string": big}))]);
    let ToolDetail::Edit { diff, .. } = &only_tool(&t).detail else { panic!() };
    assert_eq!(diff.len(), DIFF_MAX);
}

#[test]
fn simple_diff_edge_cases() {
    assert!(simple_diff("same", "same").iter().all(|d| d.kind == DiffKind::Ctx));
    assert_eq!(simple_diff("", "x").len(), 1);
    assert_eq!(simple_diff("x", "").len(), 1);
    assert!(simple_diff("", "").is_empty());
}

#[test]
fn sidechain_and_meta_are_skipped() {
    let mut side = user("u1", json!("sub"));
    side["isSidechain"] = json!(true);
    let mut meta = user("u2", json!("meta"));
    meta["isMeta"] = json!(true);
    let mut side_a = asst("a1", "m1", json!({"type": "text", "text": "x"}));
    side_a["isSidechain"] = json!(true);
    assert!(build(&[side, meta, side_a]).items.is_empty());
}

#[test]
fn system_reminders_are_stripped() {
    let t = build(&[
        user("u1", json!("<system-reminder>secret\nstuff</system-reminder>real question")),
        user("u2", json!([{"type": "text", "text": "<system-reminder>only</system-reminder>"}])),
    ]);
    match &t.items[..] {
        [ChatItem::User(m)] => assert_eq!(m.text, "real question"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn slash_command_and_output_notices() {
    let t = build(&[
        user("u1", json!("<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>")),
        user("u2", json!("<local-command-stdout>Set model</local-command-stdout>")),
        user("u3", json!("<local-command-stdout></local-command-stdout>")),
        user("u4", json!("<command-name>/clear</command-name><command-args></command-args>")),
    ]);
    let notices: Vec<_> = t.items.iter().map(|i| match i { ChatItem::Notice(n) => (n.kind, n.text.as_str()), o => panic!("{o:?}") }).collect();
    assert_eq!(notices, [
        (NoticeKind::SlashCommand, "/model opus"),
        (NoticeKind::CommandOutput, "Set model"),
        (NoticeKind::SlashCommand, "/clear"),
    ]);
}

#[test]
fn interrupted_and_compacted_notices() {
    let mut compact = user("u2", json!("A very long summary of the session"));
    compact["isCompactSummary"] = json!(true);
    let t = build(&[
        user("u1", json!([{"type": "text", "text": "[Request interrupted by user for tool use]"}])),
        compact,
    ]);
    match &t.items[..] {
        [ChatItem::Notice(a), ChatItem::Notice(b)] => {
            assert_eq!(a.kind, NoticeKind::Interrupted);
            assert_eq!(b.kind, NoticeKind::Compacted);
            assert!(!b.text.contains("summary"));
        }
        other => panic!("{other:?}"),
    }
}

const PNG_B64: &str = "iVBORw0KGgo=";

fn img_block(media_type: &str, data: &str) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}})
}

#[test]
fn empty_user_message_is_dropped_but_images_count() {
    let t = build(&[
        user("u1", json!("   ")),
        user("u2", json!([])),
        user("u3", json!([{"type": "text", "text": "look"}, img_block("image/png", PNG_B64), img_block("image/jpeg", PNG_B64)])),
        user("u4", json!([img_block("image/png", PNG_B64)])),
        user("u5", json!([{"type": "image", "source": {}}])),
    ]);
    match &t.items[..] {
        [ChatItem::User(a), ChatItem::User(b)] => {
            assert_eq!((a.text.as_str(), a.images.len()), ("look", 2));
            assert_eq!((b.text.as_str(), b.images.len()), ("", 1));
            match &a.images[..] {
                [ChatImage::Data { media_type: m1, bytes: b1 }, ChatImage::Data { media_type: m2, .. }] => {
                    assert_eq!((m1.as_str(), m2.as_str()), ("image/png", "image/jpeg"));
                    assert_eq!(&b1[..4], b"\x89PNG");
                }
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn bad_oversized_and_non_image_blocks_are_skipped() {
    assert!(parse_image_block(&img_block("image/png", "!!not base64!!")).is_none());
    assert!(parse_image_block(&img_block("image/png", "")).is_none());
    assert!(parse_image_block(&img_block("text/plain", PNG_B64)).is_none());
    assert!(parse_image_block(&json!({"type": "image", "source": {"type": "url", "url": "http://x/a.png"}})).is_none());
    assert!(parse_image_block(&json!({"type": "text", "text": "x"})).is_none());
    let big = base64::engine::general_purpose::STANDARD.encode(vec![7u8; IMAGE_MAX_BYTES + 1]);
    assert!(parse_image_block(&img_block("image/png", &big)).is_none());
    let ok = base64::engine::general_purpose::STANDARD.encode(vec![7u8; IMAGE_MAX_BYTES]);
    assert!(parse_image_block(&img_block("IMAGE/PNG", &ok)).is_some());
}

#[test]
fn image_placeholders_are_stripped_when_images_are_shown() {
    let t = build(&[user("u1", json!([
        {"type": "text", "text": "what is this [Image #1]?"},
        {"type": "text", "text": "[Image #2]"},
        img_block("image/png", PNG_B64),
        img_block("image/png", PNG_B64),
    ]))]);
    match &t.items[..] {
        [ChatItem::User(m)] => {
            assert_eq!(m.text, "what is this ?");
            assert_eq!(m.images.len(), 2);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(strip_image_placeholders("[Image #12] hi [Image #x] [Image #"), "hi [Image #x] [Image #");
    // Without a shown image the text stays untouched.
    let t = build(&[user("u2", json!("see [Image #1]"))]);
    assert!(matches!(&t.items[..], [ChatItem::User(m)] if m.text == "see [Image #1]" && m.images.is_empty()));
}

#[test]
fn image_paths_in_text_become_path_images() {
    let t = build(&[user("u1", json!("look at \"C:\\My Dir\\a.png\" and /tmp/b.JPG, not notes.txt or rel/c.png"))]);
    match &t.items[..] {
        [ChatItem::User(m)] => assert_eq!(
            m.images,
            vec![ChatImage::Path(PathBuf::from("C:\\My Dir\\a.png")), ChatImage::Path(PathBuf::from("/tmp/b.JPG"))]
        ),
        other => panic!("{other:?}"),
    }
    assert!(image_paths_in_text("plain text without paths").is_empty());
    assert_eq!(image_paths_in_text("/a/x.png /a/x.png"), vec![PathBuf::from("/a/x.png")]);
}

#[test]
fn tool_result_images_are_attached() {
    let t = build(&[
        tool_use("a1", "t1", "Read", json!({"file_path": "/w/proj/a.png"})),
        tool_result("r1", "t1", json!([{"type": "text", "text": "ok"}, img_block("image/png", PNG_B64), img_block("image/png", "@@")]), false),
    ]);
    let tool = only_tool(&t);
    let result = tool.result.as_ref().unwrap();
    assert_eq!(result.text, "ok");
    assert_eq!(result.images.len(), 1);
}

#[test]
fn api_error_and_system_error_become_error_notices() {
    let mut err = asst("a1", "m1", json!({"type": "text", "text": "API Error: boom"}));
    err["isApiErrorMessage"] = json!(true);
    let t = build(&[
        err,
        json!({"type": "system", "uuid": "s1", "level": "error", "content": "failed"}),
        json!({"type": "system", "uuid": "s2", "level": "info", "content": "fine"}),
    ]);
    assert_eq!(t.items.len(), 2);
    assert!(t.items.iter().all(|i| matches!(i, ChatItem::Notice(n) if n.kind == NoticeKind::Error)));
}

#[test]
fn malformed_and_unknown_records_are_ignored() {
    let mut b = Builder::new();
    for line in [
        "", "   ", "not json", "{", "[1,2]", "null", "{\"type\":\"summary\",\"summary\":\"x\"}",
        "{\"type\":\"queue-operation\"}", "{\"type\":\"user\"}", "{\"type\":\"user\",\"message\":{\"content\":5}}",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\"},{\"type\":\"mystery\"},7,null]}}",
        "{\"type\":\"assistant\",\"message\":\"str\"}",
    ] {
        assert!(!b.push_line(line), "{line}");
    }
    assert!(b.transcript().items.is_empty());
}

#[test]
fn duplicate_tool_use_ids_are_ignored_and_keys_unique() {
    let t = build(&[
        user("same", json!("a")),
        user("same", json!("b")),
        tool_use("a1", "t1", "Bash", json!({"command": "x"})),
        tool_use("a2", "t1", "Bash", json!({"command": "x"})),
        user("", json!("c")),
        user("", json!("d")),
        asst("same", "m9", json!({"type": "text", "text": "e"})),
    ]);
    assert_eq!(t.items.len(), 6);
    let keys: HashSet<&str> = t.items.iter().map(ChatItem::key).collect();
    assert_eq!(keys.len(), t.items.len());
}

#[test]
fn revision_changes_only_when_transcript_changes() {
    let mut b = Builder::new();
    assert!(b.push_line(&user("u1", json!("a")).to_string()));
    let rev = b.revision();
    assert!(!b.push_line("garbage"));
    assert_eq!(b.revision(), rev);
}

#[test]
fn truncated_head_notice_goes_first_and_keeps_tool_index() {
    let mut b = Builder::new();
    b.push_line(&tool_use("a1", "t1", "Bash", json!({"command": "x"})).to_string());
    b.set_truncated_head();
    b.set_truncated_head();
    b.push_line(&tool_result("u1", "t1", json!("ok"), false).to_string());
    let t = b.transcript();
    assert!(t.truncated_head);
    assert!(matches!(&t.items[0], ChatItem::Notice(n) if n.kind == NoticeKind::HistoryTruncated));
    assert_eq!(t.items.len(), 2);
    assert!(matches!(&t.items[1], ChatItem::Tool(tc) if !tc.pending()));
}

#[test]
fn ask_user_question_full_input() {
    let input = json!({"questions": [{
        "question": "Tea or coffee?", "header": "Drink", "multiSelect": false,
        "options": [{"label": "Tea", "description": "hot leaves"}, {"label": "Coffee"}]
    }]});
    let t = build(&[tool_use("a1", "t1", "AskUserQuestion", input)]);
    let tc = only_tool(&t);
    assert_eq!(tc.summary, "Tea or coffee?");
    let ToolDetail::Question(qs) = &tc.detail else { panic!("{:?}", tc.detail) };
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].header.as_deref(), Some("Drink"));
    assert!(!qs[0].multi_select);
    assert_eq!(qs[0].options.len(), 2);
    assert_eq!(qs[0].options[0].description.as_deref(), Some("hot leaves"));
    assert_eq!(qs[0].options[1], QuestionOption { label: "Coffee".into(), description: None });
}

#[test]
fn ask_user_question_missing_fields_and_multi_select() {
    let input = json!({"questions": [
        {"question": "Pick many", "multiSelect": true, "options": [{"label": "A"}, {"description": "no label"}]},
        {"header": "no text"},
        {"question": "Bare"}
    ]});
    let t = build(&[tool_use("a1", "t1", "AskUserQuestion", input)]);
    let ToolDetail::Question(qs) = &only_tool(&t).detail else { panic!() };
    assert_eq!(qs.len(), 2);
    assert!(qs[0].multi_select);
    assert_eq!(qs[0].options.len(), 1);
    assert_eq!(qs[0].header, None);
    assert!(qs[1].options.is_empty() && !qs[1].multi_select);
}

#[test]
fn ask_user_question_malformed_falls_back_to_other() {
    for input in [json!({}), json!({"questions": "x"}), json!({"questions": [{"header": "h"}]}), json!(null)] {
        let t = build(&[tool_use("a1", "t1", "AskUserQuestion", input)]);
        assert!(matches!(only_tool(&t).detail, ToolDetail::Other { .. }));
    }
}

fn with(mut v: Value, key: &str, val: Value) -> Value {
    v[key] = val;
    v
}

fn queued(uuid: &str, prompt: Value, mode: Option<&str>, origin: Option<Value>) -> Value {
    let mut att = json!({"type": "queued_command", "prompt": prompt, "source_uuid": "src"});
    if let Some(m) = mode {
        att["commandMode"] = json!(m);
    }
    if let Some(o) = origin {
        att["origin"] = o;
    }
    json!({"type": "attachment", "uuid": uuid, "sessionId": "s1", "timestamp": "2026-01-01T00:00:02.000Z", "attachment": att})
}

fn task_title(summary: Option<&str>, status: Option<&str>) -> SystemTitle {
    SystemTitle::Task { summary: summary.map(Into::into), status: status.map(Into::into) }
}

fn only_system(t: &Transcript) -> &SystemMsg {
    match &t.items[..] {
        [ChatItem::System(m)] => m,
        other => panic!("{other:?}"),
    }
}

const TASK_XML: &str = "<task-notification>\n<task-id>abc</task-id>\n<status>completed</status>\n<summary>Build finished</summary>\n<result>All 12 tests passed</result>\n</task-notification>";

#[test]
fn task_notification_record_becomes_system_row() {
    let rec = with(user("n1", json!(TASK_XML)), "origin", json!({"kind": "task-notification"}));
    let t = build(&[rec]);
    let m = only_system(&t);
    assert_eq!(m.kind, SystemKind::TaskNotification);
    assert_eq!(m.title, task_title(Some("Build finished"), Some("completed")));
    assert_eq!(m.body, "All 12 tests passed");
    assert_eq!(m.status.as_deref(), Some("completed"));
    assert!(m.ts_ms.is_some());
}

#[test]
fn task_notification_without_summary_or_result() {
    let rec = with(
        user("n1", json!("<task-notification><task-id>x</task-id><status>failed</status>boom</task-notification>")),
        "origin",
        json!({"kind": "task-notification"}),
    );
    let t = build(&[rec]);
    let m = only_system(&t);
    assert_eq!(m.title, task_title(None, Some("failed")));
    assert_eq!(m.body, "boom");
    assert_eq!(status_ok(m.status.as_deref().unwrap()), Some(false));
}

#[test]
fn peer_record_is_shown_despite_is_meta() {
    let rec = with(
        with(user("p1", json!("<msg>raw</msg>")), "isMeta", json!(true)),
        "origin",
        json!({"kind": "peer", "from": "sess-9", "name": "reviewer", "body": "please look at X"}),
    );
    let t = build(&[rec]);
    let m = only_system(&t);
    assert_eq!(m.kind, SystemKind::AgentMessage);
    assert_eq!(m.title, SystemTitle::Agent { name: Some("reviewer".into()) });
    assert_eq!(m.body, "please look at X");

    // No name: falls back to `from`, and the content when there is no body.
    let rec = with(
        with(user("p2", json!("<msg>raw text</msg>")), "isMeta", json!(true)),
        "origin",
        json!({"kind": "peer", "from": "sess-9"}),
    );
    let t = build(&[rec]);
    let m = only_system(&t);
    assert_eq!((&m.title, m.body.as_str()), (&SystemTitle::Agent { name: Some("sess-9".into()) }, "raw text"));
    // Neither name nor sender: the UI falls back to a generic label.
    let rec = with(
        with(user("p3", json!("<msg>x</msg>")), "isMeta", json!(true)),
        "origin",
        json!({"kind": "peer"}),
    );
    assert_eq!(only_system(&build(&[rec])).title, SystemTitle::Agent { name: None });
}

#[test]
fn meta_records_without_peer_origin_stay_hidden() {
    let rec = with(user("m1", json!("hidden")), "isMeta", json!(true));
    assert!(build(&[rec]).items.is_empty());
    let rec = with(with(user("m2", json!("hidden")), "isMeta", json!(true)), "origin", json!({"kind": "human"}));
    assert!(build(&[rec]).items.is_empty());
}

#[test]
fn human_origin_and_missing_origin_stay_user_messages() {
    let human = with(user("h1", json!("typed")), "origin", json!({"kind": "human", "promptSource": "typed"}));
    let plain = user("h2", json!("older cli"));
    let t = build(&[human, plain]);
    assert!(matches!(&t.items[..], [ChatItem::User(a), ChatItem::User(b)] if a.text == "typed" && b.text == "older cli"));
}

#[test]
fn unknown_origin_kind_is_other_system_row() {
    let rec = with(user("o1", json!("  something odd ")), "origin", json!({"kind": "weird"}));
    let t = build(&[rec]);
    let m = only_system(&t);
    assert_eq!((m.kind, m.body.as_str()), (SystemKind::Other, "something odd"));
}

#[test]
fn tool_result_with_origin_still_attaches() {
    let call = tool_use("a1", "t1", "Bash", json!({"command": "ls"}));
    let res = with(tool_result("r1", "t1", json!("ok"), false), "origin", json!({"kind": "task-notification"}));
    let t = build(&[call, res]);
    assert_eq!(only_tool(&t).result.as_ref().map(|r| r.text.as_str()), Some("ok"));
}

#[test]
fn human_queued_command_is_a_user_message() {
    let t = build(&[queued("q1", json!("do it next"), Some("prompt"), Some(json!({"kind": "human"})))]);
    match &t.items[..] {
        [ChatItem::User(m)] => assert_eq!(m.text, "do it next"),
        other => panic!("{other:?}"),
    }
    // No origin, no mode: still the user's.
    let t = build(&[queued("q2", json!("legacy"), None, None)]);
    assert!(matches!(&t.items[..], [ChatItem::User(m)] if m.text == "legacy"));
}

#[test]
fn queued_prompt_as_content_blocks() {
    let prompt = json!([{"type": "text", "text": "part one"}, {"type": "text", "text": "part two"}]);
    let t = build(&[queued("q1", prompt, Some("prompt"), None)]);
    assert!(matches!(&t.items[..], [ChatItem::User(m)] if m.text == "part one\npart two"));
}

#[test]
fn task_notification_queued_command_is_a_system_row() {
    let by_origin = queued("q1", json!(TASK_XML), Some("task-notification"), Some(json!({"kind": "task-notification", "producer": "bg"})));
    let t = build(&[by_origin]);
    assert_eq!(only_system(&t).title, task_title(Some("Build finished"), Some("completed")));
    let by_mode = queued("q2", json!([{"type": "text", "text": TASK_XML}]), Some("task-notification"), None);
    let t = build(&[by_mode]);
    assert_eq!(only_system(&t).kind, SystemKind::TaskNotification);
}

#[test]
fn malformed_queued_commands_fail_soft() {
    let none = json!({"type": "attachment", "uuid": "a", "attachment": {"type": "queued_command"}});
    let wrong_type = json!({"type": "attachment", "uuid": "b", "attachment": {"type": "hook_success", "prompt": "x"}});
    let numeric = queued("c", json!(42), Some("prompt"), None);
    let bad_origin = queued("d", json!("hi"), Some("prompt"), Some(json!("not an object")));
    let unknown_mode = queued("e", json!("bash cmd"), Some("bash"), None);
    let no_attachment = json!({"type": "attachment", "uuid": "f"});
    let t = build(&[none, wrong_type, numeric, unknown_mode, no_attachment]);
    assert!(t.items.is_empty());
    // A non-object origin is treated as absent: a plain prompt.
    let t = build(&[bad_origin]);
    assert!(matches!(&t.items[..], [ChatItem::User(m)] if m.text == "hi"));
}

#[test]
fn strip_tags_keeps_inner_text() {
    assert_eq!(strip_tags("<a>one</a>\n\n\n<b-c>two</b-c> x < y <3"), "one\n\ntwo x < y <3");
    assert_eq!(strip_tags("  plain  "), "plain");
    assert_eq!(strip_tags(""), "");
    assert_eq!(strip_tags("<>"), "<>");
}

#[test]
fn ansi_sequences_are_stripped() {
    assert_eq!(strip_ansi("\u{1b}[1mbold\u{1b}[0m plain"), "bold plain");
    assert_eq!(strip_ansi("\u{1b}[38;2;1;2;3m\u{25a0}\u{1b}[39m x"), "\u{25a0} x");
    assert_eq!(strip_ansi("a\u{1b}]0;title\u{7}b\u{1b}]8;;http://x\u{1b}\\c"), "abc");
    assert_eq!(strip_ansi("no escapes"), "no escapes");
    // A dangling escape at the end is dropped, never a panic.
    assert_eq!(strip_ansi("end\u{1b}"), "end");
    assert_eq!(strip_ansi("end\u{1b}[31"), "end");
}

fn command_records(name: &str, out: &str) -> Vec<Value> {
    vec![
        user("c1", json!(format!("<command-name>{name}</command-name>\n<command-message>x</command-message>\n<command-args></command-args>"))),
        user("c2", json!(format!("<local-command-stdout>{out}</local-command-stdout>"))),
    ]
}

#[test]
fn command_output_has_ansi_removed() {
    let t = build(&command_records("/context", "\u{1b}[1mContext\u{1b}[0m grid"));
    assert!(matches!(&t.items[..], [_, ChatItem::Notice(n)] if n.kind == NoticeKind::CommandOutput && n.text == "Context grid"));
}

const CONTEXT_MD: &str = "<local-command-stdout>## Context Usage\n\n| Category | Tokens |\n|---|---|\n| Messages | 10 |</local-command-stdout>";

#[test]
fn context_markdown_replaces_the_grid() {
    let mut recs = command_records("/context", "\u{1b}[31m grid \u{1b}[0m");
    recs.push(with(user("c3", json!(CONTEXT_MD)), "isMeta", json!(true)));
    let t = build(&recs);
    match &t.items[..] {
        [ChatItem::Notice(cmd), ChatItem::Notice(out)] => {
            assert_eq!(cmd.kind, NoticeKind::SlashCommand);
            assert_eq!(out.kind, NoticeKind::CommandMarkdown);
            assert!(out.text.starts_with("## Context Usage"), "{:?}", out.text);
            assert!(out.text.contains("| Messages | 10 |"));
            assert!(!out.text.contains("local-command"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn context_markdown_without_grid_adds_a_row() {
    let cmd = user("c1", json!("<command-name>/context</command-name>"));
    let meta = with(user("c3", json!("## Context Usage\n\nrows")), "isMeta", json!(true));
    let t = build(&[cmd, meta]);
    assert!(matches!(&t.items[..], [_, ChatItem::Notice(n)] if n.kind == NoticeKind::CommandMarkdown && n.text.ends_with("rows")));
}

#[test]
fn context_markdown_only_pairs_with_a_context_command() {
    // After another command, or on its own, the meta record stays hidden.
    let mut recs = command_records("/model", "Set model");
    recs.push(with(user("c3", json!(CONTEXT_MD)), "isMeta", json!(true)));
    let t = build(&recs);
    assert!(matches!(&t.items[..], [_, ChatItem::Notice(n)] if n.kind == NoticeKind::CommandOutput));
    let t = build(&[with(user("m", json!(CONTEXT_MD)), "isMeta", json!(true))]);
    assert!(t.items.is_empty());
    // Other meta text is still hidden after /context.
    let mut recs = command_records("/context", "grid");
    recs.push(with(user("c3", json!("hidden chatter")), "isMeta", json!(true)));
    let t = build(&recs);
    assert!(matches!(&t.items[..], [_, ChatItem::Notice(n)] if n.kind == NoticeKind::CommandOutput && n.text == "grid"));
}

fn system_rec(content: &str) -> Value {
    json!({"type": "system", "uuid": "sy1", "sessionId": "s1", "content": content, "level": "info"})
}

#[test]
fn unknown_command_becomes_a_system_row() {
    let t = build(&[system_rec("Unknown command: /foo")]);
    let m = only_system(&t);
    assert_eq!(m.title, SystemTitle::UnknownCommand("/foo".into()));
    assert_eq!(m.kind, SystemKind::Other);
    // Also when flagged meta, and with trailing text.
    let t = build(&[with(system_rec("Unknown command: /bar baz"), "isMeta", json!(true))]);
    assert_eq!(only_system(&t).title, SystemTitle::UnknownCommand("/bar".into()));
}

#[test]
fn other_system_records_stay_hidden_and_errors_stay_errors() {
    assert!(build(&[system_rec("Unknown command:")]).items.is_empty());
    assert!(build(&[system_rec("something else")]).items.is_empty());
    let mut err = system_rec("boom");
    err["level"] = json!("error");
    let t = build(&[err]);
    assert!(matches!(&t.items[..], [ChatItem::Notice(n)] if n.kind == NoticeKind::Error));
}

#[test]
fn compact_summary_record_is_the_compacted_notice() {
    let rec = with(user("k1", json!("This session is being continued...")), "isCompactSummary", json!(true));
    let t = build(&[rec]);
    assert!(matches!(&t.items[..], [ChatItem::Notice(n)] if n.kind == NoticeKind::Compacted));
}

/// Claude 2.1.346 writes some local commands (e.g. `/context` as the first thing in a session)
/// as `system` records with subtype `local_command` and the tags in top-level `content`.
#[test]
fn system_local_command_records_become_command_notices() {
    let cmd = json!({"type": "system", "subtype": "local_command", "uuid": "lc1", "sessionId": "s1", "level": "info",
        "content": "<command-name>/context</command-name>\n<command-message>context</command-message>\n<command-args></command-args>"});
    let out = json!({"type": "system", "subtype": "local_command", "uuid": "lc2", "sessionId": "s1", "level": "info",
        "content": "<local-command-stdout>\u{1b}[1mContext usage\u{1b}[0m</local-command-stdout>"});
    let meta = with(user("lc3", json!(CONTEXT_MD)), "isMeta", json!(true));
    let t = build(&[cmd, out, meta]);
    match &t.items[..] {
        [ChatItem::Notice(c), ChatItem::Notice(o)] => {
            assert_eq!((c.kind, c.text.as_str()), (NoticeKind::SlashCommand, "/context"));
            assert_eq!(o.kind, NoticeKind::CommandMarkdown);
        }
        other => panic!("{other:?}"),
    }
    let t = build(&[json!({"type": "system", "subtype": "local_command", "uuid": "lc4", "sessionId": "s1",
        "content": "<local-command-stdout>Closed memory</local-command-stdout>"})]);
    assert!(matches!(&t.items[..], [ChatItem::Notice(n)] if n.kind == NoticeKind::CommandOutput && n.text == "Closed memory"));
}
