//! Row elements of the chat list. All decisions live in `rows.rs`; this only builds elements.

use std::collections::HashSet;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::base::SelectableText;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{Icon, Size, Sizable as _, Theme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Transformation, WeakEntity, div, percentage, px, relative, rgb,
};
use sich_proto::{AgentKind, AgentState};

use crate::agent_badge::{agent_icon_element, sidebar_model};
use crate::chat::{ChatImage, ChatItem, DiffKind, Notice, NoticeKind, SystemMsg, ToolCall, ToolDetail, ToolResult};
use crate::fonts::UI_MONO;
use crate::i18n::{Language, Tr, tr};
use crate::spin::Spin;
use crate::theme::Palette;

use super::rows::{
    DIFF_LINES, code_copy_id, code_copy_text, ToolStatus, clip_result, is_open, result_clip, markdown_title, system_icon, system_title, todo_style, tool_icon, tool_status,
    user_markdown,
};
use super::images::thumbnail;
use super::{COLUMN_W, ChatPane, SPIN_PERIOD};

/// Everything a row needs besides the item itself.
pub struct RowEnv<'a> {
    pub markdown: &'a dyn Fn(&str, &str) -> SharedString,
    pub theme: &'a Theme,
    pub palette: Palette,
    pub lang: Language,
    pub owner: WeakEntity<ChatPane>,
    pub agent_state: Option<AgentState>,
    /// Transcript-wide model, used when a row has none of its own.
    pub model: Option<&'a str>,
    /// The "expand everything" setting: the default state of thinking rows, tool cards and
    /// command output.
    pub expand_all: bool,
    /// Rows the user toggled away from that default (by item key).
    pub expanded: &'a HashSet<String>,
    pub show_all: &'a HashSet<String>,
    /// Key of the row whose copy button shows the check mark.
    pub copied: Option<&'a str>,
    /// Identity (`code_copy_id`) of the code block whose copy button shows the check mark.
    pub copied_code: Option<&'a str>,
}

fn md_id(prefix: &str, key: &str) -> ElementId {
    ElementId::Name(format!("{prefix}-{key}").into())
}

/// Plain text the window selection can select and copy. Colors and fonts come from the parent.
fn sel(prefix: &str, key: &str, text: impl Into<SharedString>) -> SelectableText {
    SelectableText::new(md_id(prefix, key), text)
}

fn group_name(ix: usize, key: &str) -> SharedString {
    format!("chat-row-{ix}-{key}").into()
}

/// The copy button in the corner of a row: invisible until the row (its `group`) is hovered, and
/// out of the layout flow. After a click it shows a check mark for a moment.
fn copy_button(group: &SharedString, ix: usize, key: &str, top: f32, right: f32, env: &RowEnv) -> AnyElement {
    let copied = env.copied == Some(key);
    let owner = env.owner.clone();
    let key_owned = key.to_string();
    let label = tr(env.lang, if copied { Tr::ChatCopied } else { Tr::ChatCopy });
    div()
        .absolute()
        .top(px(top))
        .right(px(right))
        .rounded(px(6.))
        .bg(rgb(env.palette.panel))
        .opacity(if copied { 1. } else { 0. })
        .group_hover(group.clone(), |style| style.opacity(1.))
        .child(
            Button::new(md_id("chat-copy", key))
                .ghost()
                .xsmall()
                .icon(Icon::new(if copied { Ic::Check } else { Ic::Copy }).size(px(12.)))
                .tooltip(label)
                .on_click(move |_, _, cx| {
                    let key = key_owned.clone();
                    let _ = owner.update(cx, |pane, cx| pane.copy_row(ix, &key, cx));
                }),
        )
        .into_any_element()
}

fn message_markdown(key: &str, source: &str, env: &RowEnv) -> TextView {
    let owner = env.owner.clone();
    TextView::markdown(md_id("chat-md", key), (env.markdown)(key, source))
        .selectable(true)
        .on_link_click(move |href, event, window, cx| {
            let _ = owner.update(cx, |pane, cx| pane.open_link(href, event, window, cx));
        })
}

