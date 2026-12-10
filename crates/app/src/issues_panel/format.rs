//! Pure presentation helpers of the Issues tab: label colours, times, state badges and the
//! short texts of the rows. No GPUI here, so everything is unit-tested.

use chrono::{DateTime, Local, TimeZone};
use sich_git::forge::{IssueState, IssueStateReason};

use crate::i18n::{Language, Tr, relative_time, tr};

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

/// `3д тому` / `3d ago`; just the word for "now" below a minute. Empty for an unreadable time.
pub(super) fn ago_text(lang: Language, now_ms: u64, timestamp: &str) -> String {
    let Some(at) = iso_ms(timestamp) else { return String::new() };
    let relative = relative_time(lang, now_ms, at);
    if now_ms.saturating_sub(at) < 60_000 {
        return relative;
    }
    tr(lang, Tr::IssuesAgo).replace("{when}", &relative)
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

    #[test]
    fn ago_text_in_every_language() {
        let now = 1_795_343_400_000u64; // 2026-11-22T10:30:00Z
        let at = |ts: &str, lang| ago_text(lang, now, ts);
        assert_eq!(at("2026-11-22T10:29:30Z", Language::En), "now");
        assert_eq!(at("2026-11-22T10:29:30Z", Language::Uk), "щойно");
        assert_eq!(at("2026-11-22T09:30:00Z", Language::En), "1h ago");
        assert_eq!(at("2026-11-22T09:30:00Z", Language::Uk), "1год тому");
        assert_eq!(at("2026-11-22T09:30:00Z", Language::Ru), "1ч назад");
        assert_eq!(at("2026-11-19T10:30:00Z", Language::En), "3d ago");
        assert_eq!(at("not a date", Language::En), "");
        // A timestamp from the future (clock skew) reads as "now".
        assert_eq!(at("2026-11-22T11:30:00Z", Language::En), "now");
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
        assert_eq!(line, "#12 · opened 3d ago by alice · updated 1h ago");
        // Never updated since creation: no "updated" part.
        let fresh = meta_line(Language::En, now, 3, "bob", "2026-11-22T09:30:00Z", "2026-11-22T09:30:00Z");
        assert_eq!(fresh, "#3 · opened 1h ago by bob");
        // Unreadable creation time falls back to the author alone.
        assert_eq!(meta_line(Language::En, now, 3, "bob", "", ""), "#3 · bob");
        assert!(meta_line(Language::Uk, now, 12, "alice", "2026-11-19T10:30:00Z", "2026-11-22T09:30:00Z").contains("3д тому"));
    }
}
