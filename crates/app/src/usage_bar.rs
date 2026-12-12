//! Background quota updates, status-bar summary and provider details.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use chrono::{Datelike as _, Local, TimeZone, Timelike as _};
use futures::FutureExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, Theme, h_flex, v_flex};
use gpui_kit::{
    Anchor, App, Context, Div, Hsla, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use sich_hooks::claude_install::{self, StatuslineState};
use sich_hooks::statusline::{self, SNAPSHOT_FILE, Snapshot};
use sich_hooks::usage::{self, CodexUnavailable, Window as Limit, Windows};
use sich_proto::AgentKind;

use crate::agent_badge::agent_icon_element;
use crate::app_view::AppView;
use crate::i18n::{self, Language, Tr, tr};
use crate::settings::{self, AppSettings};

const START_DELAY: Duration = Duration::from_secs(2);
const REFRESH: Duration = Duration::from_secs(15 * 60);
const FOCUS_AGE: Duration = Duration::from_secs(5 * 60);
const RETRY: Duration = Duration::from_secs(30);
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const STALE_SECS: i64 = 30 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Options {
    enabled: bool,
    wrap: bool,
}

impl Options {
    fn get(cx: &App) -> Self {
        let config = settings::get(cx);
        Self { enabled: config.usage_limits, wrap: config.claude_statusline_wrap }
    }
}

#[derive(Default)]
struct CodexPoll {
    enabled_at: Option<Instant>,
    running: bool,
    generation: u64,
    focused: bool,
    last_success: Option<Instant>,
    retry_at: Option<Instant>,
    backoff: Option<Duration>,
}

impl CodexPoll {
    fn enable(&mut self, enabled: bool, now: Instant) {
        if self.enabled_at.is_some() == enabled {
            return;
        }
        self.enabled_at = enabled.then_some(now);
        self.generation += 1;
        self.last_success = None;
        self.retry_at = None;
        self.backoff = None;
        self.focused = false;
    }

    fn begin(&mut self, visible: bool, now: Instant) -> Option<u64> {
        let enabled_at = self.enabled_at?;
        if !visible || self.running || now < enabled_at + START_DELAY {
            return None;
        }
        let due = match (self.retry_at, self.last_success) {
            (Some(retry_at), _) => now >= retry_at,
            (None, Some(last)) => {
                let elapsed = now.saturating_duration_since(last);
                elapsed >= REFRESH || (self.focused && elapsed > FOCUS_AGE)
            }
            (None, None) => true,
        };
        self.focused = false;
        if due {
            self.running = true;
            Some(self.generation)
        } else {
            None
        }
    }

    fn finish(&mut self, generation: u64, success: bool, now: Instant) -> bool {
        self.running = false;
        self.focused = false;
        if generation != self.generation {
            return false;
        }
        if success {
            self.last_success = Some(now);
            self.retry_at = None;
            self.backoff = None;
        } else {
            let backoff = self.backoff.map_or(RETRY, |last| (last * 2).min(REFRESH));
            self.retry_at = Some(now + backoff);
            self.backoff = Some(backoff);
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Reading {
    windows: Windows,
    at: i64,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct ClaudeUsage {
    reading: Option<Reading>,
    state: Option<StatuslineState>,
    failed: bool,
    /// Shell the statusLine command was written for at the last reconcile (`None`: not Windows).
    git_bash: Option<bool>,
}

/// Latest Claude statusLine status text key, published for the settings dialog.
#[derive(Clone, Copy, Default)]
pub(crate) struct ClaudeStatusText(pub(crate) Option<Tr>);

impl gpui_kit::Global for ClaudeStatusText {}

pub(crate) fn claude_status_text(cx: &App) -> Option<Tr> {
    cx.try_global::<ClaudeStatusText>().and_then(|text| text.0)
}

// The first poll loads defaults. Only subsequent option changes or a manual recheck
// authorize an isolated instance to edit Claude's global statusLine.
fn can_reconcile(isolated: bool, previous: Option<Options>, next: Options, force: bool) -> bool {
    !isolated || force || previous.is_some_and(|options| options != next)
}

fn retry_due(failed: bool, elapsed: Duration) -> bool {
    failed && elapsed >= Duration::from_secs(60)
}

/// Whether the Claude statusLine must be reconciled now.
fn should_reconcile(options_changed: bool, settings_changed: bool, shell_changed: bool, force: bool) -> bool {
    options_changed || settings_changed || shell_changed || force
}

/// Settings-dialog status line for the Claude statusLine. `None` shows nothing.
pub(crate) fn statusline_status(
    state: Option<StatuslineState>,
    failed: bool,
    git_bash: Option<bool>,
) -> Option<Tr> {
    if failed {
        return Some(Tr::ClaudeSlFailed);
    }
    match state? {
        StatuslineState::Installed => Some(match git_bash {
            Some(true) => Tr::ClaudeSlInstalledGitBash,
            Some(false) => Tr::ClaudeSlInstalledPowerShell,
            None => Tr::ClaudeSlInstalled,
        }),
        StatuslineState::Unavailable => Some(Tr::ClaudeSlUnavailable),
        StatuslineState::NeedsWrap => Some(Tr::ClaudeSlNeedsWrap),
        StatuslineState::UserEdited => Some(Tr::ClaudeSlEdited),
        StatuslineState::Off => None,
    }
}

struct ClaudeWatch {
    /// Last seen force-recheck request counter.
    forced: u64,
    last_attempt: Instant,
    /// Last detected shell (outer `None`: not detected yet).
    shell: Option<Option<bool>>,
    path: Option<PathBuf>,
    config: Option<PathBuf>,
    exe: Option<PathBuf>,
    options: Option<Options>,
    config_mtime: Option<SystemTime>,
    snapshot_mtime: Option<SystemTime>,
    version: Option<String>,
    snapshot: Option<Snapshot>,
    update: ClaudeUsage,
}

impl ClaudeWatch {
    fn new() -> Self {
        let can_install = std::env::var_os("SICH_NO_HOOK_INSTALL").is_none();
        Self {
            last_attempt: Instant::now(),
            forced: 0,
            shell: None,
            path: usage::config_file(SNAPSHOT_FILE),
            config: can_install.then(claude_install::default_claude_config_dir).flatten(),
            exe: can_install.then(crate::daemon_host::launcher_exe).flatten(),
            options: None,
            config_mtime: None,
            snapshot_mtime: None,
            version: None,
            snapshot: None,
            update: ClaudeUsage::default(),
        }
    }

    fn check(&mut self, options: Options, force_generation: u64) -> ClaudeUsage {
        let previous = self.options.replace(options);
        let changed = previous != Some(options);
        let force = force_generation != self.forced;
        self.forced = force_generation;
        let shell = statusline::git_bash_detected();
        let shell_changed = self.shell.is_some_and(|last| last != shell);
        self.shell = Some(shell);
        let retry = retry_due(self.update.failed, self.last_attempt.elapsed());
        if !options.enabled && !changed && !force && !retry {
            return self.update;
        }
        if can_reconcile(crate::agent_hooks::isolated_here(), previous, options, force)
            && let (Some(config), Some(exe), Some(path)) = (&self.config, &self.exe, &self.path)
        {
            let config_path = config.join("settings.json");
            let modified = mtime(&config_path);
            if retry || should_reconcile(changed, modified != self.config_mtime, shell_changed, force) {
                self.last_attempt = Instant::now();
                self.update.git_bash = shell;
                if changed || force || self.version.is_none() {
                    self.version = claude_install::probe_claude_version();
                }
                // The snapshot lives below <config>/sich/usage.
                if let Some(sich_dir) = path.parent().and_then(Path::parent) {
                    match claude_install::update_statusline(
                        config,
                        sich_dir,
                        exe,
                        self.version.as_deref(),
                        options.enabled,
                        options.wrap,
                    ) {
                        Ok(state) => {
                            self.update.state = Some(state);
                            self.update.failed = false;
                        }
                        Err(error) => {
                            tracing::warn!("could not reconcile Claude statusLine: {error:#}");
                            self.update.state = None;
                            self.update.failed = true;
                        }
                    }
                }
                self.config_mtime = mtime(&config_path);
            }
        }
        if options.enabled {
            if let Some(path) = &self.path {
                let modified = mtime(path);
                if changed || force || modified != self.snapshot_mtime {
                    self.snapshot = statusline::read_snapshot(path);
                    self.snapshot_mtime = modified;
                }
            }
            self.update.reading = self
                .snapshot
                .as_ref()
                .filter(|_| self.update.state != Some(StatuslineState::Off))
                .map(|snapshot| Reading { windows: snapshot.windows, at: snapshot.recorded_at });
        } else {
            self.update.reading = None;
        }
        self.update
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

#[derive(Default)]
pub(crate) struct UsageBar {
    now: i64,
    poll: CodexPoll,
    codex: Option<Reading>,
    codex_error: Option<CodexUnavailable>,
    claude: ClaudeUsage,
    /// Bumped by the settings UI; the poller does a full Claude recheck when it changes.
    recheck: u64,
    wake: Option<async_channel::Sender<()>>,
}

impl UsageBar {
    /// Current Claude statusLine status text key for the settings dialog.
    pub(crate) fn claude_status(&self) -> Option<Tr> {
        statusline_status(self.claude.state, self.claude.failed, self.claude.git_bash)
    }

    /// Asks the poller to re-probe `claude --version` and reconcile the statusLine now.
    pub(crate) fn request_recheck(&mut self) {
        self.recheck += 1;
        if let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }

    pub(crate) fn watch(&mut self, window: &mut Window, cx: &mut Context<AppView>) {
        let (wake, rx) = async_channel::bounded::<()>(1);
        self.wake = Some(wake.clone());
        let mut options = Options::get(cx);
        self.enable(options.enabled);
        let settings_wake = wake.clone();
        cx.observe_global_in::<AppSettings>(window, move |view, _, cx| {
            let next = Options::get(cx);
            if next != options {
                options = next;
                view.usage_bar.enable(next.enabled);
                let _ = settings_wake.try_send(());
                cx.notify();
            }
        })
        .detach();
        cx.observe_window_activation(window, move |view, window, _| {
            if window.is_window_active() {
                view.usage_bar.poll.focused = true;
                let _ = wake.try_send(());
            }
        })
        .detach();

        cx.spawn_in(window, async move |view, cx| {
            let mut claude = ClaudeWatch::new();
            let mut interval = START_DELAY;
            loop {
                let timer = cx.background_executor().timer(interval).fuse();
                let wakeup = rx.recv().fuse();
                futures::pin_mut!(timer, wakeup);
                futures::select! {
                    _ = timer => {},
                    result = wakeup => if result.is_err() { break },
                }
                let Ok((options, recheck, next_interval)) = view.update_in(cx, |view, window, cx| {
                    let options = Options::get(cx);
                    view.usage_bar.enable(options.enabled);
                    view.usage_bar.tick(window, cx);
                    let until_probe = view
                        .usage_bar
                        .poll
                        .enabled_at
                        .and_then(|at| (at + START_DELAY).checked_duration_since(Instant::now()));
                    (options, view.usage_bar.recheck, until_probe.unwrap_or(CHECK_INTERVAL))
                }) else {
                    break;
                };
                let (watcher, update) = cx
                    .background_executor()
                    .spawn(async move {
                        let update = claude.check(options, recheck);
                        (claude, update)
                    })
                    .await;
                claude = watcher;
                if view
                    .update_in(cx, |view, _, cx| {
                        if options == Options::get(cx) && view.usage_bar.claude != update {
                            view.usage_bar.claude = update;
                            // The settings dialog reads the status from a global, not from the view.
                            cx.set_global(ClaudeStatusText(view.usage_bar.claude_status()));
                            cx.refresh_windows();
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                interval = next_interval;
            }
        })
        .detach();
    }

    fn enable(&mut self, enabled: bool) {
        // Startup and re-enable schedule a fresh, deferred probe.
        let was_enabled = self.poll.enabled_at.is_some();
        self.poll.enable(enabled, Instant::now());
        if was_enabled && !enabled {
            self.codex = None;
            self.codex_error = None;
            self.claude = ClaudeUsage::default();
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<AppView>) {
        let now = usage::unix_seconds();
        if self.now != now {
            self.now = now;
            if self.poll.enabled_at.is_some() && (self.codex.is_some() || self.claude.reading.is_some()) {
                cx.notify();
            }
        }
        let Some(generation) = self.poll.begin(window.is_visible(), Instant::now()) else { return };
        cx.spawn(async move |view, cx| {
            let result = cx.background_executor().spawn(async { usage::read_codex() }).await;
            let _ = view.update(cx, |view, cx| {
                let bar = &mut view.usage_bar;
                if bar.poll.finish(generation, result.is_ok(), Instant::now()) {
                    bar.now = usage::unix_seconds();
                    match result {
                        Ok(windows) => {
                            bar.codex = Some(Reading { windows, at: bar.now });
                            bar.codex_error = None;
                        }
                        Err(error) => bar.codex_error = Some(error),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn render(&self, lang: Language, cx: &App) -> Option<Popover> {
        if !Options::get(cx).enabled {
            return None;
        }
        let claude_reason = match self.claude.state {
            Some(StatuslineState::NeedsWrap) => Some(Tr::UsageClaudeNeedsWrap),
            Some(StatuslineState::UserEdited) => Some(Tr::UsageClaudeEdited),
            Some(StatuslineState::Unavailable) => Some(Tr::UsageClaudeOld),
            _ if self.claude.failed => Some(Tr::UsageClaudeFailed),
            _ => None,
        };
        let codex_reason = self.codex_error.map(|error| match error {
            CodexUnavailable::MissingOrOld => Tr::UsageCodexOld,
            CodexUnavailable::Unsupported => Tr::UsageCodexUnsupported,
            CodexUnavailable::NoLimits => Tr::UsageCodexNoLimits,
            CodexUnavailable::ReadFailed => Tr::UsageCodexFailed,
        });

        let chips = [
            Chip::new(self.claude.reading, claude_reason, self.now),
            Chip::new(self.codex, codex_reason, self.now),
        ];
        if !chips.iter().any(Chip::shows_summary) {
            return None;
        }
        let providers = [AgentKind::Claude, AgentKind::Codex];
        let theme = cx.theme();
        let summary = h_flex()
            .text_xs()
            .font_normal()
            .gap_2()
            .child(chips[0].summary(providers[0], lang, theme))
            .child(div().h(px(12.)).w(px(1.)).bg(theme.border))
            .child(chips[1].summary(providers[1], lang, theme));
        Some(
            Popover::new("usage-limits-popover")
                .anchor(Anchor::BottomRight)
                .offset(px(6.))
                .trigger(
                    Button::new("usage-limits")
                        .ghost()
                        .xsmall()
                        .compact()
                        .accessibility_label(tr(lang, Tr::UsageTitle))
                        .child(summary),
                )
                .content(move |_, window, cx| {
                    let theme = cx.theme();
                    v_flex()
                        .id("usage-limits-details")
                        .max_h((window.viewport_size().height - px(56.)).max(px(80.)))
                        .overflow_y_scroll()
                        .w(px(312.))
                        .gap_3()
                        .child(div().text_sm().font_semibold().child(tr(lang, Tr::UsageTitle)))
                        .children(
                            providers.into_iter().zip(chips).map(|(kind, chip)| chip.details(kind, lang, theme)),
                        )
                }),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Muted,
    Good,
    Warning,
    Danger,
}

// An old reading keeps its color: usage only grows while an agent runs, and a
// passed reset restarts usage at zero. Staleness is shown in details.
fn tone(used: Option<u8>) -> Tone {
    match used {
        Some(90..) => Tone::Danger,
        Some(80..=89) => Tone::Warning,
        Some(_) => Tone::Good,
        None => Tone::Muted,
    }
}

fn current(limit: Option<Limit>, now: i64) -> Option<u8> {
    let limit = limit?;
    if limit.resets_at.is_some_and(|at| at <= now) {
        return Some(0);
    }
    Some(limit.used_percent.round().clamp(0., 100.) as u8)
}

#[derive(Clone, Copy)]
enum Period {
    FiveHour,
    Week,
}

impl Period {
    const ALL: [Self; 2] = [Self::FiveHour, Self::Week];

    fn label(self, detailed: bool) -> Tr {
        match (self, detailed) {
            (Self::FiveHour, false) => Tr::UsageFiveHour,
            (Self::Week, false) => Tr::UsageWeek,
            (Self::FiveHour, true) => Tr::UsageFiveHourDetail,
            (Self::Week, true) => Tr::UsageWeekDetail,
        }
    }

    fn reset_time(self, lang: Language, at: i64, zone: &impl TimeZone) -> Option<String> {
        let local = zone.timestamp_opt(at, 0).single()?;
        let (hour, minute) = (local.hour(), local.minute());
        Some(match self {
            Self::FiveHour => format!("{hour:02}:{minute:02}"),
            Self::Week => {
                let day = i18n::usage_weekday(lang, local.weekday());
                format!("{day}, {:02}.{:02}, {hour:02}:{minute:02}", local.day(), local.month())
            }
        })
    }
}

#[derive(Clone, Copy)]
struct Chip {
    now: i64,
    recorded_at: Option<i64>,
    reason: Option<Tr>,
    stale: bool,
    resets: [Option<i64>; 2],
    percentages: [Option<u8>; 2],
}

impl Chip {
    fn new(reading: Option<Reading>, reason: Option<Tr>, now: i64) -> Self {
        let windows = reading.map(|reading| reading.windows).unwrap_or_default();
        let limits = [windows.five_hour, windows.weekly];
        Self {
            now,
            recorded_at: reading.map(|reading| reading.at),
            reason,
            stale: reading.is_some_and(|reading| now.saturating_sub(reading.at) > STALE_SECS),
            resets: limits.map(|limit| limit.and_then(|limit| limit.resets_at)),
            percentages: if reason.is_some() { [None; 2] } else { limits.map(|limit| current(limit, now)) },
        }
    }

    fn shows_summary(&self) -> bool {
        self.recorded_at.is_some() || matches!(self.reason, Some(Tr::UsageClaudeNeedsWrap | Tr::UsageClaudeEdited))
    }

    fn updated(&self, lang: Language) -> Option<String> {
        let minutes = self.now.saturating_sub(self.recorded_at?).max(0) / 60;
        let mut label = i18n::usage_updated(lang, minutes);
        if self.stale {
            label.push_str(tr(lang, Tr::UsageStale));
        }
        Some(label)
    }

    fn reset_at(&self, period: Period) -> Option<i64> {
        self.resets[period as usize].filter(|&at| self.percentages[period as usize].is_some() && at > self.now)
    }

    fn countdown(&self, period: Period, lang: Language) -> Option<String> {
        let at = self.reset_at(period)?;
        chrono::DateTime::from_timestamp(at, 0)?;
        Some(i18n::usage_countdown(lang, at.saturating_sub(self.now) / 60))
    }

    fn reset_note(&self, period: Period) -> Option<Tr> {
        if self.resets[period as usize].is_some_and(|at| at <= self.now) {
            Some(Tr::UsageResetPassed)
        } else {
            self.percentages[period as usize].is_none().then_some(Tr::UsageNoReading)
        }
    }

    fn color(&self, used: Option<u8>, theme: &Theme) -> Hsla {
        match tone(used) {
            Tone::Muted => theme.muted_foreground,
            Tone::Good => theme.success,
            Tone::Warning => theme.warning,
            Tone::Danger => theme.danger,
        }
    }

    fn summary(&self, kind: AgentKind, lang: Language, theme: &Theme) -> Div {
        h_flex()
            .gap_2()
            .text_color(theme.muted_foreground)
            .child(agent_icon_element(kind, 12., theme.muted_foreground, theme.muted_foreground))
            .children(Period::ALL.map(|period| {
                let used = self.percentages[period as usize];
                h_flex()
                    .gap_1()
                    .child(tr(lang, period.label(false)))
                    .child(
                        div()
                            .text_color(self.color(used, theme))
                            .child(used.map_or_else(|| "—".into(), |used| format!("{used}%"))),
                    )
                    .children(self.countdown(period, lang))
            }))
    }

    fn details(&self, kind: AgentKind, lang: Language, theme: &Theme) -> Div {
        let name = if kind == AgentKind::Claude { "Claude Code" } else { "Codex" };
        v_flex()
            .w_full()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(agent_icon_element(kind, 14., theme.foreground, theme.foreground))
                            .child(div().text_sm().font_semibold().child(name)),
                    )
                    .children(self.updated(lang).map(|text| div().text_xs().text_color(theme.muted_foreground).child(text))),
            )
            .children(
                self.recorded_at
                    .filter(|_| self.reason.is_none())
                    .into_iter()
                    .flat_map(|_| Period::ALL)
                    .map(|period| self.meter(period, lang, theme)),
            )
            .children(
                self.reason
                    .or_else(|| self.recorded_at.is_none().then_some(Tr::UsageNoReading))
                    .map(|key| div().text_xs().text_color(theme.muted_foreground).child(tr(lang, key))),
            )
    }

    fn meter(&self, period: Period, lang: Language, theme: &Theme) -> Div {
        let used = self.percentages[period as usize];
        let color = self.color(used, theme);
        let reset = self.reset_at(period).and_then(|at| {
            let clock = period.reset_time(lang, at, &Local)?;
            Some(i18n::usage_reset(lang, at.saturating_sub(self.now) / 60, &clock))
        });
        v_flex()
            .w_full()
            .gap_1()
            .text_xs()
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(tr(lang, period.label(true)))
                    .child(div().text_color(color).child(used.map_or_else(
                        || "—".into(),
                        |used| i18n::usage_window(lang, used),
                    ))),
            )
            .child(
                div().w_full().h(px(5.)).rounded_full().bg(theme.border).children(
                    used.filter(|&used| used > 0)
                        .map(|used| div().h_full().w(relative(f32::from(used) / 100.)).rounded_full().bg(color)),
                ),
            )
            .children(
                reset.or_else(|| self.reset_note(period).map(|key| tr(lang, key).into()))
                    .map(|label| div().text_color(theme.muted_foreground).child(label)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(at: i64, percent: f64, resets_at: Option<i64>) -> Reading {
        Reading {
            windows: Windows { five_hour: Some(Limit { used_percent: percent, resets_at }), weekly: None },
            at,
        }
    }

    #[test]
    fn tone_thresholds_and_staleness() {
        assert_eq!(tone(Some(0)), Tone::Good);
        assert_eq!(tone(Some(79)), Tone::Good);
        assert_eq!(tone(None), Tone::Muted);
        assert_eq!(tone(Some(80)), Tone::Warning);
        assert_eq!(tone(Some(89)), Tone::Warning);
        assert_eq!(tone(Some(90)), Tone::Danger);
        let rounded = Chip::new(Some(reading(0, 79.5, None)), None, 0);
        assert_eq!(rounded.percentages[0], Some(80));
        assert_eq!(tone(rounded.percentages[0]), Tone::Warning);
        let sample = reading(0, 99.0, None);
        assert!(!Chip::new(Some(sample), None, STALE_SECS).stale);
        let stale = Chip::new(Some(sample), None, STALE_SECS + 1);
        assert!(stale.stale);
        // Regression: an old reading used to turn gray; it must keep its color.
        assert_eq!(tone(stale.percentages[0]), Tone::Danger);
        assert_eq!(stale.updated(Language::Uk).as_deref(), Some("оновлено 30 хв тому (застаріло)"));
    }

    #[test]
    fn expired_or_unavailable_samples_have_no_active_reset_or_progress() {
        let nearly_full = reading(0, 90.0, Some(200));
        let active = Chip::new(Some(nearly_full), None, 199);
        assert_eq!(active.percentages, [Some(90), None]);
        assert_eq!(active.reset_at(Period::FiveHour), Some(200));
        assert_eq!(active.reset_at(Period::Week), None);

        let passed = Chip::new(Some(nearly_full), None, 200);
        assert_eq!(passed.percentages, [Some(0), None]);
        assert_eq!(tone(passed.percentages[0]), Tone::Good);
        let mut both = nearly_full;
        both.windows.weekly = both.windows.five_hour;
        assert_eq!(Chip::new(Some(both), None, 201).percentages, [Some(0), Some(0)]);
        assert_eq!(passed.reset_at(Period::FiveHour), None);
        assert_eq!(tr(Language::En, passed.reset_note(Period::FiveHour).unwrap()), "Waiting for a new reading after reset");
        assert_eq!(tr(Language::En, passed.reset_note(Period::Week).unwrap()), "No usage data");
        let unavailable = Chip::new(Some(nearly_full), Some(Tr::UsageCodexFailed), 100);
        assert_eq!(unavailable.percentages, [None, None]);
        assert_eq!(unavailable.reset_at(Period::FiveHour), None);
    }

    #[test]
    fn status_bar_countdowns_are_bracketed_and_relative_for_both_windows() {
        let now = 1_800_000_000;
        let sample = Reading {
            windows: Windows {
                five_hour: Some(Limit { used_percent: 55., resets_at: Some(now + 80 * 60) }),
                weekly: Some(Limit { used_percent: 84., resets_at: Some(now + (4 * 24 + 15) * 3600) }),
            },
            at: now,
        };
        let chip = Chip::new(Some(sample), None, now);
        assert_eq!(chip.countdown(Period::FiveHour, Language::Uk).as_deref(), Some("[через 1г 20хв]"));
        assert_eq!(chip.countdown(Period::Week, Language::Uk).as_deref(), Some("[через 4д 15г]"));
        assert_eq!(chip.countdown(Period::FiveHour, Language::Ru).as_deref(), Some("[через 1ч 20мин]"));
        assert_eq!(chip.countdown(Period::FiveHour, Language::En).as_deref(), Some("[in 1h 20m]"));
    }

    #[test]
    fn status_bar_countdown_handles_the_last_minute_and_missing_timestamps() {
        let last_minute = Chip::new(Some(reading(30, 55., Some(60))), None, 30);
        assert_eq!(last_minute.countdown(Period::FiveHour, Language::Uk).as_deref(), Some("[через <1хв]"));
        let expired = Chip::new(Some(reading(30, 55., Some(60))), None, 60);
        assert_eq!(expired.countdown(Period::FiveHour, Language::Uk), None);
        for at in [None, Some(i64::MAX)] {
            let unknown = Chip::new(Some(reading(30, 55., at)), None, 30);
            assert_eq!(unknown.countdown(Period::FiveHour, Language::Uk), None);
        }
    }

    #[test]
    fn localized_usage_details() {
        assert_eq!(i18n::usage_window(Language::Uk, 18), "використано 18%");
        assert_eq!(i18n::usage_updated(Language::Ru, 2), "обновлено 2 мин назад");
        assert_eq!(i18n::usage_reset(Language::En, 8, "18:40"), "Resets: 18:40 · in 8 min");
        assert_eq!(i18n::usage_reset(Language::Uk, 1560, "сб, 21.11, 01:30"), "Скидання: сб, 21.11, 01:30 · через 1 д 2 год");
    }

    #[test]
    fn details_use_the_local_day_and_time_at_reset() {
        let utc = chrono::Utc.with_ymd_and_hms(2026, 11, 20, 23, 30, 0).unwrap();
        let zone = chrono::FixedOffset::east_opt(2 * 3600).unwrap();
        let at = utc.timestamp();
        assert_eq!(Period::FiveHour.reset_time(Language::Uk, at, &zone).as_deref(), Some("01:30"));
        assert_eq!(Period::Week.reset_time(Language::Uk, at, &zone).as_deref(), Some("сб, 21.11, 01:30"));
        assert_eq!(Period::Week.reset_time(Language::En, at, &zone).as_deref(), Some("Sat, 21.11, 01:30"));
        assert_eq!(Period::Week.reset_time(Language::Uk, i64::MAX, &zone), None);
    }

    #[test]
    fn isolated_statusline_requires_a_user_action() {
        let options = Options { enabled: true, wrap: false };
        assert!(!can_reconcile(true, None, options, false));
        assert!(!can_reconcile(true, Some(options), options, false));
        assert!(can_reconcile(true, Some(options), options, true));
        assert!(can_reconcile(true, Some(options), Options { wrap: true, ..options }, false));
        assert!(can_reconcile(false, None, options, false));
    }

    #[test]
    fn retry_only_after_a_minute_of_failure() {
        assert!(!retry_due(true, Duration::from_secs(59)));
        assert!(retry_due(true, Duration::from_secs(60)));
        assert!(!retry_due(false, Duration::from_secs(60)));
    }

    #[test]
    fn reconcile_runs_on_any_trigger_only() {
        assert!(!should_reconcile(false, false, false, false));
        assert!(should_reconcile(true, false, false, false));
        assert!(should_reconcile(false, true, false, false));
        assert!(should_reconcile(false, false, true, false));
        assert!(should_reconcile(false, false, false, true));
    }

    #[test]
    fn statusline_status_maps_every_state() {
        use StatuslineState::*;
        assert_eq!(statusline_status(Some(Installed), false, Some(true)), Some(Tr::ClaudeSlInstalledGitBash));
        assert_eq!(statusline_status(Some(Installed), false, Some(false)), Some(Tr::ClaudeSlInstalledPowerShell));
        assert_eq!(statusline_status(Some(Installed), false, None), Some(Tr::ClaudeSlInstalled));
        assert_eq!(statusline_status(Some(Unavailable), false, None), Some(Tr::ClaudeSlUnavailable));
        assert_eq!(statusline_status(Some(NeedsWrap), false, Some(true)), Some(Tr::ClaudeSlNeedsWrap));
        assert_eq!(statusline_status(Some(UserEdited), false, None), Some(Tr::ClaudeSlEdited));
        assert_eq!(statusline_status(Some(Off), false, None), None);
        assert_eq!(statusline_status(None, false, None), None);
        assert_eq!(statusline_status(None, true, None), Some(Tr::ClaudeSlFailed));
        assert_eq!(statusline_status(Some(Installed), true, Some(true)), Some(Tr::ClaudeSlFailed));
    }

    #[test]
    fn force_request_is_seen_once_and_shell_change_is_tracked() {
        // No paths: nothing on disk is touched.
        let mut watch = ClaudeWatch {
            last_attempt: Instant::now(),
            forced: 0,
            shell: None,
            path: None,
            config: None,
            exe: None,
            options: None,
            config_mtime: None,
            snapshot_mtime: None,
            version: None,
            snapshot: None,
            update: ClaudeUsage::default(),
        };
        let options = Options { enabled: false, wrap: false };
        // Disabled and unchanged: no work, state untouched; a force request is consumed.
        watch.check(options, 0);
        watch.check(options, 1);
        assert_eq!(watch.forced, 1);
        assert_eq!(watch.shell, Some(statusline::git_bash_detected()));
    }

    #[test]
    fn codex_poll_defers_start_and_requires_a_visible_window() {
        let mut poll = CodexPoll::default();
        let start = Instant::now();
        assert!(poll.begin(true, start).is_none());
        poll.enable(true, start);
        assert!(poll.begin(true, start + Duration::from_secs(1)).is_none());
        assert!(poll.begin(false, start + START_DELAY).is_none());
        let generation = poll.begin(true, start + START_DELAY).unwrap();
        assert!(poll.begin(true, start + START_DELAY + REFRESH).is_none());
        assert!(poll.finish(generation, true, start + START_DELAY));

        let success = start + START_DELAY;
        assert!(poll.begin(true, success + REFRESH - Duration::from_secs(1)).is_none());
        poll.focused = true;
        assert!(poll.begin(true, success + FOCUS_AGE).is_none());
        poll.focused = true;
        let focus_refresh = success + FOCUS_AGE + Duration::from_secs(1);
        assert_eq!(poll.begin(true, focus_refresh), Some(generation));
        assert!(poll.finish(generation, true, focus_refresh));
        assert_eq!(poll.begin(true, focus_refresh + REFRESH), Some(generation));
    }

    #[test]
    fn codex_poll_backs_off_and_discards_results_from_previous_enable_cycle() {
        let mut poll = CodexPoll::default();
        let start = Instant::now();
        poll.enable(true, start);
        let mut now = start + START_DELAY;
        let generation = poll.begin(true, now).unwrap();

        for seconds in [30, 60, 120, 240, 480, 900, 900] {
            assert!(poll.finish(generation, false, now));
            poll.focused = true;
            assert!(poll.begin(true, now + Duration::from_secs(seconds - 1)).is_none());
            now += Duration::from_secs(seconds);
            assert_eq!(poll.begin(true, now), Some(generation));
        }
        poll.enable(false, now);
        poll.enable(true, now);
        assert!(poll.begin(true, now + START_DELAY).is_none());
        assert!(!poll.finish(generation, true, now + START_DELAY));
        assert_ne!(poll.begin(true, now + START_DELAY), Some(generation));
    }
}
