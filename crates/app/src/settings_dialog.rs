//! Settings dialog: language, theme and agent tracking, applied immediately.

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use crate::agent_hooks;
use crate::app_view::AppView;
use crate::update_status::{self, CheckStatus};
use crate::updater;
use crate::codex_hooks;
use crate::i18n::{Language, Tr, tr};
use crate::omp_hooks;
use crate::orch_skill;
use crate::phone_settings;
use crate::settings::{self, WorktreeLocation};
use crate::theme::{self, ThemeKind};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Agents,
    Chat,
    Git,
    Orchestration,
    Notifications,
    Phone,
}

impl SettingsTab {
    const ALL: [Self; 7] = [
        Self::General,
        Self::Agents,
        Self::Chat,
        Self::Git,
        Self::Orchestration,
        Self::Notifications,
        Self::Phone,
    ];
}

fn visible_tabs(notifications_supported: bool) -> Vec<SettingsTab> {
    SettingsTab::ALL
        .into_iter()
        .filter(|&tab| notifications_supported || tab != SettingsTab::Notifications)
        .collect()
}

fn effective_tab(selected: SettingsTab, notifications_supported: bool) -> SettingsTab {
    if selected == SettingsTab::Notifications && !notifications_supported {
        SettingsTab::General
    } else {
        selected
    }
}

fn tab_label(tab: SettingsTab) -> Tr {
    match tab {
        SettingsTab::General => Tr::SettingsTabGeneral,
        SettingsTab::Agents => Tr::SettingsTabAgents,
        SettingsTab::Chat => Tr::SettingsTabChat,
        SettingsTab::Git => Tr::SettingsTabGit,
        SettingsTab::Orchestration => Tr::SettingsTabOrchestration,
        SettingsTab::Notifications => Tr::Notifications,
        SettingsTab::Phone => Tr::Phone,
    }
}

struct SettingsTabState(SettingsTab);
impl gpui_kit::Global for SettingsTabState {}

pub fn open(app: Entity<AppView>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    phone_settings::on_settings_open(window, cx);
    // Read the selection on every render, including refreshes from tab clicks.
    window.open_dialog(cx, move |dialog, _window, cx| {
        let lang = settings::language(cx);
        let supported = crate::notify::supported_here();
        let selected = cx
            .try_global::<SettingsTabState>()
            .map(|state| state.0)
            .unwrap_or_default();
        let tab = effective_tab(selected, supported);
        let content = match tab {
            SettingsTab::General => general_tab(lang, app.clone(), cx).into_any_element(),
            SettingsTab::Agents => agents_tab(lang, app.clone(), cx).into_any_element(),
            SettingsTab::Chat => chat_tab(lang, cx).into_any_element(),
            SettingsTab::Git => git_tab(lang, cx).into_any_element(),
            SettingsTab::Orchestration => orchestration_tab(lang, cx).into_any_element(),
            SettingsTab::Notifications => {
                notifications_tab(lang, app.clone(), cx).into_any_element()
            }
            SettingsTab::Phone => phone_tab(lang, cx).into_any_element(),
        };
        dialog.title(tr(lang, Tr::Settings)).w(px(760.)).child(
            h_flex()
                .h(px(520.))
                .w_full()
                .child(tab_list(lang, tab, supported, cx))
                .child(
                    div()
                        .id(SharedString::from(format!("settings-content-{tab:?}")))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .min_h_0()
                        .pl_4()
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .gap_5()
                                .pb_2()
                                .child(
                                    div()
                                        .text_base()
                                        .font_semibold()
                                        .text_color(cx.theme().foreground)
                                        .child(tr(lang, tab_label(tab))),
                                )
                                .child(content),
                        ),
                ),
        )
    });
}

fn tab_list(lang: Language, selected: SettingsTab, supported: bool, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .gap_0p5()
        .w(px(170.))
        .flex_shrink_0()
        .h_full()
        .border_r_1()
        .border_color(theme.border)
        .pr_2()
        .children(visible_tabs(supported).into_iter().map(|tab| {
            div()
                .id(SharedString::from(format!("settings-tab-{tab:?}")))
                .w_full()
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .text_color(theme.muted_foreground)
                .when_selected(
                    tab == selected,
                    theme.list_active,
                    theme.foreground,
                    theme.list_hover,
                )
                .on_click(move |_, window, cx| {
                    cx.set_global(SettingsTabState(tab));
                    window.refresh();
                })
                .child(tr(lang, tab_label(tab)))
        }))
}

