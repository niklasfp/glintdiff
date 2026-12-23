//! Replying to, resolving and reopening a pull request's review thread on GitHub: the
//! `Reply` and `Resolve` / `Reopen` buttons of a thread card, the keys of the Comments tab
//! (`c`, `R`, `o`), the reply dialog and the confirmation every one of them goes through.
//!
//! Nothing is sent before the reviewer confirms it in the dialog, and then on the worker
//! thread (`WorkerReq::ThreadAction`). What can be done to a thread, what the confirmation
//! says and what is kept when GitHub does not take a reply are decided in
//! `glintdiff-core::thread_actions`; this module only draws it and routes the keys.

use std::cell::Cell;

use glintdiff_core::providers::PrReviewThread;
use glintdiff_core::thread_actions::{PendingThreadAction, PublishedFollow, ThreadAction};
use glintdiff_core::worker::WorkerReq;
use rune::{Cursor, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::theme::GuiTheme;

/// The key of the reply dialog's text field.
pub const THREAD_REPLY_INPUT_KEY: &str = "thread-reply-input";

/// The dialog of a thread action: writing a reply, or confirming what will be sent.
#[derive(Clone, Debug)]
pub enum ThreadDialog {
    /// Writing a reply to the thread; the text is [`AppState::thread_reply`].
    Reply { thread_id: String },
    Confirm {
        pending: PendingThreadAction,
        /// Whether a frame has drawn this confirmation. Until one has, nothing confirms it: a
        /// second press of the button that opened it, or a second `Enter`, lands on a
        /// confirmation the reviewer has not seen.
        shown: Cell<bool>,
    },
}

impl ThreadDialog {
    pub(crate) fn confirm(pending: PendingThreadAction) -> Self {
        Self::Confirm {
            pending,
            shown: Cell::new(false),
        }
    }

    /// The thread the dialog is about.
    pub fn thread_id(&self) -> &str {
        match self {
            Self::Reply { thread_id } => thread_id,
            Self::Confirm { pending, .. } => &pending.thread_id,
        }
    }
}

/// The key of the confirmation, which takes the keyboard while it is open.
pub const THREAD_CONFIRM_KEY: &str = "thread-action-dialog";

/// What a button of the thread dialog does. Each acts only in the step it is drawn in, so a
/// press that reaches the dialog after it moved on does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Reply → its confirmation.
    Next,
    /// Confirmation → sent.
    Send,
    /// Confirmation → back to the reply, or closed for resolve and reopen.
    LeaveConfirm,
    /// Reply → closed, the text kept.
    LeaveReply,
}

impl AppState {
    pub(crate) fn press_step(&mut self, step: Step) {
        let confirming = matches!(self.thread_dialog, Some(ThreadDialog::Confirm { .. }));
        match (step, confirming) {
            (Step::Next, false) => self.submit_thread_reply(),
            (Step::Send, true) => self.confirm_thread_action(),
            (Step::LeaveConfirm, true) | (Step::LeaveReply, false) => self.cancel_thread_dialog(),
            _ => {}
        }
    }

    /// The context was replaced: a dialog about a thread that is no longer on the pull
    /// request closes, and a reply being written is kept for it.
    pub(crate) fn thread_dialog_follows_context(&mut self) {
        let Some(id) = self
            .thread_dialog
            .as_ref()
            .map(|d| d.thread_id().to_string())
        else {
            return;
        };
        if self.pr_thread(&id).is_some() {
            return;
        }
        let text = match self.thread_dialog.take() {
            Some(ThreadDialog::Confirm {
                pending:
                    PendingThreadAction {
                        action: ThreadAction::Reply(text),
                        ..
                    },
                ..
            }) => text,
            _ => self.thread_reply.text.clone(),
        };
        self.thread_reply = TextEdit::default();
        self.thread_actions.keep_reply(&id, &text);
        self.status_message = Some(
            "The thread is no longer on the pull request: the dialog about it closed.".to_string(),
        );
    }

