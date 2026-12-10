//! Pure presentation helpers of the Issues tab: label colours, times, state badges and the
//! short texts of the rows. No GPUI here, so everything is unit-tested.

use chrono::{DateTime, Datelike, Local, TimeZone};
use sich_git::forge::{IssueState, IssueStateReason};

use crate::i18n::{Language, PluralForm, Tr, plural_form, tr};

/// Grey GitHub shows for a label whose colour cannot be read.
const FALLBACK_RGB: (u8, u8, u8) = (0x8b, 0x94, 0x9e);

/// `d73a4a` (a leading `#` is allowed) as red, green, blue.
pub(super) fn parse_hex(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let channel = |range: std::ops::Range<usize>| u8::from_str_radix(&hex[range], 16).ok();
    Some((channel(0..2)?, channel(2..4)?, channel(4..6)?))
}

/// The colour a label is drawn with (the fallback grey for an unreadable one).
pub(super) fn label_rgb(hex: &str) -> u32 {
    let (r, g, b) = parse_hex(hex).unwrap_or(FALLBACK_RGB);
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

/// Whether text on a label with this colour must be black (a light background); otherwise white.
/// Perceived brightness of the colour, as GitHub's own label rendering does roughly.
pub(super) fn label_text_is_dark(hex: &str) -> bool {
    let (r, g, b) = parse_hex(hex).unwrap_or(FALLBACK_RGB);
    (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000 >= 140
}

/// Unix milliseconds of an RFC 3339 timestamp.
pub(super) fn iso_ms(text: &str) -> Option<u64> {
    let parsed = DateTime::parse_from_rfc3339(text.trim()).ok()?;
    u64::try_from(parsed.timestamp_millis()).ok()
}

/// Elapsed time after which a date is shown instead of "N days ago" (GitHub: 30 days).
const RELATIVE_DAYS_MAX: i64 = 30;

#[derive(Clone, Copy)]
enum Unit {
    Minute,
    Hour,
    Day,
}

/// `unit` in the plural form `n` needs (the accusative after "N" in uk/ru: 1 хвилину, 1 годину).
fn unit_word(lang: Language, unit: Unit, n: u64) -> &'static str {
    use PluralForm::{Few, Many, One};
    use Unit::{Day, Hour, Minute};
    match (lang, unit, plural_form(lang, n)) {
        (Language::En, Minute, One) => "minute",
        (Language::En, Minute, _) => "minutes",
        (Language::En, Hour, One) => "hour",
        (Language::En, Hour, _) => "hours",
        (Language::En, Day, One) => "day",
        (Language::En, Day, _) => "days",
        (Language::Uk, Minute, One) => "хвилину",
        (Language::Uk, Minute, Few) => "хвилини",
        (Language::Uk, Minute, Many) => "хвилин",
        (Language::Uk, Hour, One) => "годину",
        (Language::Uk, Hour, Few) => "години",
        (Language::Uk, Hour, Many) => "годин",
        (Language::Uk, Day, One) => "день",
        (Language::Uk, Day, Few) => "дні",
        (Language::Uk, Day, Many) => "днів",
        (Language::Ru, Minute, One) => "минуту",
        (Language::Ru, Minute, Few) => "минуты",
        (Language::Ru, Minute, Many) => "минут",
        (Language::Ru, Hour, One) => "час",
        (Language::Ru, Hour, Few) => "часа",
        (Language::Ru, Hour, Many) => "часов",
        (Language::Ru, Day, One) => "день",
        (Language::Ru, Day, Few) => "дня",
        (Language::Ru, Day, Many) => "дней",
    }
}

/// `5 minutes ago` / `5 хвилин тому` / `5 минут назад`.
fn ago_phrase(lang: Language, n: u64, unit: Unit) -> String {
    let word = unit_word(lang, unit, n);
    match lang {
        Language::En => format!("{n} {word} ago"),
        Language::Uk => format!("{n} {word} тому"),
        Language::Ru => format!("{n} {word} назад"),
    }
}

fn month_abbr(lang: Language, month0: u32) -> &'static str {
    const EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const UK: [&str; 12] =
        ["січ.", "лют.", "бер.", "квіт.", "трав.", "черв.", "лип.", "серп.", "вер.", "жовт.", "лист.", "груд."];
    const RU: [&str; 12] =
        ["янв.", "февр.", "мар.", "апр.", "мая", "июн.", "июл.", "авг.", "сент.", "окт.", "нояб.", "дек."];
    let table = match lang {
        Language::En => &EN,
        Language::Uk => &UK,
        Language::Ru => &RU,
    };
    table[(month0 as usize).min(11)]
}

