//! The dialogs of the desktop app as Rune modals.
//!
//! A dialog is a card on a layer above the window. What asks a question, or stands in the
//! middle of the window and takes the keyboard, has a scrim under it; a menu or a list to pick
//! from has none, so that what is behind it can still be read. The card is the
//! modal: while it is mounted Rune keeps `Tab` inside it, makes everything behind it inert (no
//! click, wheel, key or key preview reaches the window behind) and hides that from assistive
//! technology, and it hands the keyboard back to what had it when the card goes away. The scrim
//! only tints the window: a press on it is a press outside the card, which [`modal`] closes the
//! dialog with and [`modal_trap`] ignores.
//!
//! The keys of a dialog stay [`crate::handle_key`]'s, as they were while a pane kept the
//! keyboard under it: the card hands every key its focused control passes on to `handle_key`
//! before Rune presses a button or moves the focus with it, and `Esc` goes to `handle_key` as
//! well instead of to Rune's own dismissal. A key `handle_key` declines goes on to the window,
//! whose own `on_key` is `handle_key` too: it is asked again and declines again, so a branch of
//! a dialog that declines a key must change nothing. Where a dialog does not take `Esc` from
//! its focused text field, the field keeps its own `Esc`, which only takes the keyboard out of
//! the field: here it goes to the card, so the next `Esc` is the dialog's. The card is no Tab
//! stop, so `Tab` never leaves the keyboard on it.

use rune::{El, Key, KeyEvent, Mods, Tx, el};

use crate::AppState;
use crate::theme::GuiTheme;

/// The scrim under a dialog: it tints the window and takes nothing itself.
pub(crate) fn scrim(key: &'static str, theme: &GuiTheme) -> El {
    el().key(key)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .a11y_hidden()
}

/// Makes `card`, keyed `key`, a modal dialog that a press beside it closes with `close`.
pub(crate) fn modal(card: El, key: &'static str, close: impl Fn(&mut AppState) + 'static) -> El {
    keys(card, key).modal(true, close)
}

/// Makes `card`, keyed `key`, a modal dialog that only its own answers close: a press beside
/// it does nothing.
pub(crate) fn modal_trap(card: El, key: &'static str) -> El {
    keys(card, key).modal_trap()
}

/// The parts both kinds share: the card's key, the keyboard on the card itself once a field
/// lets go of it, and the keys of [`crate::handle_key`].
fn keys(card: El, key: &'static str) -> El {
    card.key(key)
        // Focusable by the app (the keyboard rests on the card when a field lets go of it), but
        // no Tab stop: `Tab` goes between the controls of the dialog and never onto the card,
        // which shows no ring and takes no text.
        .focusable(true)
        .tab_index(-1)
        .no_focus_ring()
        .on_key(crate::handle_key)
        .on_escape(move |st: &mut AppState, tx: &mut Tx| {
            if tx.text_focused() {
                // What `Esc` does in a text field: the field lets go of the keyboard. In a
                // modal the keyboard stays in the dialog, on the card.
                tx.focus(key, false);
            } else {
                let escape = KeyEvent {
                    key: Key::Escape,
                    mods: Mods::default(),
                };
                crate::handle_key(st, &escape, tx);
            }
        })
}

impl AppState {
    /// Whether one of the window's dialogs is open over what the window shows. Everything
    /// behind it is inert then, and a key of the window that acts on what is behind it (`⌘C`
    /// copying the diff's cursor line) does nothing.
    pub fn dialog_open(&self) -> bool {
        self.palette_open
            || self.composer_open
            || self.changes.scope.is_some()
            || self.list_ui.order_menu.is_some()
            || self.file_head.menu.is_some()
            || self.thread_dialog.is_some()
            || self.open_pr.open
            || (self.queue.snooze.is_some() && self.shows_home() && !self.settings.open)
            || (self.queue.menu.is_some() && self.shows_home() && !self.settings.open)
            || self.code_trust.is_some()
            || self.def_picker.is_some()
            || self.peek_snippet.is_some()
            || self.theme_picker_open
            || self.settings.reset_question.is_some()
            || self.about_open
            || self.crash_report_open()
            || self.switch_awaits_answer()
            || self.quit_awaits_answer()
    }
}