fn general_tab(lang: Language, app: Entity<AppView>, cx: &App) -> impl IntoElement {
    let prefs = settings::get(cx);
    let updates = v_flex()
        .gap_2()
        .child(
            Switch::new("check-updates")
                .checked(prefs.check_updates)
                .label(tr(lang, Tr::CheckUpdates))
                .on_click(|checked, _window, cx| settings::set_check_updates(*checked, cx)),
        )
        .child(update_check_row(lang, app, cx));
    let close_to_tray = Switch::new("close-to-tray")
        .checked(prefs.close_to_tray)
        .label(tr(lang, Tr::CloseToTray))
        .on_click(|checked, _window, cx| settings::set_close_to_tray(*checked, cx));
    v_flex()
        .gap_5()
        .child(section(
            tr(lang, Tr::Language),
            language_picker(lang, cx),
            cx,
        ))
        .child(section(tr(lang, Tr::Theme), theme_cards(lang, cx), cx))
        .child(section(tr(lang, Tr::SettingsUpdates), updates, cx))
        .child(section(tr(lang, Tr::SettingsWindow), close_to_tray, cx))
}

fn agents_tab(lang: Language, app: Entity<AppView>, cx: &App) -> impl IntoElement {
    let prefs = settings::get(cx);
    let claude = v_flex()
        .gap_2()
        .child(
            Switch::new("usage-limits")
                .checked(prefs.usage_limits)
                .label(tr(lang, Tr::UsageLimits))
                .on_click(|checked, _, cx| settings::set_usage_limits(*checked, cx)),
        )
        .child(
            Switch::new("claude-statusline-wrap")
                .checked(prefs.claude_statusline_wrap)
                .label(tr(lang, Tr::ClaudeStatuslineWrap))
                .on_click(|checked, _, cx| settings::set_claude_statusline_wrap(*checked, cx)),
        )
        .children(
            prefs
                .usage_limits
                .then(|| claude_statusline_row(lang, app, cx)),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    Switch::new("claude-context-mod")
                        .checked(prefs.claude_context_mod)
                        .label(tr(lang, Tr::ClaudeContextMod))
                        .on_click(|checked, window, cx| {
                            settings::set_claude_context_mod(*checked, cx);
                            agent_hooks::apply(settings::get(cx).agent_hooks, Some(window), cx);
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(lang, Tr::ClaudeContextModDesc)),
                ),
        );
    v_flex()
        .gap_5()
        .child(section(
            tr(lang, Tr::AgentsSection),
            agents_section(lang, cx),
            cx,
        ))
        .child(section("Claude Code", claude, cx))
        .child(
            Switch::new("resume-agents-on-restore")
                .checked(prefs.resume_agents_on_restore)
                .label(tr(lang, Tr::ResumeAgentsOnRestore))
                .on_click(|checked, _, cx| settings::set_resume_agents_on_restore(*checked, cx)),
        )
}

fn chat_tab(lang: Language, cx: &App) -> impl IntoElement {
    let prefs = settings::get(cx);
    v_flex()
        .gap_5()
        .child(
            v_flex()
                .gap_1()
                .child(
                    Switch::new("chat-default")
                        .checked(prefs.chat_default)
                        .label(tr(lang, Tr::ChatDefault))
                        .on_click(|checked, _, cx| settings::set_chat_default(*checked, cx)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(lang, Tr::ChatDefaultDesc)),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    Switch::new("chat-expand-all")
                        .checked(prefs.chat_expand_all)
                        .label(tr(lang, Tr::ChatExpandAll))
                        .on_click(|checked, _, cx| settings::set_chat_expand_all(*checked, cx)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(lang, Tr::ChatExpandAllDesc)),
                ),
        )
}

fn git_tab(lang: Language, cx: &App) -> impl IntoElement {
    let prefs = settings::get(cx);
    v_flex()
        .gap_5()
        .child(section(
            tr(lang, Tr::WorktreeLocation),
            worktree_location_picker(lang, cx),
            cx,
        ))
        .child(
            Switch::new("show-external-worktrees")
                .checked(prefs.show_external_worktrees)
                .label(tr(lang, Tr::ShowExternalWorktrees))
                .on_click(|checked, _, cx| settings::set_show_external_worktrees(*checked, cx)),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    Switch::new("github-prs")
                        .checked(prefs.github_prs)
                        .label(tr(lang, Tr::GithubPrs))
                        .on_click(|checked, _, cx| settings::set_github_prs(*checked, cx)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(lang, Tr::GithubPrsDesc)),
                ),
        )
}