/// The markdown of an assistant message. Every fenced code block gets a copy icon and a clickable
/// language label in its top-right corner (gpui-component's `code_block_actions` hook, which
/// replaces its own static label).
fn assistant_markdown(m: &crate::chat::AssistantMsg, env: &RowEnv) -> TextView {
    let owner = env.owner.clone();
    let row_key = m.key.clone();
    let copied_code = env.copied_code.map(str::to_string);
    let label_color = env.theme.muted_foreground;
    let copy_label = tr(env.lang, Tr::ChatCopy);
    let copied_label = tr(env.lang, Tr::ChatCopied);
    message_markdown(&m.key, &m.markdown, env)
        .code_block_actions(move |block, _, _| {
            let code = code_copy_text(block.code().as_ref());
            let id = code_copy_id(&row_key, &code);
            let copied = copied_code.as_deref() == Some(id.as_str());
            let copy = {
                let owner = owner.clone();
                let (row_key, code) = (row_key.clone(), code.clone());
                move |cx: &mut gpui_kit::App| {
                    let (row_key, code) = (row_key.clone(), code.clone());
                    let _ = owner.update(cx, |pane, cx| pane.copy_code(&row_key, code, cx));
                }
            };
            let label = block.lang().filter(|l| !l.is_empty()).map(|lang| {
                let copy = copy.clone();
                div()
                    .id("code-lang")
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(label_color)
                    .child(lang)
                    .on_click(move |_, _, cx| copy(cx))
            });
            h_flex().items_center().gap(px(2.)).children(label).child(
                Button::new("code-copy")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(if copied { Ic::Check } else { Ic::Copy }).size(px(12.)))
                    .tooltip(if copied { copied_label } else { copy_label })
                    .on_click(move |_, _, cx| copy(cx)),
            )
        })
}

/// One list row: padding, centered column, per-row spacing.
pub fn render_row(
    item: &ChatItem,
    ix: usize,
    last: bool,
    turn_start: bool,
    env: &RowEnv,
    
) -> AnyElement {
    let body = match item {
        ChatItem::User(m) => user_row(m, ix, env),
        ChatItem::Assistant(m) => {
            let header = turn_start.then(|| turn_header(m.model.as_deref().or(env.model), env));
            let text = div()
                .w_full()
                .min_w_0()
                .text_size(px(13.))
                .text_color(env.theme.foreground)
                .child(assistant_markdown(m, env));
            let group = group_name(ix, &m.key);
            v_flex()
                .relative()
                .group(group.clone())
                .w_full()
                .gap(px(4.))
                .children(header)
                .child(text)
                .child(copy_button(&group, ix, &m.key, 0., 0., env))
                .into_any_element()
        }
        ChatItem::Thinking(m) => {
            let header = turn_start.then(|| turn_header(env.model, env));
            let open = is_open(env.expand_all, env.expanded.contains(&m.key));
            let key = m.key.clone();
            let owner = env.owner.clone();
            let muted = rgb(env.palette.muted);
            let toggle = h_flex()
                .id(("chat-think", ix))
                .gap_1()
                .items_center()
                .cursor_pointer()
                .text_size(px(12.))
                .italic()
                .text_color(muted)
                .child(Icon::new(if open { Ic::ChevronDown } else { Ic::ChevronRight }).size(px(12.)))
                .child(tr(env.lang, Tr::ChatThinking))
                .on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |pane, cx| pane.toggle_expanded(&key, ix, cx));
                });
            v_flex()
                .w_full()
                .gap(px(4.))
                .children(header)
                .child(toggle)
                .when(open, |col| {
                    col.child(
                        div()
                            .pl(px(16.))
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(sel("chat-think-text", &m.key, m.text.clone())),
                    )
                })
                .into_any_element()
        }
        ChatItem::Tool(t) => {
            let header = turn_start.then(|| turn_header(env.model, env));
            v_flex().w_full().gap(px(4.)).children(header).child(tool_card(t, ix, env)).into_any_element()
        }
        ChatItem::Notice(n) => notice_row(n, ix, env),
        ChatItem::System(m) => system_row(m, ix, env),
    };
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(16.))
        .pt(px(if ix == 0 { 16. } else { 5. }))
        .pb(px(if last { 16. } else { 5. }))
        .child(div().w_full().max_w(px(COLUMN_W)).min_w_0().child(body))
        .into_any_element()
}

/// Max width of an image inside a bubble or a tool result.
const IMAGE_MAX_W: f32 = 240.;