    /// Opens the confirmation of `pending`, with the keyboard.
    fn open_confirmation(&mut self, pending: PendingThreadAction) {
        self.thread_dialog = Some(ThreadDialog::confirm(pending));
        self.pending_focus = Some(THREAD_CONFIRM_KEY);
    }
}

impl AppState {
    /// Asks for `action` on GitHub thread `id`: the confirmation opens, or the status line
    /// says why the action cannot be done.
    pub fn ask_thread_action(&mut self, id: &str, action: ThreadAction) {
        let Some(thread) = self.thread_for_action(id) else {
            return;
        };
        match self.thread_actions.ask(&thread, action) {
            Ok(pending) => self.open_confirmation(pending),
            Err(why) => self.status_message = Some(why.to_string()),
        }
    }

    /// Opens the reply dialog for GitHub thread `id`, with the reply kept for it if any.
    pub fn open_thread_reply(&mut self, id: &str) {
        let Some(thread) = self.thread_for_action(id) else {
            return;
        };
        if self.thread_actions.running().is_some() {
            self.status_message = Some(glintdiff_core::thread_actions::RUNNING_MESSAGE.to_string());
            return;
        }
        self.thread_reply = TextEdit::default();
        if let Some(kept) = self.thread_actions.kept_reply(&thread.id) {
            self.thread_reply.insert(kept);
        }
        self.thread_dialog = Some(ThreadDialog::Reply {
            thread_id: thread.id,
        });
        self.pending_focus = Some(THREAD_REPLY_INPUT_KEY);
    }

    /// The thread `id`, when an action on it can be asked for at all now.
    fn thread_for_action(&mut self, id: &str) -> Option<PrReviewThread> {
        if self.is_reloading() {
            // The dialog would be for the review that is on its way out.
            self.status_message = Some(
                "The review is being reloaded. Change the thread when it is done.".to_string(),
            );
            return None;
        }
        let thread = self.pr_thread(id).cloned();
        if thread.is_none() {
            self.status_message = Some("The thread is no longer on the pull request.".to_string());
        }
        thread
    }

    /// `Enter` in the reply dialog: goes on to the confirmation of what was typed.
    pub fn submit_thread_reply(&mut self) {
        let Some(ThreadDialog::Reply { thread_id }) = &self.thread_dialog else {
            return;
        };
        let Some(thread) = self.pr_thread(thread_id).cloned() else {
            self.status_message = Some("The thread is no longer on the pull request.".to_string());
            return;
        };
        match self.thread_actions.ask(
            &thread,
            ThreadAction::Reply(self.thread_reply.text.trim().to_string()),
        ) {
            Ok(pending) => self.open_confirmation(pending),
            Err(why) => self.status_message = Some(why.to_string()),
        }
    }

    /// Closes the dialog without sending. A reply's text is kept for its thread; cancelling
    /// the confirmation of a reply goes back to its text.
    pub fn cancel_thread_dialog(&mut self) {
        match self.thread_dialog.take() {
            Some(ThreadDialog::Reply { thread_id }) => {
                self.thread_actions
                    .keep_reply(&thread_id, &self.thread_reply.text);
                self.thread_reply = TextEdit::default();
            }
            Some(ThreadDialog::Confirm {
                pending:
                    PendingThreadAction {
                        thread_id,
                        action: ThreadAction::Reply(text),
                    },
                ..
            }) => {
                self.thread_reply = TextEdit::default();
                self.thread_reply.insert(&text);
                self.thread_dialog = Some(ThreadDialog::Reply { thread_id });
                self.pending_focus = Some(THREAD_REPLY_INPUT_KEY);
            }
            Some(ThreadDialog::Confirm { .. }) | None => {}
        }
    }

