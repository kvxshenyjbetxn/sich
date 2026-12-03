//! Platform-aware keyboard shortcuts. On macOS the app shortcuts use Cmd (`modifiers.platform`)
//! and Ctrl combos go to the PTY as control characters; elsewhere Ctrl is the shortcut modifier
//! and the Win/Super key is ignored. Everything takes a `mac: bool` so it is testable on any OS;
//! callers pass `cfg!(target_os = "macos")`.

use gpui_kit::Modifiers;

/// True on macOS builds.
pub const IS_MAC: bool = cfg!(target_os = "macos");

/// The shortcut modifier alone is held: Cmd on mac, Ctrl elsewhere (the other one is not).
pub fn primary(m: &Modifiers, mac: bool) -> bool {
    if mac { m.platform && !m.control } else { m.control && !m.platform }
}

/// Modifier for link clicks/hover and wheel zoom in a terminal: Cmd on mac (Ctrl+click is a
/// right click there), Ctrl elsewhere.
pub fn link_mod(m: &Modifiers, mac: bool) -> bool {
    if mac { m.platform } else { m.control }
}

/// An app-level shortcut chord: the primary modifier without Alt (AltGr is ctrl+alt on Windows).
pub fn app_chord(m: &Modifiers, mac: bool) -> bool {
    primary(m, mac) && !m.alt
}

/// Tab cycling stays on Ctrl on every platform (Cmd+Tab is the macOS app switcher).
pub fn cycle_chord(m: &Modifiers) -> bool {
    m.control && !m.alt && !m.platform
}

/// Clipboard action a terminal key maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKey {
    Copy,
    Paste,
}

/// Maps a keystroke to a clipboard action (None: goes to the PTY). Alt combos (AltGr is
/// ctrl+alt on Windows) are never caught. Plain Ctrl+C copies only with a selection, so
/// without one it stays the interrupt (0x03).
pub fn clipboard_key(key: &str, ctrl: bool, shift: bool, alt: bool, has_selection: bool) -> Option<ClipKey> {
    if alt {
        return None;
    }
    match (key, ctrl, shift) {
        ("v", true, _) => Some(ClipKey::Paste),
        ("c", true, true) => Some(ClipKey::Copy),
        ("c", true, false) if has_selection => Some(ClipKey::Copy),
        ("insert", true, false) => Some(ClipKey::Copy),
        ("insert", false, true) => Some(ClipKey::Paste),
        _ => None,
    }
}

/// Zoom step for a key: `Some(Some(d))` change by d, `Some(None)` reset, `None` not a zoom key.
pub fn zoom_delta(key: &str, shift: bool) -> Option<Option<f32>> {
    match key {
        "=" | "+" | "plus" | "add" => Some(Some(1.0)),
        "-" | "minus" | "subtract" => Some(Some(-1.0)),
        "0" if !shift => Some(None),
        _ => None,
    }
}

/// What the terminal view does with a key press.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TermKey {
    /// Not ours: do not consume, let it bubble.
    Ignore,
    Zoom(Option<f32>),
    Clip(ClipKey),
    /// Encode and send to the PTY.
    Pty,
}

/// Terminal key mapping. mac: Cmd+C/V/zoom are shortcuts, other Cmd combos bubble, Ctrl combos
/// (including Ctrl+C with a selection and Ctrl+V) go to the PTY. Elsewhere: Ctrl shortcuts, and
/// anything with the Win key is ignored.
pub fn terminal_key(key: &str, m: &Modifiers, has_selection: bool, mac: bool) -> TermKey {
    if mac {
        if m.platform {
            if m.control || m.alt {
                return TermKey::Ignore;
            }
            if let Some(d) = zoom_delta(key, m.shift) {
                return TermKey::Zoom(d);
            }
            return match key {
                "c" if has_selection => TermKey::Clip(ClipKey::Copy),
                "v" => TermKey::Clip(ClipKey::Paste),
                _ => TermKey::Ignore,
            };
        }
        // Ctrl+Insert / Shift+Insert stay clipboard keys; Ctrl+C / Ctrl+V are control chars.
        if key == "insert" {
            if let Some(c) = clipboard_key(key, m.control, m.shift, m.alt, has_selection) {
                return TermKey::Clip(c);
            }
        }
        return TermKey::Pty;
    }
    if m.platform {
        return TermKey::Ignore;
    }
    if m.control && !m.alt {
        if let Some(d) = zoom_delta(key, m.shift) {
            return TermKey::Zoom(d);
        }
    }
    match clipboard_key(key, m.control, m.shift, m.alt, has_selection) {
        Some(c) => TermKey::Clip(c),
        None => TermKey::Pty,
    }
}

