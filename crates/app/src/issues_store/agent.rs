//! "Send to agent" for an issue: the report file, the worktree name and the `claude` command.
//! Everything here is pure (the file write takes its directory), so it is unit-tested.

use std::path::{Path, PathBuf};

use sich_git::forge::RemoteRepo;

/// Longest slug in a worktree name.
const MAX_SLUG: usize = 30;

/// `issue-<owner>-<repo>-<number>.md`; characters outside `[A-Za-z0-9._-]` become `-`.
pub(crate) fn report_file_name(repo: &RemoteRepo, number: u64) -> String {
    let clean = |text: &str| -> String {
        text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '-' }).collect()
    };
    format!("issue-{}-{}-{number}.md", clean(&repo.owner), clean(&repo.name))
}

/// Writes the report to `<dir>/issue-<owner>-<repo>-<number>.md` (the same issue overwrites its
/// previous report) and returns the path.
pub(crate) fn write_report(dir: &Path, repo: &RemoteRepo, number: u64, text: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let path = dir.join(report_file_name(repo, number));
    std::fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(path)
}

/// Lowercase ASCII `[a-z0-9-]` form of a title: other characters become dashes, runs of dashes
/// collapse, the ends are trimmed and the result is cut to 30 characters.
pub(crate) fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(MAX_SLUG);
    out.trim_end_matches('-').to_owned()
}