/// The date GitHub shows for something older than a month: `on Oct 12` (this year) or
/// `on Oct 12, 2023`.
fn date_phrase<Tz: TimeZone>(lang: Language, now: &DateTime<Tz>, at: &DateTime<Tz>) -> String {
    let (month, day) = (month_abbr(lang, at.month0()), at.day());
    let with_year = at.year() != now.year();
    match (lang, with_year) {
        (Language::En, false) => format!("on {month} {day}"),
        (Language::En, true) => format!("on {month} {day}, {}", at.year()),
        (Language::Uk, false) => format!("{day} {month}"),
        (Language::Uk, true) => format!("{day} {month} {} р.", at.year()),
        (Language::Ru, false) => format!("{day} {month}"),
        (Language::Ru, true) => format!("{day} {month} {} г.", at.year()),
    }
}

/// GitHub's wording of how long ago `at` was: just now / N minutes ago / N hours ago /
/// yesterday / N days ago (up to 30 days), then a date. A time in the future (clock skew) reads
/// as "just now".
fn when_phrase<Tz: TimeZone>(lang: Language, now: &DateTime<Tz>, at: &DateTime<Tz>) -> String {
    let secs = now.clone().signed_duration_since(at.clone()).num_seconds();
    if secs < 60 {
        return match lang {
            Language::En => "just now",
            Language::Uk => "щойно",
            Language::Ru => "только что",
        }
        .to_owned();
    }
    if secs < 3600 {
        return ago_phrase(lang, (secs / 60) as u64, Unit::Minute);
    }
    if secs < 86_400 {
        return ago_phrase(lang, (secs / 3600) as u64, Unit::Hour);
    }
    let days = secs / 86_400;
    if days == 1 {
        return match lang {
            Language::En => "yesterday",
            Language::Uk => "вчора",
            Language::Ru => "вчера",
        }
        .to_owned();
    }
    if days <= RELATIVE_DAYS_MAX {
        return ago_phrase(lang, days as u64, Unit::Day);
    }
    date_phrase(lang, now, at)
}

fn local_from_ms(ms: u64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(i64::try_from(ms).ok()?).single()
}

/// How long ago `timestamp` was, GitHub style (`3 days ago`, `on Oct 12`). Empty for an
/// unreadable time.
pub(super) fn ago_text(lang: Language, now_ms: u64, timestamp: &str) -> String {
    let Some(at) = iso_ms(timestamp) else { return String::new() };
    match (local_from_ms(now_ms), local_from_ms(at)) {
        (Some(now), Some(at)) => when_phrase(lang, &now, &at),
        _ => String::new(),
    }
}

/// `1 comment` / `8 comments` / `5 коментарів` / `3 комментария`.
pub(super) fn comments_count(lang: Language, n: u64) -> String {
    use PluralForm::{Few, Many, One};
    let word = match (lang, plural_form(lang, n)) {
        (Language::En, One) => "comment",
        (Language::En, _) => "comments",
        (Language::Uk, One) => "коментар",
        (Language::Uk, Few) => "коментарі",
        (Language::Uk, Many) => "коментарів",
        (Language::Ru, One) => "комментарий",
        (Language::Ru, Few) => "комментария",
        (Language::Ru, Many) => "комментариев",
    };
    format!("{n} {word}")
}

fn format_abs<Tz: TimeZone>(moment: DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    moment.format("%Y-%m-%d %H:%M").to_string()
}