/// Display label of a shortcut: "⌘⇧T" on mac, "Ctrl+Shift+T" elsewhere. `key` is the plain key
/// name ("T", "Enter", ","); on mac Enter is shown as the return glyph.
pub fn label(mac: bool, shift: bool, key: &str) -> String {
    if mac {
        let key = if key == "Enter" { "↩" } else { key };
        format!("⌘{}{key}", if shift { "⇧" } else { "" })
    } else {
        format!("Ctrl+{}{key}", if shift { "Shift+" } else { "" })
    }
}

/// Rewrites the "Ctrl+Enter" hint baked into translated strings for the platform.
pub fn localize_hint(text: &str, mac: bool) -> String {
    if mac { text.replace("Ctrl+Enter", &label(true, false, "Enter")) } else { text.to_owned() }
}

/// [`localize_hint`] for the current platform.
pub fn hint(text: &str) -> String {
    localize_hint(text, IS_MAC)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ClipKey::{Copy, Paste};

    #[test]
    fn link_modifier_is_cmd_on_mac_and_ctrl_elsewhere() {
        assert!(link_mod(&cmd(), true));
        assert!(!link_mod(&ctrl(), true));
        assert!(link_mod(&ctrl(), false));
        assert!(!link_mod(&cmd(), false));
        assert!(!link_mod(&Modifiers::default(), true));
        assert!(!link_mod(&Modifiers::default(), false));
    }

    fn ctrl() -> Modifiers {
        Modifiers { control: true, ..Default::default() }
    }
    fn cmd() -> Modifiers {
        Modifiers { platform: true, ..Default::default() }
    }

    #[test]
    fn primary_is_cmd_on_mac_and_ctrl_elsewhere() {
        assert!(primary(&cmd(), true));
        assert!(!primary(&ctrl(), true));
        assert!(primary(&ctrl(), false));
        assert!(!primary(&cmd(), false));
        let both = Modifiers { control: true, platform: true, ..Default::default() };
        assert!(!primary(&both, true) && !primary(&both, false));
        assert!(!primary(&Modifiers::default(), true));
    }

    #[test]
    fn app_chord_rejects_alt() {
        let altgr = Modifiers { control: true, alt: true, ..Default::default() };
        assert!(!app_chord(&altgr, false));
        assert!(app_chord(&ctrl(), false));
        assert!(!app_chord(&ctrl(), true));
        assert!(app_chord(&cmd(), true));
        assert!(!app_chord(&Modifiers { platform: true, alt: true, ..Default::default() }, true));
    }

    #[test]
    fn cycle_is_ctrl_everywhere() {
        assert!(cycle_chord(&ctrl()));
        assert!(!cycle_chord(&cmd()));
        assert!(!cycle_chord(&Modifiers { control: true, alt: true, ..Default::default() }));
        assert!(!cycle_chord(&Modifiers { control: true, platform: true, ..Default::default() }));
    }

    #[test]
    fn clipboard_keys() {
        assert_eq!(clipboard_key("v", true, false, false, false), Some(Paste));
        assert_eq!(clipboard_key("c", true, false, false, true), Some(Copy));
        assert_eq!(clipboard_key("c", true, false, false, false), None);
        assert_eq!(clipboard_key("c", true, true, false, false), Some(Copy));
        assert_eq!(clipboard_key("v", true, false, true, false), None);
        assert_eq!(clipboard_key("insert", false, true, false, false), Some(Paste));
        assert_eq!(clipboard_key("insert", true, false, false, false), Some(Copy));
    }

    #[test]
    fn mac_cmd_c_copies_only_with_selection_and_never_hits_the_pty() {
        assert_eq!(terminal_key("c", &cmd(), true, true), TermKey::Clip(Copy));
        assert_eq!(terminal_key("c", &cmd(), false, true), TermKey::Ignore);
    }

    #[test]
    fn mac_cmd_v_pastes() {
        assert_eq!(terminal_key("v", &cmd(), false, true), TermKey::Clip(Paste));
    }

    #[test]
    fn mac_cmd_zoom() {
        assert_eq!(terminal_key("=", &cmd(), false, true), TermKey::Zoom(Some(1.0)));
        let shifted = Modifiers { platform: true, shift: true, ..Default::default() };
        assert_eq!(terminal_key("+", &shifted, false, true), TermKey::Zoom(Some(1.0)));
        assert_eq!(terminal_key("-", &cmd(), false, true), TermKey::Zoom(Some(-1.0)));
        assert_eq!(terminal_key("0", &cmd(), false, true), TermKey::Zoom(None));
        assert_eq!(terminal_key("0", &shifted, false, true), TermKey::Ignore);
    }

    #[test]
    fn mac_other_cmd_combos_bubble() {
        for k in ["t", "g", ",", "tab", "q", "h", "w"] {
            assert_eq!(terminal_key(k, &cmd(), true, true), TermKey::Ignore, "{k}");
        }
        let cmd_alt = Modifiers { platform: true, alt: true, ..Default::default() };
        assert_eq!(terminal_key("v", &cmd_alt, false, true), TermKey::Ignore);
    }

    #[test]
    fn mac_ctrl_combos_go_to_the_pty() {
        assert_eq!(terminal_key("c", &ctrl(), true, true), TermKey::Pty);
        assert_eq!(terminal_key("c", &ctrl(), false, true), TermKey::Pty);
        assert_eq!(terminal_key("v", &ctrl(), false, true), TermKey::Pty);
        assert_eq!(terminal_key("=", &ctrl(), false, true), TermKey::Pty);
        let ctrl_shift = Modifiers { control: true, shift: true, ..Default::default() };
        assert_eq!(terminal_key("c", &ctrl_shift, true, true), TermKey::Pty);
        assert_eq!(terminal_key("t", &ctrl_shift, false, true), TermKey::Pty);
    }

    #[test]
    fn mac_insert_keys_match_other_platforms() {
        assert_eq!(terminal_key("insert", &ctrl(), false, true), TermKey::Clip(Copy));
        let shift = Modifiers { shift: true, ..Default::default() };
        assert_eq!(terminal_key("insert", &shift, false, true), TermKey::Clip(Paste));
    }

    #[test]
    fn windows_mapping_is_unchanged() {
        assert_eq!(terminal_key("v", &ctrl(), false, false), TermKey::Clip(Paste));
        assert_eq!(terminal_key("c", &ctrl(), true, false), TermKey::Clip(Copy));
        assert_eq!(terminal_key("c", &ctrl(), false, false), TermKey::Pty);
        let ctrl_shift = Modifiers { control: true, shift: true, ..Default::default() };
        assert_eq!(terminal_key("c", &ctrl_shift, false, false), TermKey::Clip(Copy));
        assert_eq!(terminal_key("=", &ctrl(), false, false), TermKey::Zoom(Some(1.0)));
        assert_eq!(terminal_key("0", &ctrl(), false, false), TermKey::Zoom(None));
        assert_eq!(terminal_key("a", &ctrl(), false, false), TermKey::Pty);
    }

    #[test]
    fn windows_ignores_the_win_key() {
        assert_eq!(terminal_key("c", &cmd(), true, false), TermKey::Ignore);
        assert_eq!(terminal_key("v", &cmd(), false, false), TermKey::Ignore);
        let win_ctrl = Modifiers { platform: true, control: true, ..Default::default() };
        assert_eq!(terminal_key("v", &win_ctrl, false, false), TermKey::Ignore);
    }

    #[test]
    fn altgr_is_never_caught() {
        let altgr = Modifiers { control: true, alt: true, ..Default::default() };
        for k in ["v", "c", "=", "0", "-"] {
            assert_eq!(terminal_key(k, &altgr, true, false), TermKey::Pty, "{k}");
        }
    }

    #[test]
    fn labels() {
        assert_eq!(label(true, true, "T"), "⌘⇧T");
        assert_eq!(label(true, false, ","), "⌘,");
        assert_eq!(label(true, false, "Enter"), "⌘↩");
        assert_eq!(label(false, true, "T"), "Ctrl+Shift+T");
        assert_eq!(label(false, false, "Enter"), "Ctrl+Enter");
    }

    #[test]
    fn hint_substitution() {
        assert_eq!(localize_hint("Commit message (Ctrl+Enter)", false), "Commit message (Ctrl+Enter)");
        assert_eq!(localize_hint("Commit message (Ctrl+Enter)", true), "Commit message (⌘↩)");
        assert_eq!(localize_hint("no hint", true), "no hint");
    }
}