fn image_strip(images: &[ChatImage], ix: usize, env: &RowEnv) -> Option<AnyElement> {
    let all: Vec<ChatImage> = images.iter().take(100).cloned().collect();
    let thumbs: Vec<AnyElement> = all
        .iter()
        .enumerate()
        .filter_map(|(j, image)| {
            let owner = env.owner.clone();
            let all = all.clone();
            thumbnail(image, ix * 100 + j, IMAGE_MAX_W, move |window, cx| {
                let all = all.clone();
                let _ = owner.update(cx, |pane, cx| pane.open_viewer(all, j, window, cx));
            })
        })
        .collect();
    (!thumbs.is_empty()).then(|| h_flex().w_full().flex_wrap().gap(px(6.)).children(thumbs).into_any_element())
}

fn user_row(m: &crate::chat::UserMsg, ix: usize, env: &RowEnv) -> AnyElement {
    let chip = image_strip(&m.images, ix, env);
    let prompt = super::logic::strip_paste_markers(&m.text);
    let text = (!prompt.trim().is_empty()).then(|| {
        message_markdown(&m.key, &user_markdown(&prompt), env)
    });
    let group = group_name(ix, &m.key);
    div()
        .w_full()
        .flex()
        .justify_end()
        .child(
            v_flex()
                .relative()
                .group(group.clone())
                .max_w(relative(0.8))
                .min_w_0()
                .gap_1()
                .rounded(px(12.))
                .px(px(12.))
                .py(px(8.))
                .bg(rgb(env.palette.hover))
                .text_size(px(13.))
                .text_color(env.theme.foreground)
                .children(text)
                .children(chip)
                .child(copy_button(&group, ix, &m.key, 2., 2., env)),
        )
        .into_any_element()
}

fn turn_header(model: Option<&str>, env: &RowEnv) -> AnyElement {
    let model = sidebar_model(model, None);
    h_flex()
        .gap_1p5()
        .items_center()
        .child(agent_icon_element(AgentKind::Claude, 14., env.theme.foreground, env.theme.muted_foreground))
        .children(model.map(|m| div().text_size(px(11.)).text_color(rgb(env.palette.muted)).child(m)))
        .into_any_element()
}

fn mono_block(id: ElementId, text: impl Into<SharedString>, env: &RowEnv) -> gpui_kit::Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(8.))
        .py(px(6.))
        .rounded(px(6.))
        .bg(rgb(env.palette.bg))
        .font_family(UI_MONO)
        .text_size(px(11.5))
        .text_color(env.theme.foreground)
        .child(SelectableText::new(id, text))
}

fn muted_line(id: ElementId, text: impl Into<SharedString>, env: &RowEnv) -> gpui_kit::Div {
    div()
        .w_full()
        .min_w_0()
        .text_size(px(11.5))
        .text_color(rgb(env.palette.muted))
        .child(SelectableText::new(id, text))
}

fn status_element(status: ToolStatus, ix: usize, env: &RowEnv) -> Option<AnyElement> {
    let theme = env.theme;
    let icon = |name: Ic, color| Icon::new(name).size(px(13.)).text_color(color).into_any_element();
    match status {
        ToolStatus::Running => {
            let color = theme.primary;
            let size = Size::Size(px(12.));
            Some(
                Spin::new(("chat-tool-spin", ix), SPIN_PERIOD, move |fraction| {
                    Icon::new(Ic::LoaderCircle)
                        .with_size(size)
                        .text_color(color)
                        .transform(Transformation::rotate(percentage(fraction)))
                        .into_any_element()
                })
                .into_any_element(),
            )
        }
        ToolStatus::NeedsApproval => Some(div().size(px(7.)).rounded_full().bg(theme.warning).into_any_element()),
        ToolStatus::Stalled => None,
        ToolStatus::Ok => Some(icon(Ic::Check, theme.green)),
        ToolStatus::Error => Some(icon(Ic::CircleX, theme.red)),
    }
}

