//! Keymap keystrokes as GPUI keystrokes, and as the labels shown for them.
//!
//! The keymap (`archipel-app`) has one primary modifier, written `ctrl`. On
//! macOS it is Command, as in every Mac app, except where macOS keeps
//! Command for itself ([`keeps_control`]): those stay on Control there.
//!
//! Every shortcut shown in the UI comes from [`label_for`] (a keymap
//! action, rebindable) or [`fixed_label`] (a key a view handles itself), so
//! it matches the key that works, on every OS.

use std::rc::Rc;

use archipel_app::keymap::{Keymap, Keystroke};
use gpui_kit::component::input as i;
use gpui_kit::{Action, App, KeyBinding, KeyBindingContextPredicate};

/// The GPUI form of `stroke` on this OS.
pub fn gpui_keystroke(stroke: &Keystroke) -> String {
    for_os(stroke, MAC)
}

/// How `stroke` is shown on this OS: `Ctrl+Shift+P`, or `⇧⌘P` on macOS.
pub fn label(stroke: &Keystroke) -> String {
    label_on(stroke, MAC)
}

/// The label of the key bound to action `id` (the first one when several
/// are), or `None` when the user's keymap unbound it.
pub fn label_for(keymap: &Keymap, id: &str) -> Option<String> {
    keymap.keys_for(id).first().map(|k| label(k))
}

/// The label of a key a view handles itself rather than through the
/// keymap, written as in the keymap (`ctrl-enter`).
pub fn fixed_label(text: &str) -> String {
    Keystroke::parse(text).map_or_else(|_| text.to_owned(), |k| label(&k))
}

const MAC: bool = cfg!(target_os = "macos");

/// Whether `stroke` keeps Control on macOS rather than becoming Command,
/// as macOS keeps the Command form for itself: Cmd+Tab switches
/// applications, Cmd+H and Cmd+Option+H hide this app and the others
/// (the application menu, see `menu`).
fn keeps_control(stroke: &Keystroke) -> bool {
    stroke.key == "tab" || stroke.key == "h" && !stroke.shift
}

fn for_os(stroke: &Keystroke, mac: bool) -> String {
    let text = stroke.to_string();
    match text.strip_prefix("ctrl-") {
        Some(rest) if mac && !keeps_control(stroke) => format!("cmd-{rest}"),
        _ => text,
    }
}

fn label_on(stroke: &Keystroke, mac: bool) -> String {
    let key = key_name(&stroke.key);
    if mac {
        // In the macOS order: Control, Option, Shift, Command.
        let command = stroke.ctrl && !keeps_control(stroke);
        let mut out = String::new();
        for (on, glyph) in [
            (stroke.ctrl && !command, '⌃'),
            (stroke.alt, '⌥'),
            (stroke.shift, '⇧'),
            (command, '⌘'),
        ] {
            if on {
                out.push(glyph);
            }
        }
        out + &key
    } else {
        let mut parts = Vec::new();
        for (on, name) in [
            (stroke.ctrl, "Ctrl"),
            (stroke.alt, "Alt"),
            (stroke.shift, "Shift"),
        ] {
            if on {
                parts.push(name.to_owned());
            }
        }
        parts.push(key);
        parts.join("+")
    }
}