    /// The reviewer confirmed: the action goes to the worker, and the dialog closes.
    pub fn confirm_thread_action(&mut self) {
        if self.browsing_is_read_only() {
            return;
        }
        let Some(ThreadDialog::Confirm { pending, shown }) = self.thread_dialog.clone() else {
            return;
        };
        if !shown.get() {
            return;
        }
        if self.thread_actions.running().is_some() {
            self.status_message = Some(glintdiff_core::thread_actions::RUNNING_MESSAGE.to_string());
            return;
        }
        if !self.has_worker() {
            self.thread_dialog = None;
            return;
        }
        if self.is_reloading() {
            self.status_message = Some(
                "The review is being reloaded. Change the thread when it is done.".to_string(),
            );
            return;
        }
        self.thread_dialog = None;
        self.thread_reply = TextEdit::default();
        // The status bar says the action is on its way until GitHub answers.
        self.status_message = None;
        let req = WorkerReq::ThreadAction {
            config: Box::new(self.app_config.clone()),
            thread_id: pending.thread_id.clone(),
            action: pending.action.clone(),
        };
        self.thread_actions.start(pending);
        self.send_worker(req);
    }

    /// `c` in the Comments tab on a GitHub thread, or on a comment published to GitHub (a
    /// reply to its thread there). Returns whether the cursor was on one.
    pub fn reply_to_cursor_thread(&mut self) -> bool {
        if let Some(id) = self.cursor_thread() {
            self.open_thread_reply(&id);
            return true;
        }
        match self.cursor_comment() {
            Some(c) if c.github_comment_id.is_some() => {
                let cid = c.id;
                self.reply_to_published(cid);
                true
            }
            _ => false,
        }
    }

    /// Whether `c` in the Comments tab replies on GitHub: the cursor is on a GitHub thread or
    /// on a comment published there.
    pub fn cursor_replies_on_github(&self) -> bool {
        self.cursor_thread().is_some()
            || self
                .cursor_comment()
                .is_some_and(|c| c.github_comment_id.is_some())
    }

    /// The GitHub thread that holds the published copy of comment `cid`, once a sync read it.
    pub fn published_thread(&self, cid: i64) -> Option<&PrReviewThread> {
        glintdiff_core::review_threads::thread_of_published(
            self.pr_threads(),
            &self.all_comments,
            &self.comment_labels,
            cid,
        )
    }

    /// Comment `cid` was resolved or reopened here (`action`): when it is published to GitHub,
    /// the same is offered for its thread there, behind the usual confirmation.
    pub(crate) fn follow_published_comment(&mut self, cid: i64, action: ThreadAction) {
        if !self
            .all_comments
            .iter()
            .any(|c| c.id == cid && c.github_comment_id.is_some())
        {
            return;
        }
        if self.is_reloading() {
            // What is resolved here stays so; GitHub is asked about it in the review it is
            // in, not the one on its way out.
            self.status_message = Some(RELOADING_FOLLOW_MESSAGE.to_string());
            return;
        }
        let thread = self.published_thread(cid).cloned();
        match self
            .thread_actions
            .follow_published(thread.as_ref(), action)
        {
            PublishedFollow::Ask(pending) => self.open_confirmation(pending),
            PublishedFollow::Say(said) => self.status_message = Some(said),
            PublishedFollow::Nothing => {}
        }
    }

    /// Replies on GitHub to published comment `cid`: in the thread its copy is in, which a
    /// sync has to have read first.
    pub fn reply_to_published(&mut self, cid: i64) {
        // A press can arrive after a switch of repository, where `cid` is another comment.
        if !self.acts_on_drawn_repository() {
            return;
        }
        if self.is_reloading() {
            self.status_message = Some(
                "The review is being reloaded. Change the thread when it is done.".to_string(),
            );
            return;
        }
        match self.published_thread(cid).map(|t| t.id.clone()) {
            Some(id) => self.open_thread_reply(&id),
            None => {
                let pr = self.external.pull_request.as_ref();
                let reviews = pr.map_or(&[][..], |pr| &pr.discussion.reviews);
                let comment = self.all_comments.iter().find(|c| c.id == cid);
                self.status_message = comment.map(|comment| {
                    glintdiff_core::review_threads::no_thread_message(comment, reviews).to_string()
                });
            }
        }
    }

