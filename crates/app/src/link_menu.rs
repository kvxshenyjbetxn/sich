//! File and directory actions shared by terminal and chat links.
use crate::path_links::{self, PathKind};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{
    App, ClipboardItem, Context, DismissEvent, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Pixels, Point, Styled, Subscription, Window, anchored, deferred,
    div, px,
};
use std::path::PathBuf;

pub struct LinkMenu {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

impl LinkMenu {
    pub fn open<T: 'static>(
        path: PathBuf,
        kind: PathKind,
        position: Point<Pixels>,
        focus: FocusHandle,
        open: impl Fn(PathBuf, &mut Window, &mut App) + 'static,
        clear: impl Fn(&mut T) + 'static,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        use crate::i18n::Tr;
        let lang = crate::settings::language(cx);
        let can_edit = kind == PathKind::File && path_links::editor_can_open(&path);
        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
            let tr = |key| crate::i18n::tr(lang, key);
            match kind {
                PathKind::File => {
                    if can_edit {
                        let p = path.clone();
                        menu = menu.item(PopupMenuItem::new(tr(Tr::OpenInSich)).on_click(
                            move |_, window, cx| {
                                open(p.clone(), window, cx);
                            },
                        ));
                    }
                    let p = path.clone();
                    menu = menu.item(PopupMenuItem::new(tr(Tr::OpenWithDefaultApp)).on_click(
                        move |_, _, _| {
                            crate::os::open_default(&p);
                        },
                    ));
                    let p = path.clone();
                    menu = menu.item(PopupMenuItem::new(tr(Tr::ShowInExplorer)).on_click(
                        move |_, _, _| {
                            crate::os::reveal_in_file_manager(&p);
                        },
                    ));
                }
                PathKind::Dir => {
                    let p = path.clone();
                    menu = menu.item(PopupMenuItem::new(tr(Tr::OpenInExplorer)).on_click(
                        move |_, _, _| {
                            crate::os::open_in_explorer(&p);
                        },
                    ));
                }
            }
            let text = path.display().to_string();
            menu.separator().item(
                PopupMenuItem::new(tr(Tr::CopyPath)).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }),
            )
        });
        window.focus(&menu.focus_handle(cx), cx);
        let dismiss = cx.subscribe_in(
            &menu,
            window,
            move |this, menu, _: &DismissEvent, window, cx| {
                clear(this);
                // Give focus back unless an action already moved it elsewhere.
                if menu.focus_handle(cx).contains_focused(window, cx)
                    || window.focused(cx).is_none()
                {
                    window.focus(&focus, cx);
                }
                cx.notify();
            },
        );
        Self {
            menu,
            position,
            _dismiss: dismiss,
        }
    }
    pub fn overlay(&self, window: &Window) -> impl IntoElement + use<> {
        deferred(
            anchored().child(
                div()
                    .w(window.bounds().size.width)
                    .h(window.bounds().size.height)
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .child(
                        anchored()
                            .position(self.position)
                            .snap_to_window_with_margin(px(8.))
                            .child(self.menu.clone()),
                    ),
            ),
        )
        .with_priority(gpui_kit::base::POPUP_PRIORITY)
    }
}
