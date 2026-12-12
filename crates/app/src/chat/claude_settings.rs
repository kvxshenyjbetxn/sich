//! Read-only view of the user's Claude Code settings (`<claude dir>/settings.json`, a documented
//! file): only the saved default model and effort level. Never written; fails soft.

use std::path::Path;
use std::time::SystemTime;

/// The two top-level string keys of `settings.json` the chat toolbar shows as a fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClaudeDefaults {
    /// `model`: an alias ("opus", "sonnet[1m]") or a full model id.
    pub model: Option<String>,
    /// `effortLevel`.
    pub effort_level: Option<String>,
}

/// Reads `<claude_dir>/settings.json`. Missing file, bad JSON or wrong types give `None` fields.
pub(crate) fn read_defaults(claude_dir: &Path) -> ClaudeDefaults {
    let Ok(text) = std::fs::read_to_string(claude_dir.join("settings.json")) else {
        return ClaudeDefaults::default();
    };
    parse_defaults(&text)
}

fn parse_defaults(text: &str) -> ClaudeDefaults {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) else {
        return ClaudeDefaults::default();
    };
    let get = |key: &str| {
        map.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(String::from)
    };
    ClaudeDefaults { model: get("model"), effort_level: get("effortLevel") }
}

/// Re-reads the settings file only when its modification time or size changed.
#[derive(Debug, Default)]
pub(crate) struct DefaultsCache {
    primed: bool,
    stamp: Option<(SystemTime, u64)>,
}

impl DefaultsCache {
    /// The defaults when they may have changed since the last call (always on the first call),
    /// else `None`. Blocking IO: call it off the UI thread.
    pub fn refresh(&mut self, claude_dir: &Path) -> Option<ClaudeDefaults> {
        let stamp = std::fs::metadata(claude_dir.join("settings.json"))
            .ok()
            .and_then(|m| m.modified().ok().map(|t| (t, m.len())));
        if self.primed && stamp == self.stamp {
            return None;
        }
        self.primed = true;
        self.stamp = stamp;
        Some(read_defaults(claude_dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        std::fs::write(dir.join("settings.json"), text).unwrap();
    }

    #[test]
    fn reads_model_and_effort() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), r#"{"model":" opus[1m] ","effortLevel":"high","hooks":{"x":1}}"#);
        let d = read_defaults(dir.path());
        assert_eq!(d.model.as_deref(), Some("opus[1m]"));
        assert_eq!(d.effort_level.as_deref(), Some("high"));
    }

    #[test]
    fn missing_file_bad_json_and_wrong_types_fail_soft() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_defaults(dir.path()), ClaudeDefaults::default());
        assert_eq!(read_defaults(&dir.path().join("nope")), ClaudeDefaults::default());
        write(dir.path(), "{ not json");
        assert_eq!(read_defaults(dir.path()), ClaudeDefaults::default());
        write(dir.path(), r#"[1,2]"#);
        assert_eq!(read_defaults(dir.path()), ClaudeDefaults::default());
        write(dir.path(), r#"{"model":5,"effortLevel":{"a":1}}"#);
        assert_eq!(read_defaults(dir.path()), ClaudeDefaults::default());
        write(dir.path(), r#"{"model":"  ","effortLevel":""}"#);
        assert_eq!(read_defaults(dir.path()), ClaudeDefaults::default());
    }

    #[test]
    fn nested_keys_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), r#"{"env":{"model":"opus"},"other":{"effortLevel":"max"}}"#);
        assert_eq!(read_defaults(dir.path()), ClaudeDefaults::default());
    }

    #[test]
    fn cache_rereads_only_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = DefaultsCache::default();
        // First call always reports, even without a file.
        assert_eq!(cache.refresh(dir.path()), Some(ClaudeDefaults::default()));
        assert_eq!(cache.refresh(dir.path()), None);
        write(dir.path(), r#"{"model":"sonnet"}"#);
        let d = cache.refresh(dir.path()).expect("file appeared");
        assert_eq!(d.model.as_deref(), Some("sonnet"));
        assert_eq!(cache.refresh(dir.path()), None);
        // A different length is a change even if the mtime granularity is coarse.
        write(dir.path(), r#"{"model":"opus","effortLevel":"low"}"#);
        let d = cache.refresh(dir.path()).expect("file changed");
        assert_eq!(d.effort_level.as_deref(), Some("low"));
        std::fs::remove_file(dir.path().join("settings.json")).unwrap();
        assert_eq!(cache.refresh(dir.path()), Some(ClaudeDefaults::default()));
    }
}