    /// The GitHub thread the Comments tab's cursor is on.
    pub fn cursor_thread(&self) -> Option<String> {
        match self.cursor_entry()? {
            glintdiff_core::review_threads::CommentKey::GitHub(id) => Some(id),
            glintdiff_core::review_threads::CommentKey::Local(_) => None,
        }
    }
}

/// What resolving or reopening a published comment says while the review is being reloaded.
const RELOADING_FOLLOW_MESSAGE: &str = "Done here. The review is being reloaded: do it again \
     when it is done to do the same on GitHub.";

/// Keys of the thread dialog: `Esc` closes it (a reply's text is kept); in the confirmation
/// `Enter` or `y` sends and `n` cancels.
pub fn thread_dialog_key(s: &mut AppState, e: &KeyEvent) -> bool {
    let confirming = matches!(s.thread_dialog, Some(ThreadDialog::Confirm { .. }));
    match &e.key {
        Key::Escape => s.cancel_thread_dialog(),
        Key::Enter if confirming => s.confirm_thread_action(),
        Key::Text(t) if confirming && !e.mods.cmd && !e.mods.ctrl => match t.as_str() {
            "y" => s.confirm_thread_action(),
            "n" => s.cancel_thread_dialog(),
            _ => return true,
        },
        // The reply's field takes what is typed; anything else in a confirmation is eaten.
        _ => return confirming,
    }
    true
}

/// The buttons a thread card offers: `Reply`, and `Resolve` or `Reopen` by its state. While an
/// action on it is on its way they say so instead.
pub(crate) fn thread_action_buttons(
    s: &AppState,
    thread: &PrReviewThread,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let id = thread.id.as_str();
    if s.thread_actions
        .running()
        .is_some_and(|running| running.thread_id == id)
    {
        return text("Sending to GitHub…")
            .key(format!("thread-sending-{id}"))
            .font(theme.small(kit))
            .color(theme.muted);
    }
    let toggle = if thread.is_resolved {
        ThreadAction::Reopen
    } else {
        ThreadAction::Resolve
    };
    row()
        .gap(6.0)
        .child(card_button(
            format!("thread-reply-btn-{id}"),
            "Reply",
            "Reply to the thread on GitHub (c)",
            id,
            None,
            theme,
            kit,
        ))
        .child(card_button(
            format!("thread-{}-btn-{id}", toggle.label().to_lowercase()),
            toggle.label(),
            if thread.is_resolved {
                "Reopen the thread on GitHub (o)"
            } else {
                "Resolve the thread on GitHub (R)"
            },
            id,
            Some(toggle),
            theme,
            kit,
        ))
}

/// A small button of a thread card; `action` is `None` for Reply, which opens the dialog.
fn card_button(
    key: String,
    label: &str,
    help: &str,
    id: &str,
    action: Option<ThreadAction>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let owned = id.to_string();
    row()
        .key(key)
        .role("button")
        .label(format!("{label} on GitHub"))
        .help(help)
        .px(6.0)
        .py(1.0)
        .radius(4.0)
        .border(1.0, theme.border_subtle)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            if !st.acts_on_drawn_repository() {
                return;
            }
            match action.clone() {
                Some(action) => st.ask_thread_action(&owned, action),
                None => st.open_thread_reply(&owned),
            }
        })
        .child(
            text(label)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
}