fn tool_card(t: &ToolCall, ix: usize, env: &RowEnv) -> AnyElement {
    let theme = env.theme;
    let palette = env.palette;
    let is_todo = matches!(t.detail, ToolDetail::Todo(_));
    let is_question = matches!(t.detail, ToolDetail::Question(_));
    let open = is_todo || is_open(env.expand_all, env.expanded.contains(&t.key));
    let status = tool_status(t, env.agent_state);
    let summary = match (&t.result, is_question) {
        (Some(r), true) if !r.text.trim().is_empty() => crate::agent_history::text::one_line(&r.text, 160),
        _ => t.summary.clone(),
    };
    let key = t.key.clone();
    let owner = env.owner.clone();
    let header = h_flex()
        .id(("chat-tool", ix))
        .w_full()
        .h(px(28.))
        .px(px(8.))
        .gap(px(6.))
        .items_center()
        .when(!is_todo, |row| {
            row.cursor_pointer().on_click(move |_, _, cx| {
                let _ = owner.update(cx, |pane, cx| pane.toggle_expanded(&key, ix, cx));
            })
        })
        .child(Icon::new(tool_icon(&t.detail)).size(px(13.)).text_color(theme.muted_foreground))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(t.name.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .text_color(rgb(palette.muted))
                .child(summary),
        )
        .children(status_element(status, ix, env));
    let group = group_name(ix, &t.key);
    let mut card = v_flex()
        .relative()
        .group(group.clone())
        .w_full()
        .min_w_0()
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(palette.border))
        .bg(rgb(palette.panel))
        .overflow_hidden()
        .child(header)
        .child(copy_button(&group, ix, &t.key, 2., 30., env));
    if open {
        card = card.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .px(px(8.))
                .pb(px(8.))
                .children(tool_body(t, env))
                .children(t.result.as_ref().filter(|_| !is_todo || status == ToolStatus::Error).map(|r| {
                    result_block(r, t, ix, env)
                })),
        );
    }
    card.into_any_element()
}

fn tool_body(t: &ToolCall, env: &RowEnv) -> Vec<AnyElement> {
    let palette = env.palette;
    // Every text of the card gets its own element id (`<tool key>:<n>`).
    let id = |n: usize| md_id("chat-tool-sel", &format!("{}:{n}", t.key));
    match &t.detail {
        ToolDetail::Bash { command, description } => {
            let mut out = vec![mono_block(id(0), command.clone(), env).into_any_element()];
            if let Some(desc) = description.as_deref().filter(|d| !d.trim().is_empty()) {
                out.push(muted_line(id(1), desc.to_string(), env).into_any_element());
            }
            out
        }
        ToolDetail::Edit { path, diff } => {
            let rows = diff.iter().take(DIFF_LINES).enumerate().map(|(n, line)| {
                let (prefix, bg) = match line.kind {
                    DiffKind::Add => ("+ ", Some(env.theme.green.opacity(0.18))),
                    DiffKind::Del => ("- ", Some(env.theme.red.opacity(0.18))),
                    DiffKind::Ctx => ("  ", None),
                };
                div()
                    .w_full()
                    .px(px(8.))
                    .when_some(bg, |d, bg| d.bg(bg))
                    .when(bg.is_none(), |d| d.text_color(rgb(palette.muted)))
                    .child(SelectableText::new(id(100 + n), format!("{prefix}{}", line.text)))
            });
            let block = v_flex()
                .w_full()
                .min_w_0()
                .py(px(4.))
                .rounded(px(6.))
                .bg(rgb(palette.bg))
                .font_family(UI_MONO)
                .text_size(px(11.5))
                .text_color(env.theme.foreground)
                .children(rows)
                .when(diff.len() > DIFF_LINES, |b| b.child(div().px(px(8.)).child("\u{2026}")));
            vec![muted_line(id(0), path.clone(), env).into_any_element(), block.into_any_element()]
        }
        ToolDetail::Write { path, .. } | ToolDetail::Read { path } => {
            vec![muted_line(id(0), path.clone(), env).into_any_element()]
        }
        ToolDetail::Search { pattern, path } => {
            let mut out = vec![mono_block(id(0), pattern.clone(), env).into_any_element()];
            if let Some(path) = path.as_deref().filter(|p| !p.is_empty()) {
                out.push(muted_line(id(1), path.to_string(), env).into_any_element());
            }
            out
        }
        ToolDetail::Task { description, prompt, .. } => vec![
            div()
                .w_full()
                .text_size(px(12.))
                .text_color(env.theme.foreground)
                .child(SelectableText::new(id(0), description.clone()))
                .into_any_element(),
            muted_line(id(1), prompt.clone(), env).line_clamp(12).into_any_element(),
        ],
        ToolDetail::Web { target } => vec![muted_line(id(0), target.clone(), env).into_any_element()],
        ToolDetail::Question(questions) => questions
            .iter()
            .enumerate()
            .map(|(qi, q)| {
                let options = q.options.iter().enumerate().map(|(i, o)| {
                    muted_line(
                        id(1000 + qi * 100 + i),
                        match &o.description {
                            Some(d) => format!("{}. {} \u{2014} {d}", i + 1, o.label),
                            None => format!("{}. {}", i + 1, o.label),
                        },
                        env,
                    )
                });
                v_flex()
                    .w_full()
                    .gap(px(2.))
                    .child(
                        div()
                            .w_full()
                            .text_size(px(12.))
                            .text_color(env.theme.foreground)
                            .child(SelectableText::new(id(1000 + qi * 100 + 99), q.question.clone())),
                    )
                    .children(options)
                    .into_any_element()
            })
            .collect(),
        ToolDetail::Other { input_pretty } => {
            if input_pretty.trim().is_empty() {
                Vec::new()
            } else {
                vec![mono_block(id(0), input_pretty.clone(), env).into_any_element()]
            }
        }
        ToolDetail::Todo(items) => {
            if items.is_empty() {
                return vec![muted_line(id(0), tr(env.lang, Tr::ChatTodoEmpty), env).into_any_element()];
            }
            let rows = items.iter().enumerate().map(|(n, item)| {
                let style = todo_style(item.status);
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .items_start()
                    .text_size(px(12.))
                    .text_color(if style.muted { rgb(palette.muted).into() } else { env.theme.foreground })
                    .when(style.bold, |r| r.font_weight(FontWeight::SEMIBOLD))
                    .when(style.strike, |r| r.line_through())
                    .child(div().flex_shrink_0().child(style.glyph))
                    .child(div().min_w_0().child(SelectableText::new(id(100 + n), item.text.clone())))
            });
            vec![v_flex().w_full().gap(px(3.)).children(rows).into_any_element()]
        }
    }
}