/// `issue-<number>-<slug>` (just `issue-<number>` when the title has no ASCII letters or digits),
/// made unique against `existing` names (compared case-insensitively) with `-2`, `-3`...
pub(crate) fn worktree_name(number: u64, title: &str, existing: &[String]) -> String {
    let slug = slug(title);
    let base = if slug.is_empty() { format!("issue-{number}") } else { format!("issue-{number}-{slug}") };
    let taken = |name: &str| existing.iter().any(|known| known.eq_ignore_ascii_case(name));
    if !taken(&base) {
        return base;
    }
    (2u32..)
        .map(|suffix| format!("{base}-{suffix}"))
        .find(|name| !taken(name))
        .unwrap_or_else(|| base.clone())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellKind {
    PowerShell,
    /// Not started by Sich today; the rules are kept so a `cmd` shell would be handled.
    #[cfg_attr(not(test), allow(dead_code))]
    Cmd,
    Posix,
}

/// The shell the daemon starts terminals with: PowerShell on Windows, a POSIX shell elsewhere.
pub(crate) fn host_shell(windows: bool) -> ShellKind {
    if windows { ShellKind::PowerShell } else { ShellKind::Posix }
}

/// `claude "<line>"` for typing into a terminal, or `None` when `line` could not be passed inside
/// double quotes unchanged. Rejected: control characters, double quotes (also the typographic
/// ones PowerShell treats as quotes), backtick, `$`, `%` and `!` (expansion in some shell), and a
/// backslash for POSIX shells. `issue_agent_line` already avoids all of them in the title; a
/// report path can still contain them.
pub(crate) fn claude_command(line: &str, shell: ShellKind) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c, '"' | '`' | '$' | '%' | '!' | '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}')
            || (shell == ShellKind::Posix && c == '\\')
    };
    if line.chars().any(unsafe_char) {
        return None;
    }
    Some(format!("claude \"{line}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> RemoteRepo {
        RemoteRepo::parse("https://github.com/Octo-Org/my.repo.git").unwrap()
    }

    #[test]
    fn report_name_is_stable_and_filesystem_safe() {
        assert_eq!(report_file_name(&repo(), 12), "issue-Octo-Org-my.repo-12.md");
        let odd = RemoteRepo { host: "h".into(), owner: "o w".into(), name: "r/é".into() };
        assert_eq!(report_file_name(&odd, 3), "issue-o-w-r---3.md");
    }

    #[test]
    fn report_is_written_and_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("agent-prompts");
        let path = write_report(&nested, &repo(), 5, "first").unwrap();
        assert_eq!(path, nested.join("issue-Octo-Org-my.repo-5.md"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        write_report(&nested, &repo(), 5, "second").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
    }

    #[test]
    fn report_write_error_names_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let error = write_report(&file.join("sub"), &repo(), 1, "x").unwrap_err();
        assert!(error.contains("file"), "{error}");
    }

    #[test]
    fn slug_rules() {
        assert_eq!(slug("Crash on start-up!"), "crash-on-start-up");
        assert_eq!(slug("  --Hello,   World--  "), "hello-world");
        assert_eq!(slug("a///b___c"), "a-b-c");
        assert_eq!(slug("Привіт, світе"), "");
        assert_eq!(slug("Fix парсер JSON 2"), "fix-json-2");
        assert_eq!(slug(""), "");
        assert!(slug("x").chars().all(|c| c.is_ascii_lowercase()));
    }

    #[test]
    fn slug_is_cut_to_thirty_characters_without_a_trailing_dash() {
        let long = slug("the quick brown fox jumps over the lazy dog again and again");
        assert!(long.len() <= 30, "{long}");
        assert!(!long.ends_with('-'));
        assert_eq!(long, "the-quick-brown-fox-jumps-over");
        // The cut lands on a dash.
        assert_eq!(slug(&format!("{} tail", "a".repeat(29))), "a".repeat(29));
        assert_eq!(slug(&"b".repeat(50)).len(), 30);
    }

    #[test]
    fn worktree_names_get_a_suffix_when_taken() {
        assert_eq!(worktree_name(12, "Crash on start", &[]), "issue-12-crash-on-start");
        let taken = ["issue-12-crash-on-start".to_owned(), "main".to_owned()];
        assert_eq!(worktree_name(12, "Crash on start", &taken), "issue-12-crash-on-start-2");
        let more = ["issue-12-crash-on-start".to_owned(), "ISSUE-12-crash-on-start-2".to_owned()];
        assert_eq!(worktree_name(12, "Crash on start", &more), "issue-12-crash-on-start-3");
        assert_eq!(worktree_name(7, "Привіт", &[]), "issue-7");
        assert_eq!(worktree_name(7, "Привіт", &["issue-7".to_owned()]), "issue-7-2");
        assert_eq!(worktree_name(12, "Other", &taken), "issue-12-other");
    }

    #[test]
    fn claude_command_wraps_a_safe_line_in_double_quotes() {
        let line = "Fix GitHub issue #12 (Crash on start): full report in /data/issue-o-r-12.md. Read it and fix the issue.";
        let expected = format!("claude \"{line}\"");
        for shell in [ShellKind::PowerShell, ShellKind::Cmd, ShellKind::Posix] {
            assert_eq!(claude_command(line, shell).as_deref(), Some(expected.as_str()), "{shell:?}");
        }
        assert_eq!(claude_command(&format!("  {line}\n"), ShellKind::Posix).as_deref(), Some(expected.as_str()));
    }

    #[test]
    fn claude_command_rejects_what_a_shell_would_expand_or_split() {
        for bad in ["a \"b\" c", "a `b`", "cost $HOME", "100% done", "wow!", "a\nb", "a\rb", "a\tb", "\u{201c}q\u{201d}"] {
            for shell in [ShellKind::PowerShell, ShellKind::Cmd, ShellKind::Posix] {
                assert_eq!(claude_command(bad, shell), None, "{bad:?} {shell:?}");
            }
        }
        assert_eq!(claude_command("", ShellKind::Posix), None);
        assert_eq!(claude_command("   ", ShellKind::PowerShell), None);
    }

    #[test]
    fn windows_paths_are_fine_in_powershell_and_cmd_but_not_in_posix_shells() {
        let line = "report in C:\\Users\\me\\agent-prompts\\issue-o-r-1.md. Read it.";
        assert!(claude_command(line, ShellKind::PowerShell).is_some());
        assert!(claude_command(line, ShellKind::Cmd).is_some());
        assert_eq!(claude_command(line, ShellKind::Posix), None);
    }

    #[test]
    fn the_real_agent_line_builds_a_command() {
        let path = Path::new("/home/me/.local/share/sich/agent-prompts/issue-o-r-12.md");
        let line = sich_git::forge::issue_agent_line(12, "Fix \"quotes\" and $vars `x` 100% done!", path);
        let command = claude_command(&line, ShellKind::Posix).expect("the title is sanitized");
        assert!(command.starts_with("claude \"Fix GitHub issue #12"));
        assert!(command.ends_with("fix the issue.\""));
        assert!(!command.contains('\n'));
    }

    #[test]
    fn shell_follows_the_platform() {
        assert_eq!(host_shell(true), ShellKind::PowerShell);
        assert_eq!(host_shell(false), ShellKind::Posix);
    }
}
