//! Dialogs for project groups: create, rename (a name input) and delete (a confirmation).

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::{
    App, AppContext as _, Entity, Focusable as _, ParentElement as _, Styled as _, Window, div, px,
};
use sich_proto::GroupId;

use crate::app_view::AppView;
use crate::groups::{
    GroupNameError, GroupPlanError, create_name, delete_plan, group_label, has_subgroups, move_plan, path_label,
    rename_plan,
};
use crate::i18n::{self, Tr, tr};
use crate::settings;
use crate::worktree_dialogs::open_confirm;

/// Normalized group name from raw input; `None` when empty after trimming.
pub fn clean_group_name(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// What the name dialog does with a non-empty name: apply it, or refuse with a reason.
type OnName = Rc<dyn Fn(String, &mut App) -> Result<(), GroupPlanError>>;

/// Inline error text for a refused name; `None` = refuse silently (empty name, stale target).
pub fn plan_error_text(err: GroupPlanError) -> Option<Tr> {
    match err {
        GroupPlanError::Name(GroupNameError::HasSeparator) => Some(Tr::GroupNameNoSlash),
        GroupPlanError::Taken => Some(Tr::GroupNameTaken),
        GroupPlanError::Name(GroupNameError::Empty)
        | GroupPlanError::UnknownGroup
        | GroupPlanError::InvalidTarget => None,
    }
}

fn open_name_dialog(
    window: &mut Window,
    cx: &mut App,
    title: Tr,
    initial: Option<String>,
    ok: Tr,
    on_name: OnName,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let input = cx.new(|cx| {
        let mut s = InputState::new(window, cx);
        if let Some(v) = &initial {
            s.set_value(v.clone(), window, cx);
        }
        s
    });
    let done = Rc::new(Cell::new(false));
    let error: Rc<Cell<Option<Tr>>> = Rc::new(Cell::new(None));
    // Returns true when the dialog may close.
    let submit: Rc<dyn Fn(&mut Window, &mut App) -> bool> = {
        let (input, done, error) = (input.clone(), done.clone(), error.clone());
        Rc::new(move |window: &mut Window, cx: &mut App| {
            if done.get() {
                return true;
            }
            let Some(name) = clean_group_name(input.read(cx).value().as_ref()) else {
                return false;
            };
            match on_name(name, cx) {
                Ok(()) => {
                    done.set(true);
                    true
                }
                Err(e) => {
                    error.set(plan_error_text(e));
                    window.refresh();
                    false
                }
            }
        })
    };
    {
        let (submit, error) = (submit.clone(), error.clone());
        window
            .subscribe(&input, cx, move |_, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    if submit(window, cx) {
                        window.close_dialog(cx);
                    }
                }
                InputEvent::Change => {
                    if error.take().is_some() {
                        window.refresh();
                    }
                }
                _ => {}
            })
            .detach();
    }
    let focus_first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        let lang = settings::language(cx);
        if focus_first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        let mut body = v_flex().gap_1().child(
            div().text_sm().text_color(cx.theme().muted_foreground).child(tr(lang, Tr::GroupName)),
        )
        .child(Input::new(&input));
        if let Some(e) = error.get() {
            body = body.child(div().text_sm().text_color(cx.theme().danger).child(tr(lang, e)));
        }
        let ok_btn = {
            let submit = submit.clone();
            Button::new("group-ok").primary().label(tr(lang, ok)).on_click(move |_, window, cx| {
                if submit(window, cx) {
                    window.close_dialog(cx);
                }
            })
        };
        let footer = DialogFooter::new()
            .child(
                Button::new("group-cancel")
                    .label(tr(lang, Tr::Cancel))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(ok_btn);
        let submit = submit.clone();
        dialog
            .title(tr(lang, title))
            .w(px(440.))
            .on_ok(move |_, window, cx| submit(window, cx))
            .child(body)
            .footer(footer)
    });
}

