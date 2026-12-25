//! Application quit and last-window close confirmation for unsaved drafts and active assistant
//! work.
//!
//! Wired into [`rune::App::on_quit_request_with_reason`]:
//! - OS logout/shutdown (`QuitReason::SessionEnd`) is never blocked.
//! - Quitting with no items in [`AppState::unsaved_drafts`] returns [`QuitResponse::Allow`]
//!   immediately.
//! - A change in Settings that is still being written is finished first: the quit is deferred
//!   and goes on by itself once the writer has answered. A second request does not wait. Settings
//!   that could not be saved are asked about, each by its name.
//! - Otherwise quitting is deferred (`QuitResponse::Defer`) behind a modal confirmation dialog
//!   matching the repository-switch confirmation dialog: **Keep editing** / `Esc` calls
//!   `tx.cancel_quit()` and restores focus; **Discard and quit** (or **Discard and restart** for
//!   `QuitReason::Update`) cancels any running assistant turn and calls `tx.quit()`.

use glintdiff_core::assistant::runner::AssistantRunners;
use glintdiff_core::autolink_settings::PatternScope;
use rune::{El, Key, KeyEvent, QuitReason, QuitResponse, TextEdit, Tx};
use rune_kit::Kit;

use crate::repository_ui::SWITCH_DIALOG_KEY;
use crate::theme::GuiTheme;
use crate::unsaved_ui::{Unsaved, UnsavedConfirmKeys, mount_unsaved_confirm_dialog, scroll_key};
use crate::{AppState, COMPOSER_INPUT_KEY, PUBLISH_INPUT_KEY};

/// Rune key of the quit-confirmation dialog. It takes the keyboard while open.
pub const QUIT_DIALOG_KEY: &str = "quit-confirm-dialog";
/// Rune key of the button that cancels quitting and returns to editing.
pub const QUIT_KEEP_KEY: &str = "quit-confirm-keep";
/// Rune key of the button that discards unsaved drafts and quits (or restarts to update).
pub const QUIT_DISCARD_KEY: &str = "quit-confirm-discard";

/// Rune key of the list of what would be lost.
pub const QUIT_DRAFTS_KEY: &str = "quit-confirm-drafts";

/// What the status line says while a quit waits for the settings to be written.
const SAVING: &str = "Saving the settings before GlintDiff closes…";

/// A quit or update-restart request waiting for the reviewer's confirmation.
pub(crate) struct PendingQuit {
    reason: QuitReason,
    /// What would be lost.
    drafts: Vec<Unsaved>,
    /// The button `Enter` presses. Starts on "Keep editing" so an accidental `Enter` loses nothing.
    discard_selected: bool,
}

impl PendingQuit {
    /// The reason captured when the quit request was deferred.
    pub(crate) fn reason(&self) -> QuitReason {
        self.reason
    }

    /// The dialog's heading.
    pub(crate) fn title(&self) -> &'static str {
        if self.reason.is_update() {
            "Restart GlintDiff to update?"
        } else {
            "Quit GlintDiff?"
        }
    }

    /// The label of the button that discards unsaved work and proceeds.
    pub(crate) fn discard_label(&self) -> &'static str {
        if self.reason.is_update() {
            "Discard and restart"
        } else {
            "Discard and quit"
        }
    }

    pub(crate) fn drafts(&self) -> &[Unsaved] {
        &self.drafts
    }
}

impl AppState {
    /// Handles a quit or last-window close request from Rune's quit consent hook.
    ///
    /// Never blocks OS session end (`QuitReason::SessionEnd`). Allows quitting immediately when
    /// [`Self::unsaved_drafts`] is empty; otherwise defers the quit and opens the confirmation
    /// dialog listing every unsaved draft and active assistant task.
    pub fn handle_quit_request(&mut self, reason: QuitReason, tx: &mut Tx) -> QuitResponse {
        if reason.is_session_end() {
            self.quit_confirm = None;
            return QuitResponse::Allow;
        }
        // What is typed in Settings and can be used is applied; the rest is asked about.
        self.finish_slide();
        self.commit_setting_texts();
        if self
            .quit_answer
            .is_some_and(|answered| answered.is_update() != reason.is_update())
        {
            // A restart that was agreed to did not happen, and this is something else.
            self.quit_answer = None;
        }
        let waited = self.quit_waits.take().is_some();
        if !waited
            && self.quit_answer.is_none()
            && self.quit_confirm.is_none()
            && self.settings.writes.is_writing()
        {
            self.quit_waits = Some(reason);
            self.status_message = Some(SAVING.to_string());
            return QuitResponse::Defer;
        }
        self.ask_to_quit(reason, tx)
    }