/// The time in the user's zone for a tooltip, e.g. `2026-11-22 10:30`.
pub(super) fn absolute_local(timestamp: &str) -> Option<String> {
    let parsed = DateTime::parse_from_rfc3339(timestamp.trim()).ok()?;
    Some(format_abs(parsed.with_timezone(&Local)))
}

/// What an issue looks like in the list and in the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StateKind {
    Open,
    /// Closed as completed (or closed without a reason).
    Completed,
    /// Closed as not planned or as a duplicate.
    NotPlanned,
}

pub(super) fn state_kind(state: IssueState, reason: Option<IssueStateReason>) -> StateKind {
    match (state, reason) {
        (IssueState::Open, _) => StateKind::Open,
        (IssueState::Closed, Some(IssueStateReason::NotPlanned | IssueStateReason::Duplicate)) => StateKind::NotPlanned,
        (IssueState::Closed, _) => StateKind::Completed,
    }
}

/// The text of the state badge.
pub(super) fn state_text(state: IssueState, reason: Option<IssueStateReason>) -> Tr {
    match (state, reason) {
        (IssueState::Open, _) => Tr::IssuesStateOpen,
        (IssueState::Closed, Some(IssueStateReason::NotPlanned)) => Tr::IssuesStateNotPlanned,
        (IssueState::Closed, Some(IssueStateReason::Duplicate)) => Tr::IssuesStateDuplicate,
        (IssueState::Closed, _) => Tr::IssuesStateClosed,
    }
}

/// The badge next to a comment's author (`authorAssociation`); nothing for plain visitors.
pub(super) fn association_text(association: &str) -> Option<Tr> {
    match association {
        "OWNER" => Some(Tr::IssuesRoleOwner),
        "MEMBER" => Some(Tr::IssuesRoleMember),
        "COLLABORATOR" => Some(Tr::IssuesRoleCollaborator),
        "CONTRIBUTOR" => Some(Tr::IssuesRoleContributor),
        "FIRST_TIME_CONTRIBUTOR" | "FIRST_TIMER" => Some(Tr::IssuesRoleFirstTime),
        _ => None,
    }
}

/// `alice, bob` or `alice, bob +2`.
pub(super) fn compact_logins(logins: &[String], max: usize) -> String {
    let shown: Vec<&str> = logins.iter().take(max).map(String::as_str).collect();
    let rest = logins.len().saturating_sub(max);
    if rest == 0 { shown.join(", ") } else { format!("{} +{rest}", shown.join(", ")) }
}

