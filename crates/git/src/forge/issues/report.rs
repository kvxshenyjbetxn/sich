//! Text for the "Send to agent" action of an issue. Pure functions.
use std::fmt::Write as _;
use std::path::Path;

use super::super::remote::RemoteRepo;
use super::model::{IssueDetails, IssueState};

const MAX_TITLE_CHARS: usize = 80;

/// Removes `<!-- ... -->` blocks (issue templates are full of them). An unterminated comment
/// is dropped up to the end of the text.
pub fn strip_html_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start + 4..].find("-->") {
            Some(end) => rest = &rest[start + 4 + end + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn clean_body(body: &str) -> String {
    let stripped = strip_html_comments(body);
    let trimmed = stripped.trim();
    if trimmed.is_empty() { "_(no description)_".to_owned() } else { trimmed.replace("\r\n", "\n") }
}

/// A markdown document for an AI agent: the issue, its discussion and what to do about it.
pub fn issue_report(details: &IssueDetails, repo: &RemoteRepo) -> String {
    let s = &details.summary;
    let mut out = String::new();
    let _ = writeln!(out, "# {}/{}#{}: {}\n", repo.owner, repo.name, s.number, s.title.trim());
    let _ = writeln!(out, "- URL: {}", s.url);
    let state = match s.state_reason {
        Some(reason) if s.state == IssueState::Closed => format!("{} ({})", s.state.label(), reason.label()),
        _ => s.state.label().to_owned(),
    };
    let _ = writeln!(out, "- State: {state}");
    let _ = writeln!(out, "- Author: @{}", s.author);
    if !s.labels.is_empty() {
        let labels: Vec<&str> = s.labels.iter().map(|l| l.name.as_str()).collect();
        let _ = writeln!(out, "- Labels: {}", labels.join(", "));
    }
    if !s.assignees.is_empty() {
        let who: Vec<String> = s.assignees.iter().map(|a| format!("@{a}")).collect();
        let _ = writeln!(out, "- Assignees: {}", who.join(", "));
    }
    if let Some(milestone) = &details.milestone {
        let _ = writeln!(out, "- Milestone: {milestone}");
    }
    if !details.linked_prs.is_empty() {
        let _ = writeln!(out, "- Linked pull requests:");
        for pr in &details.linked_prs {
            let _ = writeln!(out, "  - {}#{} {} [{}] {}", pr.repo, pr.number, pr.title.trim(), pr.state, pr.url);
        }
    }
    let _ = writeln!(out, "- Created: {}", s.created_at);
    let _ = writeln!(out, "\n## Description\n\n{}", clean_body(&details.body));
    let _ = writeln!(out, "\n## Comments ({})\n", details.comments.len());
    if details.comments.is_empty() {
        out.push_str("_(none)_\n");
    }
    for comment in &details.comments {
        let _ = writeln!(out, "### @{} on {}\n\n{}\n", comment.author, comment.created_at, clean_body(&comment.body));
    }
    if details.comments_truncated {
        out.push_str("_(more comments exist on GitHub than are shown here)_\n\n");
    }
    let _ = write!(
        out,
        "## Your task\n\n\
         1. Investigate the codebase and find the cause of this issue (or the place the requested change belongs).\n\
         2. Fix it with a focused change.\n\
         3. Add or update tests that cover the fix.\n\
         4. Mention `Fixes #{}` in the commit message and the pull request description.\n",
        s.number
    );
    out
}

/// Title safe to put inside double quotes in PowerShell, cmd and POSIX sh: quotes become `'`;
/// backslash, backtick, `$`, `%`, `!` and control characters become spaces; runs of spaces
/// collapse. Capped at 80 characters.
fn safe_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut last_space = true;
    for c in title.chars() {
        let c = match c {
            '"' | '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' => '\'',
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' => '\'',
            '\\' | '`' | '$' | '%' | '!' => ' ',
            c if c.is_control() || c.is_whitespace() => ' ',
            c => c,
        };
        if c == ' ' {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    let out = out.trim_end();
    if out.chars().count() > MAX_TITLE_CHARS {
        out.chars().take(MAX_TITLE_CHARS).collect::<String>().trim_end().to_owned() + "..."
    } else {
        out.to_owned()
    }
}

/// The single line pasted into the agent terminal (or passed as a CLI prompt argument). It has
/// no line breaks, and the title is sanitized for every shell; the full report is in
/// `report_path`.
pub fn issue_agent_line(number: u64, title: &str, report_path: &Path) -> String {
    let title = safe_title(title);
    let path: String = report_path.display().to_string().chars().filter(|c| !c.is_control()).collect();
    let title = if title.is_empty() { String::new() } else { format!(" ({title})") };
    format!("Fix GitHub issue #{number}{title}: full report in {path}. Read it and fix the issue.")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::super::comments::{Reaction, ReactionKind};
    use super::super::model::{IssueComment, IssueLabel, IssueStateReason, IssueSummary, LinkedPr};
    use super::*;

    fn details() -> IssueDetails {
        IssueDetails {
            summary: IssueSummary {
                number: 12,
                title: " Crash on start ".into(),
                state: IssueState::Closed,
                state_reason: Some(IssueStateReason::Completed),
                author: "alice".into(),
                labels: vec![
                    IssueLabel { name: "bug".into(), color: "f00".into(), description: None },
                    IssueLabel { name: "p1".into(), color: "0f0".into(), description: None },
                ],
                assignees: vec!["bob".into()],
                comment_count: 1,
                created_at: "2024-01-01T00:00:00Z".into(),
                updated_at: "2024-01-02T00:00:00Z".into(),
                url: "https://github.com/o/r/issues/12".into(),
                milestone: Some("v1".into()),
            },
            id: "I_1".into(),
            body: "Steps:<!-- hidden template -->\n1. run it\r\n2. crash".into(),
            body_html: None,
            reactions: vec![Reaction { content: ReactionKind::Eyes, count: 1, viewer_has: false }],
            comments: vec![IssueComment {
                id: "IC".into(),
                database_id: None,
                author: "carol".into(),
                author_association: None,
                body: "Same here <!-- x --> on mac".into(),
                body_html: None,
                created_at: "2024-01-03T00:00:00Z".into(),
                updated_at: "2024-01-03T00:00:00Z".into(),
                url: String::new(),
                viewer_did_author: false,
                viewer_can_update: false,
                viewer_can_delete: false,
                reactions: vec![],
            }],
            comments_truncated: false,
            linked_prs: vec![LinkedPr {
                number: 15,
                title: "Fix crash".into(),
                state: "MERGED".into(),
                url: "https://github.com/o/r/pull/15".into(),
                repo: "o/r".into(),
            }],
            milestone: Some("v1".into()),
            viewer_can_update: true,
            locked: false,
        }
    }

    #[test]
    fn strips_html_comments() {
        assert_eq!(strip_html_comments("a<!-- b -->c<!--d-->e"), "ace");
        assert_eq!(strip_html_comments("a<!-- never closed"), "a");
        assert_eq!(strip_html_comments("a<!--\nmulti\nline\n-->b"), "ab");
        assert_eq!(strip_html_comments("no comments"), "no comments");
    }

    #[test]
    fn report_has_header_body_comments_and_task() {
        let repo = RemoteRepo::parse("https://github.com/o/r.git").unwrap();
        let report = issue_report(&details(), &repo);
        assert!(report.starts_with("# o/r#12: Crash on start\n"));
        assert!(report.contains("- URL: https://github.com/o/r/issues/12"));
        assert!(report.contains("- State: closed (completed)"));
        assert!(report.contains("- Labels: bug, p1"));
        assert!(report.contains("- Assignees: @bob"));
        assert!(report.contains("- Milestone: v1"));
        assert!(report.contains("o/r#15 Fix crash [MERGED] https://github.com/o/r/pull/15"));
        assert!(report.contains("Steps:\n1. run it\n2. crash"));
        assert!(!report.contains("hidden template"));
        assert!(report.contains("### @carol on 2024-01-03T00:00:00Z"));
        assert!(report.contains("Same here  on mac"));
        assert!(report.contains("## Your task"));
        assert!(report.contains("`Fixes #12`"));
        assert!(report.contains("tests"));
    }

    #[test]
    fn report_handles_empty_parts() {
        let repo = RemoteRepo::parse("https://github.com/o/r.git").unwrap();
        let mut d = details();
        d.body = "<!-- only a template -->".into();
        d.comments.clear();
        d.linked_prs.clear();
        d.summary.labels.clear();
        d.summary.assignees.clear();
        d.milestone = None;
        d.comments_truncated = true;
        let report = issue_report(&d, &repo);
        assert!(report.contains("_(no description)_"));
        assert!(report.contains("_(none)_"));
        assert!(report.contains("more comments exist"));
        assert!(!report.contains("Labels:"));
        assert!(!report.contains("Linked pull requests"));
    }

    #[test]
    fn agent_line_basic() {
        let line = issue_agent_line(12, "Crash on start", &PathBuf::from("/tmp/reports/issue-12.md"));
        assert_eq!(
            line,
            "Fix GitHub issue #12 (Crash on start): full report in /tmp/reports/issue-12.md. Read it and fix the issue."
        );
    }

    #[test]
    fn agent_line_is_sanitized() {
        let nasty = "a\"b `c` $(rm -rf /) %PATH% !x \\ \r\n\t\u{7}end \u{201c}q\u{201d} \u{2019}";
        let line = issue_agent_line(1, nasty, Path::new("p"));
        assert_eq!(line.lines().count(), 1);
        let title = &line["Fix GitHub issue #1 (".len()..line.find("): full report").unwrap()];
        for bad in ['"', '`', '$', '%', '!', '\\', '\n', '\r', '\t', '\u{7}', '\u{201c}', '\u{201d}', '\u{2019}'] {
            assert!(!title.contains(bad), "title still contains {bad:?}: {title}");
        }
        assert_eq!(title, "a'b c (rm -rf /) PATH x end 'q' '");
        assert!(!line.contains("  "));
    }

    #[test]
    fn agent_line_caps_title_and_handles_empty() {
        let line = issue_agent_line(2, &"x".repeat(200), Path::new("p"));
        let title = &line["Fix GitHub issue #2 (".len()..line.find("): full report").unwrap()];
        assert_eq!(title, format!("{}...", "x".repeat(80)));
        let multi = issue_agent_line(2, &"ї".repeat(100), Path::new("p"));
        assert!(multi.contains(&"ї".repeat(80)));
        assert!(!multi.contains(&"ї".repeat(81)));
        let empty = issue_agent_line(3, " \"\" ", Path::new("p"));
        assert!(empty.starts_with("Fix GitHub issue #3 (''):"));
        let blank = issue_agent_line(3, "`$%!", Path::new("p"));
        assert!(blank.starts_with("Fix GitHub issue #3: full report"));
    }

    #[test]
    fn agent_line_strips_control_chars_from_path() {
        let line = issue_agent_line(4, "t", Path::new("a\nb\rc"));
        assert_eq!(line.lines().count(), 1);
        assert!(line.contains("full report in abc."));
    }
}