    /// The writes a quit waited for are answered: it goes on. Called by the poll of every frame.
    pub(crate) fn poll_quit(&mut self, tx: &mut Tx) -> bool {
        if self.settings.writes.is_writing() {
            return false;
        }
        let Some(reason) = self.quit_waits.take() else {
            return false;
        };
        if self.status_message.as_deref() == Some(SAVING) {
            self.status_message = None;
        }
        if self.ask_to_quit(reason, tx) == QuitResponse::Allow {
            tx.quit();
        }
        true
    }

    /// Allows the quit when nothing would be lost, and asks otherwise.
    fn ask_to_quit(&mut self, reason: QuitReason, tx: &mut Tx) -> QuitResponse {
        let mut drafts = self.unsaved_drafts();
        let unfinished = self.settings.unfinished(&self.app_config);
        drafts.extend(unfinished.into_iter().map(Unsaved::named));
        if self.patterns_ui.writes(PatternScope::AllRepositories) {
            drafts.push(Unsaved::named(
                "An issue link pattern in Settings that is not added yet",
            ));
        }
        let answered = self.quit_answer.is_some();
        if !answered && self.settings.writes.is_writing() {
            drafts.push(Unsaved::named(
                "A change in Settings that is still being saved",
            ));
        }
        if drafts.is_empty() && (answered || !self.has_unsaved_settings()) {
            self.quit_confirm = None;
            return QuitResponse::Allow;
        }
        if let Some(existing) = &mut self.quit_confirm {
            // Preserve the higher-priority reason (Update > User > Unknown) to match Rune's
            // quit consent state, and refresh the draft list in case an active task finished.
            if reason.is_update() || matches!(existing.reason, QuitReason::Unknown) {
                existing.reason = reason;
            }
            existing.drafts = drafts;
        } else {
            self.quit_confirm = Some(PendingQuit {
                reason,
                drafts,
                discard_selected: false,
            });
        }
        self.dismiss_link_card();
        self.pending_focus = None;
        tx.focus_when_shown(QUIT_DIALOG_KEY, false);
        QuitResponse::Defer
    }

    /// Settings are in use that the file does not have. Without a settings file there is nowhere
    /// to save them, which is no question at every quit.
    fn has_unsaved_settings(&self) -> bool {
        !self.settings.failed.is_empty() && self.config_paths.file().is_some()
    }

    /// "Keep editing": cancels the pending quit request and restores focus to the draft or dialog.
    pub fn cancel_quit(&mut self, tx: &mut Tx) {
        if self.quit_confirm.take().is_none() {
            return;
        }
        tx.cancel_quit();
        self.quit_answer = None;
        let restore = if self.switch_awaits_answer() {
            Some(SWITCH_DIALOG_KEY)
        } else if self.composer_open {
            Some(COMPOSER_INPUT_KEY)
        } else if self.publish_open {
            Some(PUBLISH_INPUT_KEY)
        } else {
            match &self.thread_dialog {
                Some(crate::thread_actions_ui::ThreadDialog::Reply { .. }) => {
                    Some(crate::thread_actions_ui::THREAD_REPLY_INPUT_KEY)
                }
                Some(crate::thread_actions_ui::ThreadDialog::Confirm { .. }) => {
                    Some(crate::thread_actions_ui::THREAD_CONFIRM_KEY)
                }
                None => None,
            }
        };
        if let Some(key) = restore {
            self.pending_focus = None;
            tx.focus_when_shown(key, false);
        }
    }

    /// "Discard and quit" / "Discard and restart": discards all unsaved drafts, stops active
    /// assistant runners, and proceeds with quitting (or completing Rune's pending
    /// update/relaunch handoff, which re-consults `on_quit_request_with_reason`).
    pub fn confirm_quit(&mut self, tx: &mut Tx) {
        let Some(confirmed) = self.quit_confirm.take() else {
            return;
        };
        self.discard_unsaved_drafts();
        // Asked again before an update is put in place: the answer was given.
        self.quit_answer = Some(confirmed.reason);
        debug_assert!(
            self.unsaved_drafts().is_empty(),
            "discard_unsaved_drafts must clear every item reported by unsaved_drafts()"
        );
        tx.quit();
    }