/// The meta line of a row: `#12 · opened 3d ago by alice · updated 1h ago`.
pub(super) fn meta_line(lang: Language, now_ms: u64, number: u64, author: &str, created: &str, updated: &str) -> String {
    let mut parts = vec![format!("#{number}")];
    let opened = ago_text(lang, now_ms, created);
    if !opened.is_empty() {
        parts.push(tr(lang, Tr::IssuesMetaOpened).replace("{when}", &opened).replace("{user}", author));
    } else {
        parts.push(author.to_owned());
    }
    let changed = ago_text(lang, now_ms, updated);
    if !changed.is_empty() && updated != created {
        parts.push(tr(lang, Tr::IssuesMetaUpdated).replace("{when}", &changed));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, Utc};

    use super::*;

    #[test]
    fn hex_parsing() {
        assert_eq!(parse_hex("d73a4a"), Some((0xd7, 0x3a, 0x4a)));
        assert_eq!(parse_hex("#FFFFFF"), Some((255, 255, 255)));
        assert_eq!(parse_hex(" 000000 "), Some((0, 0, 0)));
        assert_eq!(parse_hex("fff"), None);
        assert_eq!(parse_hex("gggggg"), None);
        assert_eq!(parse_hex(""), None);
        assert_eq!(parse_hex("ééé"), None, "multi-byte input must not panic");
        assert_eq!(label_rgb("ff0000"), 0xff0000);
        assert_eq!(label_rgb("nonsense"), 0x8b949e);
    }

    #[test]
    fn label_text_colour_follows_the_background_brightness() {
        // Dark backgrounds get white text...
        for dark in ["d73a4a", "0e8a16", "7057ff", "000000", "008672", "b60205", "5319e7"] {
            assert!(!label_text_is_dark(dark), "{dark} should have white text");
        }
        // ...light ones black text.
        for light in ["ffffff", "fbca04", "a2eeef", "cfd3d7", "e4e669", "c5def5", "f9d0c4"] {
            assert!(label_text_is_dark(light), "{light} should have black text");
        }
        // The unreadable fallback grey is light enough for black text.
        assert!(label_text_is_dark("zzz"));
    }

    #[test]
    fn iso_times() {
        assert_eq!(iso_ms("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(iso_ms("2026-11-22T10:30:00+01:00"), Some(1_795_339_800_000));
        assert_eq!(iso_ms("garbage"), None);
        assert_eq!(iso_ms(""), None);
        assert_eq!(iso_ms("1969-12-31T23:59:59Z"), None, "before the epoch");
    }

    fn at_utc(ts: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(ts).unwrap().with_timezone(&Utc)
    }

    /// `when_phrase` for `at` seen from 2026-11-22T10:30:00Z.
    fn phrase(lang: Language, at: &str) -> String {
        when_phrase(lang, &at_utc("2026-11-22T10:30:00Z"), &at_utc(at))
    }

    #[test]
    fn github_boundaries_in_english() {
        let p = |at: &str| phrase(Language::En, at);
        assert_eq!(p("2026-11-22T10:29:30Z"), "just now"); // 30 s
        assert_eq!(p("2026-11-22T10:29:01Z"), "just now"); // 59 s
        assert_eq!(p("2026-11-22T10:29:00Z"), "1 minute ago"); // 60 s
        assert_eq!(p("2026-11-22T09:31:00Z"), "59 minutes ago");
        assert_eq!(p("2026-11-22T09:30:00Z"), "1 hour ago");
        assert_eq!(p("2026-11-21T11:30:00Z"), "23 hours ago");
        assert_eq!(p("2026-11-21T10:30:00Z"), "yesterday"); // exactly 1 day
        assert_eq!(p("2026-11-20T10:31:00Z"), "yesterday"); // 1 day 23 h
        assert_eq!(p("2026-11-20T10:30:00Z"), "2 days ago");
        assert_eq!(p("2026-10-23T10:30:00Z"), "30 days ago");
        assert_eq!(p("2026-10-22T10:30:00Z"), "on Oct 22"); // 31 days
        assert_eq!(p("2026-01-05T10:30:00Z"), "on Jan 5");
        assert_eq!(p("2025-12-31T10:30:00Z"), "on Dec 31, 2025"); // previous year
        assert_eq!(p("2023-10-12T08:00:00Z"), "on Oct 12, 2023");
        // Clock skew: the future reads as just now.
        assert_eq!(p("2026-11-22T11:30:00Z"), "just now");
    }

    #[test]
    fn dates_in_ukrainian_and_russian() {
        assert_eq!(phrase(Language::Uk, "2026-10-12T10:30:00Z"), "12 жовт.");
        assert_eq!(phrase(Language::Uk, "2023-03-01T10:30:00Z"), "1 бер. 2023 р.");
        assert_eq!(phrase(Language::Ru, "2026-05-09T10:30:00Z"), "9 мая");
        assert_eq!(phrase(Language::Ru, "2023-10-12T10:30:00Z"), "12 окт. 2023 г.");
        assert_eq!(phrase(Language::Uk, "2026-11-21T10:30:00Z"), "вчора");
        assert_eq!(phrase(Language::Ru, "2026-11-21T10:30:00Z"), "вчера");
        assert_eq!(phrase(Language::Uk, "2026-11-22T10:29:30Z"), "щойно");
        assert_eq!(phrase(Language::Ru, "2026-11-22T10:29:30Z"), "только что");
    }

    #[test]
    fn every_month_has_a_name_in_every_language() {
        for lang in Language::ALL {
            let names: Vec<&str> = (0..12).map(|m| month_abbr(lang, m)).collect();
            assert!(names.iter().all(|n| !n.is_empty()));
            let mut unique = names.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), 12, "{lang:?}");
        }
    }

    #[test]
    fn relative_plurals_in_ukrainian() {
        let p = |at: &str| phrase(Language::Uk, at);
        assert_eq!(p("2026-11-22T10:29:00Z"), "1 хвилину тому");
        assert_eq!(p("2026-11-22T10:28:00Z"), "2 хвилини тому");
        assert_eq!(p("2026-11-22T10:25:00Z"), "5 хвилин тому");
        assert_eq!(p("2026-11-22T10:19:00Z"), "11 хвилин тому");
        assert_eq!(p("2026-11-22T10:09:00Z"), "21 хвилину тому");
        assert_eq!(p("2026-11-22T09:30:00Z"), "1 годину тому");
        assert_eq!(p("2026-11-22T07:30:00Z"), "3 години тому");
        assert_eq!(p("2026-11-22T05:30:00Z"), "5 годин тому");
        assert_eq!(p("2026-11-19T10:30:00Z"), "3 дні тому");
        assert_eq!(p("2026-11-17T10:30:00Z"), "5 днів тому");
        assert_eq!(p("2026-11-01T10:30:00Z"), "21 день тому");
        assert_eq!(p("2026-11-10T10:30:00Z"), "12 днів тому");
    }

    #[test]
    fn relative_plurals_in_russian() {
        let p = |at: &str| phrase(Language::Ru, at);
        assert_eq!(p("2026-11-22T10:29:00Z"), "1 минуту назад");
        assert_eq!(p("2026-11-22T10:27:00Z"), "3 минуты назад");
        assert_eq!(p("2026-11-22T10:25:00Z"), "5 минут назад");
        assert_eq!(p("2026-11-22T09:30:00Z"), "1 час назад");
        assert_eq!(p("2026-11-22T08:30:00Z"), "2 часа назад");
        assert_eq!(p("2026-11-22T05:30:00Z"), "5 часов назад");
        assert_eq!(p("2026-11-02T10:30:00Z"), "20 дней назад");
        assert_eq!(p("2026-11-19T10:30:00Z"), "3 дня назад");
        assert_eq!(p("2026-11-01T10:30:00Z"), "21 день назад");
    }

    #[test]
    fn ago_text_goes_through_the_local_zone() {
        let now = 1_795_343_400_000u64; // 2026-11-22T10:30:00Z
        let at = |ts: &str, lang| ago_text(lang, now, ts);
        assert_eq!(at("2026-11-22T10:29:30Z", Language::En), "just now");
        assert_eq!(at("2026-11-22T09:30:00Z", Language::En), "1 hour ago");
        assert_eq!(at("2026-11-19T10:30:00Z", Language::Uk), "3 дні тому");
        assert_eq!(at("not a date", Language::En), "");
        assert_eq!(at("", Language::En), "");
    }

    #[test]
    fn comment_counts_with_plurals() {
        let c = comments_count;
        assert_eq!(c(Language::En, 0), "0 comments");
        assert_eq!(c(Language::En, 1), "1 comment");
        assert_eq!(c(Language::En, 8), "8 comments");
        assert_eq!(c(Language::Uk, 1), "1 коментар");
        assert_eq!(c(Language::Uk, 3), "3 коментарі");
        assert_eq!(c(Language::Uk, 8), "8 коментарів");
        assert_eq!(c(Language::Uk, 11), "11 коментарів");
        assert_eq!(c(Language::Uk, 21), "21 коментар");
        assert_eq!(c(Language::Uk, 0), "0 коментарів");
        assert_eq!(c(Language::Ru, 1), "1 комментарий");
        assert_eq!(c(Language::Ru, 2), "2 комментария");
        assert_eq!(c(Language::Ru, 8), "8 комментариев");
        assert_eq!(c(Language::Ru, 12), "12 комментариев");
        assert_eq!(c(Language::Ru, 22), "22 комментария");
    }

    #[test]
    fn absolute_time_is_formatted_to_the_minute() {
        let moment = DateTime::parse_from_rfc3339("2026-11-22T10:30:45Z").unwrap();
        assert_eq!(format_abs(moment.with_timezone(&Utc)), "2026-11-22 10:30");
        assert_eq!(format_abs(moment.with_timezone(&FixedOffset::east_opt(2 * 3600).unwrap())), "2026-11-22 12:30");
        assert!(absolute_local("2026-11-22T10:30:45Z").is_some());
        assert_eq!(absolute_local("nope"), None);
    }

    #[test]
    fn state_kinds_and_texts() {
        use IssueStateReason::*;
        assert_eq!(state_kind(IssueState::Open, None), StateKind::Open);
        assert_eq!(state_kind(IssueState::Open, Some(Reopened)), StateKind::Open);
        assert_eq!(state_kind(IssueState::Closed, Some(Completed)), StateKind::Completed);
        assert_eq!(state_kind(IssueState::Closed, None), StateKind::Completed);
        assert_eq!(state_kind(IssueState::Closed, Some(NotPlanned)), StateKind::NotPlanned);
        assert_eq!(state_kind(IssueState::Closed, Some(Duplicate)), StateKind::NotPlanned);
        assert_eq!(state_text(IssueState::Open, None), Tr::IssuesStateOpen);
        assert_eq!(state_text(IssueState::Closed, Some(Completed)), Tr::IssuesStateClosed);
        assert_eq!(state_text(IssueState::Closed, Some(NotPlanned)), Tr::IssuesStateNotPlanned);
        assert_eq!(state_text(IssueState::Closed, Some(Duplicate)), Tr::IssuesStateDuplicate);
    }

    #[test]
    fn association_badges() {
        assert_eq!(association_text("OWNER"), Some(Tr::IssuesRoleOwner));
        assert_eq!(association_text("MEMBER"), Some(Tr::IssuesRoleMember));
        assert_eq!(association_text("COLLABORATOR"), Some(Tr::IssuesRoleCollaborator));
        assert_eq!(association_text("CONTRIBUTOR"), Some(Tr::IssuesRoleContributor));
        assert_eq!(association_text("FIRST_TIMER"), Some(Tr::IssuesRoleFirstTime));
        assert_eq!(association_text("FIRST_TIME_CONTRIBUTOR"), Some(Tr::IssuesRoleFirstTime));
        assert_eq!(association_text("NONE"), None);
        assert_eq!(association_text(""), None);
    }

    #[test]
    fn compact_assignees() {
        let names: Vec<String> = ["a", "b", "c", "d"].map(str::to_owned).to_vec();
        assert_eq!(compact_logins(&names, 2), "a, b +2");
        assert_eq!(compact_logins(&names, 4), "a, b, c, d");
        assert_eq!(compact_logins(&names[..1], 2), "a");
        assert_eq!(compact_logins(&[], 2), "");
    }

    #[test]
    fn meta_line_parts() {
        let now = 1_795_343_400_000u64;
        let line = meta_line(Language::En, now, 12, "alice", "2026-11-19T10:30:00Z", "2026-11-22T09:30:00Z");
        assert_eq!(line, "#12 · opened 3 days ago by alice · updated 1 hour ago");
        // Never updated since creation: no "updated" part.
        let fresh = meta_line(Language::En, now, 3, "bob", "2026-11-22T09:30:00Z", "2026-11-22T09:30:00Z");
        assert_eq!(fresh, "#3 · opened 1 hour ago by bob");
        // Unreadable creation time falls back to the author alone.
        assert_eq!(meta_line(Language::En, now, 3, "bob", "", ""), "#3 · bob");
        assert!(meta_line(Language::Uk, now, 12, "alice", "2026-11-19T10:30:00Z", "2026-11-22T09:30:00Z").contains("3 дні тому"));
    }
}
