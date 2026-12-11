//! Finds the transcript file of a Claude Code session.

use std::path::{Path, PathBuf};

/// The Claude config dir (`CLAUDE_CONFIG_DIR` or `~/.claude`).
pub(crate) fn claude_dir() -> Option<PathBuf> {
    sich_hooks::claude_install::default_claude_config_dir()
}

fn safe_session_id(id: &str) -> bool {
    !id.is_empty() && !id.contains("..") && !id.contains(['/', '\\', ':', '\0'])
}

/// `hint` when it exists, else `<claude_dir>/projects/*/<session_id>.jsonl`.
pub(crate) fn transcript_path(hint: Option<&Path>, session_id: Option<&str>, claude_dir: &Path) -> Option<PathBuf> {
    if let Some(hint) = hint.filter(|h| h.is_file()) {
        return Some(hint.to_path_buf());
    }
    let id = session_id.map(str::trim).filter(|id| safe_session_id(id))?;
    let file = format!("{id}.jsonl");
    std::fs::read_dir(claude_dir.join("projects"))
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(&file))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("projects/p1")).unwrap();
        std::fs::create_dir_all(dir.path().join("projects/p2")).unwrap();
        dir
    }

    #[test]
    fn hint_wins_when_it_exists() {
        let dir = setup();
        let hint = dir.path().join("hint.jsonl");
        std::fs::write(&hint, "").unwrap();
        std::fs::write(dir.path().join("projects/p1/abc.jsonl"), "").unwrap();
        assert_eq!(transcript_path(Some(&hint), Some("abc"), dir.path()), Some(hint));
    }

    #[test]
    fn missing_hint_falls_back_to_session_lookup() {
        let dir = setup();
        let want = dir.path().join("projects/p2/abc.jsonl");
        std::fs::write(&want, "").unwrap();
        let hint = dir.path().join("gone.jsonl");
        assert_eq!(transcript_path(Some(&hint), Some("abc"), dir.path()), Some(want.clone()));
        assert_eq!(transcript_path(None, Some("abc"), dir.path()), Some(want));
        assert_eq!(transcript_path(None, Some("nope"), dir.path()), None);
        assert_eq!(transcript_path(None, None, dir.path()), None);
    }

    #[test]
    fn malicious_session_ids_are_rejected() {
        let dir = setup();
        std::fs::write(dir.path().join("secret.jsonl"), "").unwrap();
        for id in ["../../secret", "..", "a/b", "a\\b", "", "  ", "c:x", "x\0y"] {
            assert_eq!(transcript_path(None, Some(id), dir.path()), None, "{id:?}");
        }
    }

    #[test]
    fn no_projects_dir_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(transcript_path(None, Some("abc"), dir.path()), None);
    }
}