fn orchestration_tab(lang: Language, cx: &App) -> impl IntoElement {
    let prefs = settings::get(cx);
    v_flex()
        .gap_5()
        .child(
            Switch::new("orchestration-skill")
                .checked(prefs.orchestration_skill)
                .label(tr(lang, Tr::OrchestrationSkill))
                .on_click(|checked, _, cx| {
                    settings::set_orchestration_skill(*checked, cx);
                    orch_skill::apply(*checked);
                }),
        )
        .child(
            Switch::new("orch-unattended-workers")
                .checked(prefs.orch_unattended_workers)
                .label(tr(lang, Tr::OrchUnattendedWorkers))
                .on_click(|checked, _, cx| settings::set_orch_unattended_workers(*checked, cx)),
        )
        .child(
            Switch::new("orch-auto-close-workers")
                .checked(prefs.orch_auto_close_workers)
                .label(tr(lang, Tr::OrchAutoCloseWorkers))
                .on_click(|checked, _, cx| settings::set_orch_auto_close_workers(*checked, cx)),
        )
        .child(
            Switch::new("orch-cleanup-worktrees")
                .checked(prefs.orch_cleanup_worktrees)
                .label(tr(lang, Tr::OrchCleanupWorktrees))
                .on_click(|checked, _, cx| settings::set_orch_cleanup_worktrees(*checked, cx)),
        )
}

fn notifications_tab(lang: Language, app: Entity<AppView>, cx: &App) -> impl IntoElement {
    notification_controls(lang, app, settings::get(cx))
}

fn phone_tab(lang: Language, cx: &App) -> impl IntoElement {
    phone_settings::section(lang, cx)
}

fn notification_controls(lang: Language, app: Entity<AppView>, prefs: settings::AppSettings) -> impl IntoElement {
    let enabled = prefs.notifications_enabled;
    v_flex()
        .gap_2()
        .items_start()
        .child(
            Switch::new("notifications-enabled")
                .label(tr(lang, Tr::NotificationsEnabled))
                .checked(enabled)
                .on_click(|checked, _, cx| settings::set_notifications_enabled(*checked, cx)),
        )
        .child(
            Checkbox::new("notify-agent-needs-input")
                .label(tr(lang, Tr::NotifyAgentNeedsInput))
                .checked(prefs.notify_agent_needs_input)
                .disabled(!enabled)
                .on_click(|checked, _, cx| settings::set_notify_agent_needs_input(*checked, cx)),
        )
        .child(
            Checkbox::new("notify-agent-done")
                .label(tr(lang, Tr::NotifyAgentDone))
                .checked(prefs.notify_agent_done)
                .disabled(!enabled)
                .on_click(|checked, _, cx| settings::set_notify_agent_done(*checked, cx)),
        )
        .child(
            Checkbox::new("notify-sound")
                .label(tr(lang, Tr::NotifySound))
                .checked(prefs.notify_sound)
                .disabled(!enabled)
                .on_click(|checked, _, cx| settings::set_notify_sound(*checked, cx)),
        )
        .child(
            Button::new("test-notification")
                .xsmall()
                .label(tr(lang, Tr::TestNotification))
                .on_click(move |_, _, cx| app.read(cx).test_notification(&settings::get(cx), cx)),
        )
}

fn claude_statusline_row(lang: Language, app: Entity<AppView>, cx: &App) -> impl IntoElement {
    let status = crate::usage_bar::claude_status_text(cx);
    h_flex()
        .gap_3()
        .items_center()
        .child(
            Button::new("claude-statusline-reinstall")
                .xsmall()
                .label(tr(lang, Tr::ClaudeSlReinstall))
                .on_click(move |_, _, cx| app.update(cx, |view, _| view.usage_bar.request_recheck())),
        )
        .children(
            status.map(|key| div().text_xs().text_color(cx.theme().muted_foreground).child(tr(lang, key))),
        )
}

fn update_check_row(lang: Language, app: Entity<AppView>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let status = if updater::OFFICIAL { update_status::get(cx) } else { CheckStatus::Dev };
    let (text, is_error) = update_status::text(lang, &status, env!("CARGO_PKG_VERSION"));
    let busy = status == CheckStatus::Checking;
    h_flex()
        .gap_3()
        .items_center()
        .child(
            Button::new("check-updates-now")
                .xsmall()
                .label(tr(lang, Tr::CheckNow))
                .disabled(!updater::OFFICIAL || busy)
                .on_click(move |_, window, cx| {
                    app.update(cx, |this, cx| this.check_updates_now(window, cx))
                }),
        )
        .child(
            div()
                .text_xs()
                .text_color(if is_error { theme.danger } else { theme.muted_foreground })
                .child(text),
        )
}