pub fn open_create_group(app: Entity<AppView>, window: &mut Window, cx: &mut App) {
    open_name_dialog(
        window,
        cx,
        Tr::NewGroup,
        None,
        Tr::Create,
        Rc::new(move |name, cx| {
            let full = create_name(&app.read(cx).groups, None, &name)?;
            app.read(cx).client.create_group(full);
            Ok(())
        }),
    );
}

/// Creates a subgroup of `parent`; the parent is expanded so the new group is visible.
pub fn open_create_subgroup(app: Entity<AppView>, parent: GroupId, window: &mut Window, cx: &mut App) {
    open_name_dialog(
        window,
        cx,
        Tr::NewSubgroup,
        None,
        Tr::Create,
        Rc::new(move |name, cx| {
            let full = create_name(&app.read(cx).groups, Some(parent), &name)?;
            app.update(cx, |this, cx| {
                this.client.create_group(full);
                if this.collapsed_groups.remove(&parent) {
                    cx.notify();
                }
            });
            Ok(())
        }),
    );
}

/// Sends the renames of a plan (parent first, so the daemon applies them in that order).
fn apply_plan(app: &Entity<AppView>, plan: Vec<(GroupId, String)>, cx: &mut App) {
    let this = app.read(cx);
    for (id, name) in plan {
        this.client.rename_group(id, name);
    }
}

pub fn open_rename_group(app: Entity<AppView>, id: GroupId, window: &mut Window, cx: &mut App) {
    let Some(current) = group_label(&app.read(cx).groups, id) else {
        return;
    };
    open_name_dialog(
        window,
        cx,
        Tr::RenameGroup,
        Some(current),
        Tr::Rename,
        Rc::new(move |name, cx| {
            let plan = rename_plan(&app.read(cx).groups, id, &name)?;
            apply_plan(&app, plan, cx);
            Ok(())
        }),
    );
}

/// Moves a group (with its subgroups) under `target` or to the top level. A name collision or an
/// outdated target does nothing.
pub fn move_group(app: &Entity<AppView>, id: GroupId, target: Option<GroupId>, cx: &mut App) {
    if let Ok(plan) = move_plan(&app.read(cx).groups, id, target) {
        apply_plan(app, plan, cx);
    }
}

pub fn open_delete_group(app: Entity<AppView>, id: GroupId, window: &mut Window, cx: &mut App) {
    let lang = settings::language(cx);
    let (name, nested) = {
        let groups = &app.read(cx).groups;
        let Some(g) = groups.iter().find(|g| g.id == id) else {
            return;
        };
        (path_label(&g.name), has_subgroups(groups, id))
    };
    let text = if nested { i18n::delete_group_nested_text(lang, &name) } else { i18n::delete_group_text(lang, &name) };
    open_confirm(
        window,
        cx,
        tr(lang, Tr::DeleteGroup).to_string(),
        text,
        None,
        tr(lang, Tr::Remove),
        true,
        Rc::new(move |_, cx| {
            let this = app.read(cx);
            for gid in delete_plan(&this.groups, id) {
                this.client.remove_group(gid);
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_name_is_trimmed_and_non_empty() {
        assert_eq!(clean_group_name("  game "), Some("game".into()));
        assert_eq!(clean_group_name("a b"), Some("a b".into()));
        assert_eq!(clean_group_name(""), None);
        assert_eq!(clean_group_name(" \t "), None);
    }

    #[test]
    fn plan_errors_map_to_inline_texts() {
        assert_eq!(plan_error_text(GroupPlanError::Name(GroupNameError::HasSeparator)), Some(Tr::GroupNameNoSlash));
        assert_eq!(plan_error_text(GroupPlanError::Taken), Some(Tr::GroupNameTaken));
        assert_eq!(plan_error_text(GroupPlanError::Name(GroupNameError::Empty)), None);
        assert_eq!(plan_error_text(GroupPlanError::UnknownGroup), None);
        assert_eq!(plan_error_text(GroupPlanError::InvalidTarget), None);
    }
}