    /// Discards every unsaved draft and active assistant task tracked by [`Self::unsaved_drafts`]
    /// so a confirmed quit or Rune `Handoff` / `Relaunch` re-consultation immediately sees clean
    /// state.
    fn discard_unsaved_drafts(&mut self) {
        self.repository.confirm = None;
        self.composer_open = false;
        self.composer_body = TextEdit::default();
        self.publish_open = false;
        self.publish_summary = TextEdit::default();
        self.changes.finish.discard_unsent();
        self.thread_dialog = None;
        self.thread_reply = TextEdit::default();
        // The replies kept for their threads, and one GitHub has not taken yet.
        self.thread_actions.review_changed();
        self.assistant_input = TextEdit::default();
        self.discard_setting_texts();
        self.close_pattern_card();
        self.leave_code_mode();
        // Dropping the old runners cancels every active turn and closes the Code Mode permission
        // broker, while immediately clearing `is_busy(...)` for any follow-up consent check.
        self.assistant_runners = AssistantRunners::default();
    }

    /// Whether the quit-confirmation dialog is currently awaiting an answer.
    pub fn quit_awaits_answer(&self) -> bool {
        self.quit_confirm.is_some()
    }

    /// The `QuitReason` of the active quit-confirmation dialog, if one is open.
    pub fn pending_quit_reason(&self) -> Option<QuitReason> {
        self.quit_confirm.as_ref().map(PendingQuit::reason)
    }

    /// Opens the quit-confirmation dialog with canned drafts for deterministic headless scenes.
    pub(crate) fn open_quit_confirm_scene(&mut self, reason: QuitReason, drafts: Vec<Unsaved>) {
        self.quit_confirm = Some(PendingQuit {
            reason,
            drafts,
            discard_selected: false,
        });
        self.dismiss_link_card();
        self.pending_focus = Some(QUIT_DIALOG_KEY);
    }
}

/// Callback registered on [`rune::App::on_quit_request_with_reason`].
pub fn on_quit_request(s: &mut AppState, reason: QuitReason, tx: &mut Tx) -> QuitResponse {
    s.handle_quit_request(reason, tx)
}

/// Keys of the quit-confirmation dialog: `Esc` keeps editing, `Tab` and the horizontal arrows
/// move between the two buttons, the other arrows and the page keys scroll the list, `Enter`
/// presses the selected button (starting on "Keep editing").
pub fn quit_confirm_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(pending) = &mut s.quit_confirm else {
        return false;
    };
    match e.key {
        Key::Escape => s.cancel_quit(tx),
        Key::Tab | Key::Left | Key::Right => pending.discard_selected = !pending.discard_selected,
        Key::Enter => {
            if pending.discard_selected {
                s.confirm_quit(tx);
            } else {
                s.cancel_quit(tx);
            }
        }
        // Nothing else answers.
        _ => {
            scroll_key(QUIT_DRAFTS_KEY, &e.key, tx);
        }
    }
    true
}

/// Mounts the quit-confirmation dialog when a quit or update-restart request awaits an answer.
pub fn mount_quit_confirm(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(pending) = &s.quit_confirm else {
        return;
    };

    let mut drafts = pending.drafts().to_vec();
    if s.has_unsaved_settings() {
        let names = crate::settings::unsaved_names(s, theme, kit);
        drafts.extend(names.into_iter().map(Unsaved::named));
    }
    mount_unsaved_confirm_dialog(
        UnsavedConfirmKeys {
            scrim: "quit-confirm-scrim",
            layer: "quit-confirm-layer",
            dialog: QUIT_DIALOG_KEY,
            drafts: QUIT_DRAFTS_KEY,
            discard: QUIT_DISCARD_KEY,
            keep: QUIT_KEEP_KEY,
        },
        pending.title(),
        &drafts,
        pending.discard_label(),
        pending.discard_selected,
        |st: &mut AppState, tx: &mut Tx| st.confirm_quit(tx),
        |st: &mut AppState, tx: &mut Tx| st.cancel_quit(tx),
        theme,
        kit,
        overlays,
    );
}