fn section(title: &'static str, body: impl IntoElement, cx: &App) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(title))
        .child(body)
}

fn agents_section(lang: Language, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let enabled = settings::get(cx).agent_hooks;
    let hooks = agent_hooks::state(cx);
    let (status, is_error) = if hooks.busy {
        (tr(lang, Tr::HooksWorking).to_string(), false)
    } else {
        agent_hooks::status_text(lang, &hooks.status)
    };
    let codex_enabled = settings::get(cx).codex_hooks;
    let codex = codex_hooks::state(cx);
    let (codex_status, codex_error) = if codex.busy {
        (tr(lang, Tr::HooksWorking).to_string(), false)
    } else {
        codex_hooks::status_text(lang, &codex.status)
    };
    let omp_enabled = settings::get(cx).omp_hooks;
    let (omp_status, omp_error, omp_busy) = omp_hooks::status(lang, cx);
    v_flex()
        .gap_1p5()
        .child(
            Switch::new("agent-hooks")
                .checked(enabled)
                .disabled(hooks.busy)
                .label(tr(lang, Tr::TrackClaudeHooks))
                .on_click(|checked, window, cx| {
                    settings::set_agent_hooks(*checked, cx);
                    agent_hooks::apply(*checked, Some(window), cx);
                }),
        )
        .child(
            div()
                .text_xs()
                .text_color(if is_error { theme.danger } else { theme.muted_foreground })
                .child(status),
        )
        .child(
            Switch::new("codex-hooks")
                .checked(codex_enabled)
                .disabled(codex.busy)
                .label(tr(lang, Tr::TrackCodexHooks))
                .on_click(|checked, window, cx| {
                    settings::set_codex_hooks(*checked, cx);
                    codex_hooks::apply(*checked, Some(window), cx);
                }),
        )
        .child(
            div()
                .text_xs()
                .text_color(if codex_error { theme.danger } else { theme.muted_foreground })
                .child(codex_status),
        )
        .child(
            Switch::new("omp-hooks")
                .checked(omp_enabled)
                .disabled(omp_busy)
                .label(tr(lang, Tr::TrackOmpHooks))
                .on_click(|checked, window, cx| {
                    settings::set_omp_hooks(*checked, cx);
                    omp_hooks::apply(Some(*checked), Some(window), cx);
                }),
        )
        .child(
            div()
                .text_xs()
                .text_color(if omp_error { theme.danger } else { theme.muted_foreground })
                .child(omp_status),
        )
}

fn language_picker(current: Language, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let mut row = h_flex()
        .p_1()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .bg(theme.background);
    for lang in Language::ALL {
        let selected = lang == current;
        row = row.child(
            div()
                .id(SharedString::from(format!("lang-{lang:?}")))
                .flex_1()
                .py_1p5()
                .rounded_sm()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .cursor_pointer()
                .when_selected(selected, theme.primary, theme.primary_foreground, theme.list_hover)
                .on_click(move |_, _, cx| settings::set_language(lang, cx))
                .child(lang.native_name()),
        );
    }
    row
}

fn worktree_location_picker(lang: Language, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let current = settings::get(cx).worktree_location;
    let mut row = h_flex()
        .p_1()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .bg(theme.background);
    for loc in WorktreeLocation::ALL {
        let (label, _) = worktree_location_texts(lang, loc);
        row = row.child(
            div()
                .id(SharedString::from(format!("worktree-loc-{loc:?}")))
                .flex_1()
                .py_1p5()
                .px_1()
                .rounded_sm()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .cursor_pointer()
                .when_selected(loc == current, theme.primary, theme.primary_foreground, theme.list_hover)
                .on_click(move |_, _, cx| settings::set_worktree_location(loc, cx))
                .child(label),
        );
    }
    v_flex().gap_1p5().child(row).child(
        div().text_xs().text_color(theme.muted_foreground).child(worktree_location_texts(lang, current).1),
    )
}

