//! Per-platform monospace font choices.

/// Terminal font candidates in order of preference.
#[cfg(windows)]
pub const TERMINAL_CANDIDATES: &[&str] = &["Cascadia Mono", "Consolas"];
#[cfg(target_os = "macos")]
pub const TERMINAL_CANDIDATES: &[&str] = &["SF Mono", "Menlo", "Monaco"];
#[cfg(not(any(windows, target_os = "macos")))]
pub const TERMINAL_CANDIDATES: &[&str] = &["DejaVu Sans Mono", "Liberation Mono", "monospace"];

/// Monospace family for fixed UI text (logs, diffs, branch names); always present on the OS.
pub const UI_MONO: &str = if cfg!(windows) {
    "Cascadia Mono"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "DejaVu Sans Mono"
};

/// The first candidate that is installed; the last candidate when none is.
pub fn pick_installed<'a>(candidates: &[&'a str], installed: &[String]) -> &'a str {
    candidates
        .iter()
        .copied()
        .find(|c| installed.iter().any(|n| n == c))
        .or_else(|| candidates.last().copied())
        .unwrap_or(UI_MONO)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn picks_first_installed_candidate() {
        let c = ["A", "B", "C"];
        assert_eq!(pick_installed(&c, &names(&["C", "B"])), "B");
        assert_eq!(pick_installed(&c, &names(&["A", "B"])), "A");
    }

    #[test]
    fn falls_back_to_last_candidate_when_none_installed() {
        assert_eq!(pick_installed(&["A", "B"], &names(&["X"])), "B");
        assert_eq!(pick_installed(&["A", "B"], &[]), "B");
    }

    #[test]
    fn empty_candidates_use_the_ui_font() {
        assert_eq!(pick_installed(&[], &names(&["X"])), UI_MONO);
    }

    #[test]
    fn platform_lists_are_not_empty() {
        assert!(!TERMINAL_CANDIDATES.is_empty());
        assert!(!UI_MONO.is_empty());
    }
}