/// The reply dialog or the confirmation, over everything else.
pub(crate) fn mount_thread_dialog(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    overlays: &mut Vec<El>,
) {
    let Some(dialog) = &s.thread_dialog else {
        return;
    };
    // `thread_dialog_follows_context` closes a dialog whose thread is gone; until then the
    // dialog is not drawn and takes no key that sends.
    let Some(thread) = s.pr_thread(dialog.thread_id()) else {
        return;
    };
    if let ThreadDialog::Confirm { shown, .. } = dialog {
        shown.set(true);
    }
    let place = glintdiff_core::review_threads::location_label(thread);

    let scrim = crate::dialog_ui::scrim("thread-dialog-scrim", theme);

    let button = |key: &'static str, label: String, fill, ink, step: Step| {
        row()
            .key(key)
            .role("button")
            .px(12.0)
            .py(5.0)
            .radius(5.0)
            .fill(fill)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState| st.press_step(step))
            .child(text(label).font(theme.small(kit)).color(ink))
    };

    let mut card = col()
        .key(THREAD_CONFIRM_KEY)
        .role("dialog")
        // The confirmation has no field: the dialog itself takes the keyboard.
        .focusable(true)
        .no_focus_ring()
        .w(560.0)
        .radius(9.0)
        .padding(14.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.github_border)
        // `Esc` reaches the dialog before its focused field.
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, _: &mut Tx| thread_dialog_key(st, e));

    match dialog {
        ThreadDialog::Reply { .. } => {
            let input = TextInput::new(&s.thread_reply)
                .label("Reply on GitHub")
                .placeholder("Write a reply to the thread…")
                .width(None)
                .on_edit(|st: &mut AppState| &mut st.thread_reply)
                .on_submit(|st: &mut AppState, _| st.submit_thread_reply())
                .build(kit);
            card = card
                .label("Reply to a GitHub thread")
                .child(
                    text(format!("Reply to the thread on {place}"))
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(
                    text("Nothing is sent until you confirm it in the next step.")
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(col().key(THREAD_REPLY_INPUT_KEY).w_full().child(input))
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(el().grow(1.0))
                        .child(button(
                            "thread-dialog-cancel",
                            "Cancel".into(),
                            theme.panel,
                            theme.muted,
                            Step::LeaveReply,
                        ))
                        .child(button(
                            "thread-dialog-next",
                            "Review reply…".into(),
                            theme.accent,
                            theme.on_accent,
                            Step::Next,
                        )),
                );
        }
        ThreadDialog::Confirm { pending, .. } => {
            let label = pending.action.label();
            card = card
                .label(format!("Confirm: {label} on GitHub"))
                .child(
                    text(format!("{label} on GitHub"))
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(
                    text(pending.action.confirm_sentence(thread))
                        .key("thread-confirm-sentence")
                        .wrap()
                        .font(theme.ui(kit))
                        .color(theme.ink_secondary),
                );
            if let ThreadAction::Reply(reply) = &pending.action {
                // A long reply scrolls inside the dialog, so its buttons stay on screen.
                card = card.child(
                    kit.scroll_bar(
                        col()
                            .key("thread-confirm-reply-box")
                            .w_full()
                            .max_h(220.0)
                            .scroll(ScrollSpec::default())
                            .padding(8.0)
                            .radius(5.0)
                            .fill(theme.comment_bg)
                            .child(
                                text(reply.as_str())
                                    .key("thread-confirm-reply")
                                    .wrap()
                                    .font(theme.ui(kit))
                                    .color(theme.ink),
                            ),
                    ),
                );
            }
            card = card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text("Enter or y sends · Esc or n cancels")
                            .font(theme.small(kit))
                            .color(theme.muted),
                    )
                    .child(el().grow(1.0))
                    .child(if matches!(pending.action, ThreadAction::Reply(_)) {
                        button(
                            "thread-dialog-back",
                            "Back".into(),
                            theme.panel,
                            theme.muted,
                            Step::LeaveConfirm,
                        )
                    } else {
                        button(
                            "thread-dialog-cancel",
                            "Cancel".into(),
                            theme.panel,
                            theme.muted,
                            Step::LeaveConfirm,
                        )
                    })
                    .child(button(
                        "thread-action-confirm",
                        format!("{label} on GitHub"),
                        theme.accent,
                        theme.on_accent,
                        Step::Send,
                    )),
            );
        }
    }

    let layer = col()
        .key("thread-dialog-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .items_center()
        .child(crate::dialog_ui::modal(
            card,
            THREAD_CONFIRM_KEY,
            AppState::cancel_thread_dialog,
        ));
    overlays.push(scrim);
    overlays.push(layer);
}