/// Option label and description for a worktree location.
fn worktree_location_texts(lang: Language, loc: WorktreeLocation) -> (&'static str, &'static str) {
    match loc {
        WorktreeLocation::Sibling => (tr(lang, Tr::WorktreeLocSibling), tr(lang, Tr::WorktreeLocSiblingDesc)),
        WorktreeLocation::Inside => (tr(lang, Tr::WorktreeLocInside), tr(lang, Tr::WorktreeLocInsideDesc)),
        WorktreeLocation::Shared => (tr(lang, Tr::WorktreeLocShared), tr(lang, Tr::WorktreeLocSharedDesc)),
    }
}

/// Small helper: selected -> filled with accent colors, otherwise transparent with hover.
trait SelectedStyle: Sized {
    fn when_selected(
        self,
        selected: bool,
        bg: gpui_kit::Hsla,
        fg: gpui_kit::Hsla,
        hover: gpui_kit::Hsla,
    ) -> Self;
}

impl SelectedStyle for gpui_kit::Stateful<gpui_kit::Div> {
    fn when_selected(
        self,
        selected: bool,
        bg: gpui_kit::Hsla,
        fg: gpui_kit::Hsla,
        hover: gpui_kit::Hsla,
    ) -> Self {
        if selected {
            self.bg(bg).text_color(fg)
        } else {
            self.hover(move |s| s.bg(hover))
        }
    }
}

fn theme_cards(lang: Language, cx: &App) -> impl IntoElement {
    let current = settings::get(cx).theme;
    let mut row = h_flex().gap_3();
    for kind in ThemeKind::ALL {
        row = row.child(theme_card(kind, kind == current, lang, cx));
    }
    row
}

fn theme_card(kind: ThemeKind, selected: bool, lang: Language, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let p = theme::palette(kind);
    let name = match kind {
        ThemeKind::Gray => tr(lang, Tr::ThemeGray),
        ThemeKind::Amoled => tr(lang, Tr::ThemeAmoled),
    };
    let accent = theme.primary;
    let border = if selected { accent } else { theme.border };

    // Mini window: sidebar strip with two rows, terminal area with text lines.
    let line = |w: f32, color: u32| div().h(px(4.)).w(px(w)).rounded_sm().bg(rgb(color));
    let preview = h_flex()
        .w_full()
        .h(px(80.))
        .rounded_sm()
        .overflow_hidden()
        .border_1()
        .border_color(rgb(p.border))
        .child(
            v_flex()
                .w(px(50.))
                .h_full()
                .p_1()
                .gap_1()
                .bg(rgb(p.panel))
                .border_r_1()
                .border_color(rgb(p.border))
                .child(div().h(px(8.)).w_full().rounded_sm().bg(rgb(p.active)))
                .child(line(34., p.muted))
                .child(line(28., p.muted)),
        )
        .child(
            v_flex()
                .flex_1()
                .h_full()
                .p_1p5()
                .gap_1()
                .bg(rgb(p.bg))
                .child(line(60., p.accent))
                .child(line(84., p.text))
                .child(line(48., p.text))
                .child(line(70., p.muted)),
        );

    v_flex()
        .id(SharedString::from(format!("theme-{kind:?}")))
        .w(px(200.))
        .h(px(110.))
        .p_1p5()
        .gap_1p5()
        .rounded_md()
        .border_2()
        .border_color(border)
        .cursor_pointer()
        .on_click(move |_, _, cx| settings::set_theme(kind, cx))
        .child(preview)
        .child(div().text_sm().text_color(theme.foreground).child(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use SettingsTab::*;

    #[test]
    fn visible_tabs_follow_platform_support_in_order() {
        assert_eq!(
            visible_tabs(true),
            [
                General,
                Agents,
                Chat,
                Git,
                Orchestration,
                Notifications,
                Phone
            ]
        );
        assert_eq!(
            visible_tabs(false),
            [General, Agents, Chat, Git, Orchestration, Phone]
        );
    }

    #[test]
    fn effective_tab_falls_back_only_for_hidden_notifications() {
        assert_eq!(SettingsTab::default(), General);
        for tab in SettingsTab::ALL {
            assert_eq!(effective_tab(tab, true), tab);
            assert_eq!(
                effective_tab(tab, false),
                if tab == Notifications { General } else { tab }
            );
        }
    }

    #[test]
    fn tab_labels_are_nonempty_and_distinct_in_each_language() {
        for lang in Language::ALL {
            let mut labels = std::collections::HashSet::new();
            for tab in SettingsTab::ALL {
                let label = tr(lang, tab_label(tab)).trim();
                assert!(!label.is_empty(), "{lang:?} {tab:?}");
                assert!(labels.insert(label), "{lang:?} duplicate {label}");
            }
        }
    }
}