fn result_block(result: &ToolResult, t: &ToolCall, ix: usize, env: &RowEnv) -> AnyElement {
    let all_key = t.key.clone();
    let showing_all = env.show_all.contains(&t.key);
    let clipped = clip_result(&result.text, result_clip(env.expand_all, showing_all).is_none());
    let owner = env.owner.clone();
    let palette = env.palette;
    let mut block = div()
        .w_full()
        .min_w_0()
        .px(px(8.))
        .py(px(6.))
        .rounded(px(6.))
        .font_family(UI_MONO)
        .text_size(px(11.5))
        .child(SelectableText::new(md_id("chat-result-sel", &t.key), clipped.text.clone()));
    block = if result.is_error {
        block.bg(env.theme.red.opacity(0.14)).text_color(env.theme.red)
    } else {
        block.bg(rgb(palette.bg)).text_color(rgb(palette.muted))
    };
    let toggle = (clipped.collapsible() && !env.expand_all).then(|| {
        let label = if showing_all {
            tr(env.lang, Tr::ChatCollapse).to_string()
        } else {
            format!("{} ({})", tr(env.lang, Tr::ChatShowAll), clipped.hidden)
        };
        div()
            .id(("chat-result-more", ix))
            .cursor_pointer()
            .text_size(px(11.))
            .text_color(env.theme.primary)
            .child(label)
            .on_click(move |_, _, cx| {
                let _ = owner.update(cx, |pane, cx| pane.toggle_show_all(&all_key, ix, cx));
            })
    });
    let text_block = (!result.text.trim().is_empty() || result.images.is_empty()).then_some(block);
    v_flex()
        .w_full()
        .gap(px(4.))
        .children(text_block)
        .children(image_strip(&result.images, ix, env))
        .children(toggle)
        .into_any_element()
}

/// A compact muted row for a message the harness injected: icon and title on one line, the
/// body folds away (like a thinking row).
fn system_row(m: &SystemMsg, ix: usize, env: &RowEnv) -> AnyElement {
    let muted = rgb(env.palette.muted);
    let has_body = !m.body.trim().is_empty();
    let open = has_body && is_open(env.expand_all, env.expanded.contains(&m.key));
    let (key, owner) = (m.key.clone(), env.owner.clone());
    let head = h_flex()
        .id(("chat-system", ix))
        .w_full()
        .min_w_0()
        .gap_1p5()
        .items_center()
        .text_size(px(12.))
        .text_color(muted)
        .when(has_body, |row| {
            row.cursor_pointer().on_click(move |_, _, cx| {
                let _ = owner.update(cx, |pane, cx| pane.toggle_expanded(&key, ix, cx));
            })
        })
        .child(Icon::new(system_icon(m.kind, m.status.as_deref())).size(px(13.)).flex_shrink_0())
        .child(div().flex_1().min_w_0().truncate().child(system_title(env.lang, &m.title)))
        .when(has_body, |row| {
            row.child(Icon::new(if open { Ic::ChevronDown } else { Ic::ChevronRight }).size(px(12.)))
        });
    v_flex()
        .w_full()
        .gap(px(4.))
        .child(head)
        .when(open, |col| {
            col.child(
                div()
                    .pl(px(19.))
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(sel("chat-system-text", &m.key, m.body.clone())),
            )
        })
        .into_any_element()
}

