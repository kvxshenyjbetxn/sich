//! Native macOS application menu (Sich > Hide / Quit). Other platforms have no such menu, so
//! `init`/`install` are no-ops there. Quit goes through `UiEvent::Quit`, so the busy-agents
//! confirmation applies exactly as for the tray's Quit.

#[cfg(test)]
use crate::i18n::Tr;
use crate::i18n::Language;
#[cfg(any(test, target_os = "macos"))]
use crate::i18n::tr;

/// Entries of the application menu in order: `Some((label, shortcut))`, `None` is a separator.
/// Pure so the structure can be tested on any platform.
#[cfg(test)]
pub fn app_menu_layout(lang: Language) -> Vec<Option<(&'static str, &'static str)>> {
    vec![Some((tr(lang, Tr::MenuHide), "cmd-h")), None, Some((tr(lang, Tr::Quit), "cmd-q"))]
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use crate::i18n::Tr;
    use crate::tray::UiEvent;
    use futures::channel::mpsc::UnboundedSender;
    use gpui_kit::{App, KeyBinding, Menu, MenuItem, actions};

    actions!(sich_menu, [HideSich, QuitSich]);

    /// Registers the actions and key bindings. Call once at startup.
    pub fn init(tx: UnboundedSender<UiEvent>, cx: &mut App) {
        cx.on_action(|_: &HideSich, cx| cx.hide());
        cx.on_action(move |_: &QuitSich, _| {
            let _ = tx.unbounded_send(UiEvent::Quit);
        });
        cx.bind_keys([KeyBinding::new("cmd-h", HideSich, None), KeyBinding::new("cmd-q", QuitSich, None)]);
    }

    /// (Re)builds the menu bar in `lang`.
    pub fn install(lang: Language, cx: &mut App) {
        let items = vec![
            MenuItem::action(tr(lang, Tr::MenuHide), HideSich),
            MenuItem::separator(),
            MenuItem::action(tr(lang, Tr::Quit), QuitSich),
        ];
        cx.set_menus(vec![Menu { name: "Sich".into(), items, disabled: false }]);
    }
}

#[cfg(target_os = "macos")]
pub use imp::{init, install};

#[cfg(not(target_os = "macos"))]
pub fn init(_tx: futures::channel::mpsc::UnboundedSender<crate::tray::UiEvent>, _cx: &mut gpui_kit::App) {}

#[cfg(not(target_os = "macos"))]
pub fn install(_lang: Language, _cx: &mut gpui_kit::App) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_has_hide_and_quit_with_shortcuts_in_every_language() {
        for lang in Language::ALL {
            let layout = app_menu_layout(lang);
            assert_eq!(layout.len(), 3);
            assert_eq!(layout[1], None);
            let (hide, hide_key) = layout[0].unwrap();
            let (quit, quit_key) = layout[2].unwrap();
            assert!(!hide.is_empty() && !quit.is_empty());
            assert_eq!((hide_key, quit_key), ("cmd-h", "cmd-q"));
            assert_ne!(hide, quit);
        }
    }
}