/// A key as written on the keyboard: `P`, `Enter`, `F5`, `Esc`.
fn key_name(key: &str) -> String {
    match key {
        "escape" => "Esc".to_owned(),
        "pageup" => "Page Up".to_owned(),
        "pagedown" => "Page Down".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        _ => {
            let mut chars = key.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

/// Whether a shortcut (in its GPUI form, [`gpui_keystroke`]) goes to the
/// focused integrated terminal rather than to the app: shells need Ctrl +
/// a letter (Ctrl+K, Ctrl+Z…), Alt + anything and keys without a modifier.
/// Command keys (macOS), Ctrl+Shift keys and Ctrl + other keys
/// (`` Ctrl+` ``, Ctrl+Tab) stay the app's.
pub fn goes_to_terminal(gpui_stroke: &str) -> bool {
    let (mut ctrl, mut alt, mut shift, mut other) = (false, false, false, false);
    let mut rest = gpui_stroke;
    while let Some((modifier, tail)) = rest.split_once('-').filter(|(_, t)| !t.is_empty()) {
        match modifier {
            "ctrl" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            _ => other = true,
        }
        rest = tail;
    }
    let key = rest;
    if other {
        return false;
    }
    if ctrl {
        let c0 = key.len() == 1
            && key
                .chars()
                .all(|c| c.is_ascii_alphabetic() || "[]\\/@^_".contains(c));
        return !shift && (c0 || key == "space");
    }
    alt || !shift
}

/// An editing key of the text fields that an app shortcut may also be on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEdit {
    Undo,
    Redo,
    SelectAll,
    Copy,
    Cut,
    Paste,
}

/// The text field's own use of a shortcut (in its GPUI form,
/// [`gpui_keystroke`]), which it keeps over the app's while it has the
/// keyboard: Ctrl+Z undoes the typing there, not the last operation.
pub fn text_edit(gpui_stroke: &str) -> Option<TextEdit> {
    let key = gpui_stroke
        .strip_prefix("ctrl-")
        .or_else(|| gpui_stroke.strip_prefix("cmd-"))?;
    Some(match key {
        "z" => TextEdit::Undo,
        "shift-z" | "y" => TextEdit::Redo,
        "a" => TextEdit::SelectAll,
        "c" => TextEdit::Copy,
        "x" => TextEdit::Cut,
        "v" => TextEdit::Paste,
        _ => return None,
    })
}

/// Bindings giving the focused text field back its editing keys `edits`
/// (GPUI keystrokes, [`text_edit`]): in its context, they outrank the
/// app's context-free bindings of the same keys when bound after them.
pub fn text_field_bindings(edits: &[(String, TextEdit)], cx: &App) -> Vec<KeyBinding> {
    let input = KeyBindingContextPredicate::parse("Input").ok().map(Rc::new);
    edits
        .iter()
        .filter_map(|(stroke, edit)| {
            let action: Box<dyn Action> = match edit {
                TextEdit::Undo => Box::new(i::Undo),
                TextEdit::Redo => Box::new(i::Redo),
                TextEdit::SelectAll => Box::new(i::SelectAll),
                TextEdit::Copy => Box::new(i::Copy),
                TextEdit::Cut => Box::new(i::Cut),
                TextEdit::Paste => Box::new(i::Paste),
            };
            KeyBinding::load(stroke, action, input.clone(), false, None, cx).ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_keys_go_to_the_terminal() {
        for k in [
            "ctrl-k",
            "ctrl-z",
            "ctrl-h",
            "ctrl-[",
            "alt-b",
            "alt-shift-f",
            "f5",
            "ctrl-space",
        ] {
            assert!(goes_to_terminal(k), "{k}");
        }
        for k in [
            "ctrl-shift-p",
            "ctrl-`",
            "ctrl-'",
            "ctrl-tab",
            "ctrl-enter",
            "cmd-k",
            "ctrl-f6",
            "shift-f5",
        ] {
            assert!(!goes_to_terminal(k), "{k}");
        }
    }

    #[test]
    fn text_fields_keep_their_editing_keys() {
        assert_eq!(text_edit("ctrl-z"), Some(TextEdit::Undo));
        assert_eq!(text_edit("cmd-z"), Some(TextEdit::Undo));
        assert_eq!(text_edit("ctrl-shift-z"), Some(TextEdit::Redo));
        assert_eq!(text_edit("ctrl-y"), Some(TextEdit::Redo));
        assert_eq!(text_edit("ctrl-v"), Some(TextEdit::Paste));
        assert_eq!(text_edit("ctrl-shift-p"), None);
        assert_eq!(text_edit("ctrl-alt-z"), None);
        assert_eq!(text_edit("z"), None);
    }

    /// A text field under an app shortcut on Ctrl+Z, as in the app.
    mod field {
        use std::cell::Cell;
        use std::rc::Rc;

        use gpui_kit::component::input::{Input, InputState};
        use gpui_kit::{
            AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyBinding,
            ParentElement as _, Render, Styled as _, TestAppContext, Window, div,
        };

        use super::super::{TextEdit, text_field_bindings};
        use crate::workspace::RunAction;

        struct Field {
            input: Entity<InputState>,
            /// How many times the app shortcut ran.
            shortcut: Rc<Cell<usize>>,
        }

        impl Render for Field {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let shortcut = self.shortcut.clone();
                div()
                    .size_full()
                    .on_action(move |_: &RunAction, _, _| shortcut.set(shortcut.get() + 1))
                    .child(Input::new(&self.input))
            }
        }

        #[gpui_kit::test]
        fn ctrl_z_undoes_the_typing_not_the_last_operation(cx: &mut TestAppContext) {
            cx.update(gpui_kit::init);
            cx.update(|cx| {
                let mut bindings = vec![KeyBinding::new(
                    "ctrl-z",
                    RunAction("history.undo".into()),
                    None,
                )];
                bindings.extend(text_field_bindings(
                    &[("ctrl-z".to_owned(), TextEdit::Undo)],
                    cx,
                ));
                cx.bind_keys(bindings);
            });
            let shortcut = Rc::new(Cell::new(0));
            let (view, cx) = cx.add_window_view({
                let shortcut = shortcut.clone();
                move |window, cx| Field {
                    input: cx.new(|cx| InputState::new(window, cx)),
                    shortcut,
                }
            });
            let input = cx.update(|_, cx| view.read(cx).input.clone());
            cx.update(|window, cx| input.update(cx, |i, cx| i.focus(window, cx)));
            cx.simulate_input("fix");
            cx.update(|_, cx| assert_eq!(input.read(cx).value(), "fix"));
            cx.simulate_keystrokes("ctrl-z");
            cx.update(|_, cx| assert_eq!(input.read(cx).value(), ""));
            assert_eq!(shortcut.get(), 0);
        }
    }

    fn on(text: &str, mac: bool) -> String {
        for_os(&Keystroke::parse(text).unwrap(), mac)
    }

    fn shown(text: &str, mac: bool) -> String {
        label_on(&Keystroke::parse(text).unwrap(), mac)
    }

    #[test]
    fn control_becomes_command_on_macos() {
        assert_eq!(on("ctrl-shift-p", true), "cmd-shift-p");
        assert_eq!(on("ctrl-alt-k", true), "cmd-alt-k");
        assert_eq!(on("ctrl-shift-p", false), "ctrl-shift-p");
    }

    #[test]
    fn tab_switching_keeps_control_on_macos() {
        assert_eq!(on("ctrl-tab", true), "ctrl-tab");
        assert_eq!(on("ctrl-shift-tab", true), "ctrl-shift-tab");
    }

    #[test]
    fn hiding_keeps_control_on_macos() {
        // Cmd+H hides the app, Cmd+Shift+H is free.
        assert_eq!(on("ctrl-h", true), "ctrl-h");
        assert_eq!(on("ctrl-alt-h", true), "ctrl-alt-h");
        assert_eq!(on("ctrl-shift-h", true), "cmd-shift-h");
        assert_eq!(on("ctrl-h", false), "ctrl-h");
    }

    #[test]
    fn keys_without_control_are_unchanged() {
        assert_eq!(on("f5", true), "f5");
        assert_eq!(on("alt-shift-d", true), "alt-shift-d");
    }

    #[test]
    fn labels_read_as_on_the_keyboard() {
        assert_eq!(shown("ctrl-shift-p", false), "Ctrl+Shift+P");
        assert_eq!(shown("ctrl-enter", false), "Ctrl+Enter");
        assert_eq!(shown("f5", false), "F5");
        assert_eq!(shown("ctrl-`", false), "Ctrl+`");
    }

    #[test]
    fn labels_follow_the_macos_key_mapping() {
        assert_eq!(shown("ctrl-shift-p", true), "⇧⌘P");
        assert_eq!(shown("ctrl-j", true), "⌘J");
        assert_eq!(shown("ctrl-h", true), "⌃H");
        // Tab switching stays on Control.
        assert_eq!(shown("ctrl-shift-tab", true), "⌃⇧Tab");
        assert_eq!(shown("alt-shift-d", true), "⌥⇧D");
    }

    #[test]
    fn labels_come_from_the_keymap() {
        let keymap = Keymap::defaults();
        assert_eq!(
            label_for(&keymap, "drawer.toggle").map(|l| l.replace('⌘', "Ctrl+")),
            Some("Ctrl+J".to_owned())
        );
        let (unbound, _) = keymap.with_overrides("\"ctrl-j\" = \"\"");
        assert_eq!(label_for(&unbound, "drawer.toggle"), None);
    }
}