fn notice_row(n: &Notice, ix: usize, env: &RowEnv) -> AnyElement {
    let muted = rgb(env.palette.muted);
    let line = |label: String, color: gpui_kit::Hsla| {
        let text = sel("chat-notice-sel", &n.key, label);
        h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .child(div().flex_1().h(px(1.)).bg(rgb(env.palette.border)))
            .child(div().flex_shrink_0().max_w(relative(0.8)).text_size(px(11.)).text_color(color).child(text))
            .child(div().flex_1().h(px(1.)).bg(rgb(env.palette.border)))
            .into_any_element()
    };
    match n.kind {
        NoticeKind::Interrupted => line(tr(env.lang, Tr::ChatInterrupted).to_string(), muted.into()),
        NoticeKind::Compacted => line(tr(env.lang, Tr::ChatCompacted).to_string(), muted.into()),
        NoticeKind::HistoryTruncated => line(tr(env.lang, Tr::ChatHistoryTruncated).to_string(), muted.into()),
        NoticeKind::Error => div()
            .w_full()
            .flex()
            .justify_center()
            .text_size(px(11.))
            .text_color(env.theme.red)
            .child(sel("chat-notice-sel", &n.key, n.text.clone()))
            .into_any_element(),
        NoticeKind::SlashCommand => div()
            .w_full()
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .bg(rgb(env.palette.hover))
                    .font_family(UI_MONO)
                    .text_size(px(11.5))
                    .text_color(env.theme.foreground)
                    .child(sel("chat-notice-sel", &n.key, n.text.clone())),
            )
            .into_any_element(),
        NoticeKind::CommandMarkdown => {
            let open = is_open(env.expand_all, env.expanded.contains(&n.key));
            let (key, owner) = (n.key.clone(), env.owner.clone());
            let head = markdown_title(&n.text);
            v_flex()
                .w_full()
                .gap(px(4.))
                .child(
                    h_flex()
                        .id(("chat-cmd-md", ix))
                        .gap_1()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(muted)
                        .child(Icon::new(if open { Ic::ChevronDown } else { Ic::ChevronRight }).size(px(12.)))
                        .child(div().min_w_0().truncate().child(head))
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |pane, cx| pane.toggle_expanded(&key, ix, cx));
                        }),
                )
                .when(open, |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .bg(rgb(env.palette.bg))
                            .text_size(px(12.))
                            .text_color(env.theme.foreground)
                            .child(
                                TextView::markdown(md_id("chat-md", &n.key), SharedString::from(n.text.clone()))
                                    .selectable(true),
                            ),
                    )
                })
                .into_any_element()
        }
        NoticeKind::CommandOutput => {
            let open = is_open(env.expand_all, env.expanded.contains(&n.key));
            let (key, owner) = (n.key.clone(), env.owner.clone());
            let first = n.text.lines().next().unwrap_or("").to_string();
            v_flex()
                .w_full()
                .gap(px(4.))
                .child(
                    h_flex()
                        .id(("chat-cmd-out", ix))
                        .gap_1()
                        .items_center()
                        .cursor_pointer()
                        .font_family(UI_MONO)
                        .text_size(px(11.5))
                        .text_color(muted)
                        .child(Icon::new(if open { Ic::ChevronDown } else { Ic::ChevronRight }).size(px(12.)))
                        .child(div().min_w_0().truncate().child(first))
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |pane, cx| pane.toggle_expanded(&key, ix, cx));
                        }),
                )
                .when(open, |col| {
                    col.child(mono_block(md_id("chat-notice-sel", &n.key), n.text.clone(), env).text_color(muted))
                })
                .into_any_element()
        }
    }
}
