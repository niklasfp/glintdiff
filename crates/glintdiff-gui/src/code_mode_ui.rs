//! Code Mode in the `AI` tab, as the desktop app draws it: the `[Ask | Code]` toggle and the
//! `Read-only` badge, the question before a worktree's first use, the permission card the
//! agent's requests wait on, the line that leads to it from anywhere else, and the
//! files-modified chip. The same parts and keys as the
//! TUI's `code_mode_view.rs`; what is allowed and why comes from
//! `glintdiff_core::assistant::code_mode`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use glintdiff_core::assistant::code_mode::{
    ALLOW_EDITS_LABEL, ALLOW_ONCE_LABEL, AssistantMode, CHECKING_WORKTREE, CODE_MODE_BADGE,
    CodeAgent, CodeModeFacts, CodeModeRefusal, CodeModeState, DiskAnswer, PermissionDecision,
    PermissionPrompt, READ_ONLY_BADGE, REJECT_LABEL, TOO_SOON_MESSAGE, WorktreePresence,
    agent_in_sentence, code_mode_agent, code_mode_state, files_modified_chip, waiting_sentence,
};
use glintdiff_core::assistant::permission_change::{
    AS_THE_AGENT_DESCRIBES_IT, ChangeLine, ChangeRow, ProposedChange,
};
use glintdiff_core::assistant::permission_request::Detail;
use glintdiff_core::assistant::runner::CodeLaunch;
use glintdiff_core::assistant::{AssistantChat, AssistantError, AssistantEvent, RunnerUpdate};
use glintdiff_core::code_mode_trust::{TRUST_CANCEL_LABEL, TRUST_CONFIRM_LABEL, trust_question};
use glintdiff_core::diff::DiffLineKind;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::workspace_view::{InspectorTab, WorkspaceView};
use rune::{Cursor, El, Key, KeyEvent, ScrollPos, ScrollSpec, Span, Tx, col, el, rich, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::theme::GuiTheme;
use glintdiff_core::focus::FocusPane;

/// Rune key of the `Ask` half of the toggle.
pub const CODE_MODE_ASK_KEY: &str = "code-mode-ask";
/// Rune key of the `Code` half of the toggle.
pub const CODE_MODE_CODE_KEY: &str = "code-mode-code";
/// Rune key of the note the toggle shows while the worktree is being looked at.
pub const CODE_MODE_CHECKING_KEY: &str = "code-mode-checking";
/// Rune key of the amber `CODE MODE` badge.
pub const CODE_MODE_BADGE_KEY: &str = "code-mode-badge";
/// Rune key of the `Read-only` badge.
pub const READ_ONLY_BADGE_KEY: &str = "assistant-read-only";
/// Rune key of the question before a worktree's first use.
pub const CODE_TRUST_KEY: &str = "code-trust-dialog";
/// Rune key of its text: a scroll view of its own, which has the keyboard while the question is
/// open, so its sentences scroll in a short window and the buttons below stay in view.
pub const CODE_TRUST_TEXT_KEY: &str = "code-trust-text";
pub const CODE_TRUST_CONFIRM_KEY: &str = "code-trust-confirm";
pub const CODE_TRUST_CANCEL_KEY: &str = "code-trust-cancel";
/// Rune key of the card of the request that waits for the reviewer.
pub const PERMISSION_CARD_KEY: &str = "code-permission-card";
pub const PERMISSION_ALLOW_ONCE_KEY: &str = "code-permission-allow-once";
pub const PERMISSION_ALLOW_EDITS_KEY: &str = "code-permission-allow-edits";
pub const PERMISSION_REJECT_KEY: &str = "code-permission-reject";
/// Rune key of the change on the card of the request `id`: a scroll view of its own, so a long
/// change leaves the buttons under it where they are, and under a key of its own, so the change
/// of the next request starts at its top.
pub fn permission_change_key(id: u64) -> String {
    format!("code-permission-change-{id}")
}
/// The tallest the change on a card gets: the whole card, with each answer in a row of its own,
/// fits a side panel of an ordinary window.
const CHANGE_MAX_HEIGHT: f32 = 184.0;
/// What a card says under a change that does not show whole.
pub const SCROLL_THE_CHANGE: &str = "Scroll the change to see the rest of it.";
/// Rune key of what the request `id` is about: a scroll view of its own like the change, so a
/// long command can be read to its end with the buttons in place.
pub fn permission_request_key(id: u64) -> String {
    format!("code-permission-request-{id}")
}
/// The tallest that gets, and above a change, which needs the room more.
const REQUEST_MAX_HEIGHT: f32 = 120.0;
const REQUEST_ABOVE_CHANGE_MAX_HEIGHT: f32 = 72.0;
/// What a card says under it when it does not show whole.
pub const SCROLL_THE_REQUEST: &str = "Scroll the request to see the rest of it.";
/// The most characters of a line that are laid out in one row: a longer line goes on in the
/// next, which is marked.
const REQUEST_ROW_CHARS: usize = 2_000;
/// Rune key of the note that says why Code Mode cannot run with the assistant's agent.
pub const CODE_AGENT_NOTE_KEY: &str = "code-mode-agent-note";
/// Rune key of the note's button that opens Settings at the Assistant section.
pub const CODE_AGENT_SETTINGS_KEY: &str = "code-mode-agent-settings";
/// The words of that button.
pub const OPEN_ASSISTANT_SETTINGS: &str = "Open Settings → Assistant";
/// Rune key of the `N files modified · Review changes →` chip.
pub const FILES_CHIP_KEY: &str = "code-files-modified";

/// The keys of a permission card, in the order its buttons are drawn; the TUI's are the same.
pub const ALLOW_ONCE_KEY: char = 'y';
pub const ALLOW_EDITS_KEY: char = 'Y';
pub const REJECT_KEY: char = 'n';

impl AppState {
    /// Whether the `AI` tab is in Code Mode.
    pub fn code_mode(&self) -> bool {
        self.assistant_mode == AssistantMode::Code
    }

    /// The conversation the `AI` tab shows: Ask's or Code Mode's.
    pub fn shown_assistant(&self) -> &AssistantChat {
        if self.code_mode() {
            &self.code_assistant
        } else {
            &self.assistant
        }
    }

    /// Whether Code Mode may start here: the one check of the core, from what was read of
    /// the disk off the UI thread ([`Self::poll_code_disk`]); nothing is read here.
    pub(crate) fn code_mode_check(&self) -> CodeModeState {
        let Some(ws) = self.workspace.as_ref() else {
            return CodeModeState::Refused(CodeModeRefusal::NoWorkingTree);
        };
        let workdir = ws.context.workdir.as_path();
        // One file read as an older commit has it is as read-only as a ref that is browsed.
        let version = self.version_as_ref();
        code_mode_state(
            &CodeModeFacts {
                allow_code_mode: self.app_config.assistant.allow_code_mode,
                target: &self.config.target,
                browse: self.browse_ref().or(version.as_ref()),
                workdir: Some(workdir),
                worktree: WorktreePresence::Present,
                config: &self.app_config.assistant,
                trusted: false,
            },
            self.code_disk.facts(workdir),
        )
    }

    /// Keeps what Code Mode needs from the disk read while it is allowed and the review is of
    /// the checked-out worktree, on a thread of its own, and forgets it otherwise, so it is read
    /// again when that worktree or another one shows; applies the answer when it is there. Called
    /// from the poll of every frame. Headless renders, scenes and tests wait for the answer.
    pub(crate) fn poll_code_disk(&mut self) -> bool {
        let shows =
            self.app_config.assistant.allow_code_mode && self.config.target.is_checked_out();
        let workdir = self
            .workspace
            .as_ref()
            .map(|ws| ws.context.workdir.clone())
            .filter(|_| shows);
        if workdir.is_none() {
            self.code_wanted = false;
        }
        let was_checking = self.code_disk.is_checking();
        let trust_file = self
            .config_paths
            .code_mode_trust_file()
            .map(Path::to_path_buf);
        let waker = self.repository.waker();
        self.code_disk
            .keep(workdir.as_deref(), trust_file.as_deref(), move || {
                if let Some(wake) = waker {
                    wake();
                }
            });
        let answer = if self.background.waits() {
            self.code_disk.wait()
        } else {
            self.code_disk.poll()
        };
        let changed = answer.is_some() || was_checking != self.code_disk.is_checking();
        if let Some(answer) = answer {
            self.code_disk_answered(answer);
        }
        changed
    }

    /// The disk was read (after the reviewer trusted the worktree, too): Code Mode starts, is
    /// refused or asks for trust now if the reviewer asked for it meanwhile.
    fn code_disk_answered(&mut self, answer: DiskAnswer) {
        if let Some(error) = answer.trust_error {
            self.code_wanted = false;
            self.status_message = Some(format!(
                "Could not record the trust, so Code Mode stays off: {error}"
            ));
            return;
        }
        if !std::mem::take(&mut self.code_wanted) || self.code_mode() {
            return;
        }
        if self.status_message.as_deref() == Some(CHECKING_WORKTREE) {
            self.status_message = None;
        }
        self.decide_code_mode();
    }

    /// Enters Code Mode, asks for trust, says why not, or waits for the disk to be read.
    fn decide_code_mode(&mut self) {
        match self.code_mode_check() {
            CodeModeState::Ready => self.enter_code_mode(),
            CodeModeState::Refused(CodeModeRefusal::Untrusted) => {
                if let Some(ws) = &self.workspace {
                    self.code_trust = Some(ws.context.workdir.clone());
                    self.pending_focus = Some(CODE_TRUST_TEXT_KEY);
                }
            }
            CodeModeState::Refused(refusal) => {
                // The agent is the reviewer's to change: the `AI` tab says how, and stays open.
                if refusal.is_assistant_setting() {
                    self.code_mode_note = true;
                    self.show_panel(InspectorTab::Assistant);
                }
                self.status_message = Some(crate::frame_ui::tab_words(&refusal.sentence()));
            }
            CodeModeState::Checking => {
                self.code_wanted = true;
                self.status_message = Some(CHECKING_WORKTREE.to_string());
                // A start that waits for every answer has this one now.
                if self.background.waits() {
                    self.poll_code_disk();
                }
            }
        }
    }

    /// `ga`, the toggle or the palette: Ask → Code once nothing refuses it, Code → Ask at once.
    pub fn toggle_assistant_mode(&mut self) {
        if self.code_mode() {
            self.leave_code_mode();
            self.status_message = Some("Ask: the read-only assistant.".to_string());
            return;
        }
        if !self.app_config.assistant.allow_code_mode {
            self.status_message = Some(crate::frame_ui::tab_words(
                &CodeModeRefusal::NotAllowed.sentence(),
            ));
            return;
        }
        if self
            .assistant_runners
            .is_busy(AssistantMode::ReviewReadOnly)
        {
            self.status_message = Some(
                "The assistant is still answering in Ask mode. Wait for it, or stop it, first."
                    .to_string(),
            );
            return;
        }
        self.decide_code_mode();
    }

    pub(crate) fn enter_code_mode(&mut self) {
        self.code_mode_note = false;
        self.assistant_mode = AssistantMode::Code;
        self.show_panel(InspectorTab::Assistant);
        self.status_message = Some(
            "Code Mode: the agent works in this worktree and asks before every edit, command \
             and web fetch."
                .to_string(),
        );
    }

    /// Why Code Mode cannot run with the assistant as it is set up, when the reviewer asked for
    /// it and that is still so: the backend is not an ACP agent, the agent is not one Code Mode
    /// is offered for, or its command has a switch Code Mode refuses. The `AI` tab says so with a
    /// button to Settings → Assistant ([`render_agent_note`]), until the reviewer changes the
    /// agent.
    pub fn code_agent_note(&self) -> Option<CodeModeRefusal> {
        if !self.code_mode_note
            || self.code_mode()
            || !self.config.target.is_checked_out()
            || !self.app_config.assistant.allow_code_mode
        {
            return None;
        }
        code_mode_agent(&self.app_config.assistant).err()
    }

    /// Settings, opened at the Assistant section: the note's button.
    pub fn open_assistant_settings(&mut self) {
        self.open_settings();
        self.settings.section = crate::settings::SettingsSection::Assistant;
    }

    /// "Trust and start Code Mode": the worktree is recorded as trusted on a thread of its own,
    /// which reads the disk again, and the answer starts Code Mode once nothing refuses it.
    pub fn trust_worktree_for_code_mode(&mut self) {
        let Some(workdir) = self.code_trust.take() else {
            return;
        };
        let Some(file) = self
            .config_paths
            .code_mode_trust_file()
            .map(Path::to_path_buf)
        else {
            self.status_message = Some(
                "There is no state directory to keep the trust in, so Code Mode stays off."
                    .to_string(),
            );
            return;
        };
        let waker = self.repository.waker();
        self.code_disk
            .trust(&workdir, &file, chrono::Utc::now(), move || {
                if let Some(wake) = waker {
                    wake();
                }
            });
        self.code_wanted = true;
        if self.background.waits() {
            self.poll_code_disk();
        }
    }

    /// "Cancel" on the trust question.
    pub fn cancel_code_trust(&mut self) {
        if self.code_trust.take().is_some() {
            self.status_message =
                Some("Code Mode stays off. Nothing was recorded for this worktree.".to_string());
        }
    }

    /// Code Mode is left: back to Ask. Every waiting request is answered `Cancelled`, a running
    /// turn is stopped with the agent and what it started, and the session's allowance for
    /// edits is forgotten. A wish for it that waits for the disk is dropped too, or the answer
    /// would start it over whatever shows by then.
    pub fn leave_code_mode(&mut self) {
        self.code_trust = None;
        if std::mem::take(&mut self.code_wanted)
            && self.status_message.as_deref() == Some(CHECKING_WORKTREE)
        {
            self.status_message = None;
        }
        if !self.code_mode() {
            return;
        }
        self.assistant_mode = AssistantMode::ReviewReadOnly;
        self.assistant_runners.leave_code_mode();
    }

    /// Whether the `[Ask | Code]` toggle is offered: while `[assistant] allow_code_mode` is on
    /// and the review is of the checked-out worktree, in either view.
    pub fn code_mode_offered(&self) -> bool {
        self.app_config.assistant.allow_code_mode && self.config.target.is_checked_out()
    }

    /// The agent of the turn that runs or ran last, as a sentence names it.
    pub fn code_agent_name(&self) -> &'static str {
        agent_in_sentence(self.code_agent)
    }

    /// The agent at work, for a change found on disk now.
    pub(crate) fn agent_at_work(&self) -> Option<&'static str> {
        self.code_assistant.busy.then(|| self.code_agent_name())
    }

    /// The request that waits while its card is not on screen: who asks for what. `None` while
    /// the card shows, which says it itself. Asked after the workspace of the frame was built.
    pub fn request_out_of_sight(&self) -> Option<String> {
        let prompt = self
            .code_assistant
            .waiting_permission()
            .filter(|_| self.code_mode())?;
        let seen = self.permission_card_built.get().is_some() && !self.request_card_covered();
        (!seen).then(|| waiting_sentence(self.code_agent_name(), prompt))
    }

    /// Whether a dialog or a page is over the side panel.
    pub(crate) fn request_card_covered(&self) -> bool {
        self.dialog_open() || self.covers_review()
    }

    /// `gy` or a press on the status bar's line: the side panel's `AI` tab with the keyboard,
    /// where the card is.
    pub fn show_permission_request(&mut self) {
        if !self.code_mode() || self.code_assistant.waiting_permission().is_none() {
            self.status_message = Some("No request of the agent waits for an answer.".to_string());
            return;
        }
        self.close_review_queue_page();
        self.show_inspector_tab(InspectorTab::Assistant);
        self.focus = FocusPane::Inspector;
        self.pending_focus = Some(PERMISSION_CARD_KEY);
    }

    /// Leaves Code Mode, and drops the question or the wish for it, once what it needs no longer
    /// holds: Home over the review, a ref that is browsed, a review that is not of the
    /// checked-out working tree, or the setting turned off. Called every frame.
    pub(crate) fn keep_code_mode_valid(&mut self) -> bool {
        let holds = !self.start_page_open
            && !self.is_read_only_browse()
            && self.app_config.assistant.allow_code_mode
            && !matches!(self.config.target, DiffTarget::Range { .. })
            && self.config.target.is_checked_out();
        if !holds && (self.code_mode() || self.code_wanted || self.code_trust.is_some()) {
            self.leave_code_mode();
            return true;
        }
        false
    }

    /// Starts a Code Mode turn. The runners check once more what refuses it, and the turn's
    /// thread checks the trust file and the worktree's directory.
    pub(crate) fn ask_code(&mut self, question: &str) -> bool {
        if self.assistant_runners.busy_mode().is_some() {
            self.status_message =
                Some("The agent is still answering the previous question.".to_string());
            return false;
        }
        // An older version of one file leaves an agent at work alone, but no question is asked
        // from there: it would be about another text than the agent works on.
        if self.reads_old_version()
            && let CodeModeState::Refused(refusal) = self.code_mode_check()
        {
            self.status_message = Some(crate::frame_ui::tab_words(&refusal.sentence()));
            return false;
        }
        let Some(ws) = &self.workspace else {
            return false;
        };
        let launch = self.turn_launch(ws, self.assistant_context().question(question));
        let code = CodeLaunch {
            browse: self.browse_ref().cloned(),
            trust_file: self
                .config_paths
                .code_mode_trust_file()
                .map(Path::to_path_buf),
        };
        self.code_assistant.begin_turn(question);
        if let Err(e) = self
            .assistant_runners
            .start(AssistantMode::Code, launch, Some(code))
        {
            self.code_assistant.finish(Some(&e));
            return false;
        }
        self.code_agent = code_mode_agent(&self.app_config.assistant).ok();
        // What changed before the agent started is not its doing.
        self.look_at_shown_file(None);
        true
    }

    /// Applies one update of the Code Mode runner.
    pub(crate) fn apply_code_update(&mut self, update: RunnerUpdate) {
        match update {
            RunnerUpdate::Event(event) => {
                if let AssistantEvent::PermissionRequested(prompt) = &event {
                    // The keyboard stays where it is: a key meant for the question box is
                    // typed into it, and the card's keys count only a moment after it is seen
                    // ([`card_built`]).
                    if let Some(status) = waiting_status(self, prompt) {
                        self.status_message = Some(status);
                    }
                }
                self.code_assistant.apply(&event);
                // What the agent did may have changed the file in the pane.
                if matches!(
                    event,
                    AssistantEvent::ToolCallFinished { .. } | AssistantEvent::FilesModified(_)
                ) {
                    self.look_at_shown_file(Some(self.code_agent_name()));
                }
            }
            RunnerUpdate::Finished(result) => {
                self.code_assistant.finish(result.as_ref().err());
                if result.is_err() {
                    self.code_disk.forget();
                }
                self.look_at_shown_file(Some(self.code_agent_name()));
                self.refresh_entries();
                self.status_message = Some(match &result {
                    Ok(summary) => match summary.files_modified.filter(|n| *n > 0) {
                        Some(count) => {
                            format!("Code Mode answered. {}", files_modified_chip(count))
                        }
                        None => "Code Mode answered.".to_string(),
                    },
                    Err(AssistantError::Cancelled) => "Code Mode stopped.".to_string(),
                    Err(e) => format!("Code Mode: {e}"),
                });
            }
        }
    }

    /// `y`, `Y`, `n` or a button of the card: the answer to the request that waits.
    pub fn answer_permission(&mut self, decision: PermissionDecision) {
        let Some(prompt) = self.code_assistant.waiting_permission().cloned() else {
            self.status_message = Some("No request of the agent waits for an answer.".to_string());
            return;
        };
        if decision == PermissionDecision::AllowEditsInRepo && !prompt.session_eligible {
            self.status_message = Some(
                "Allowing edits until you leave this worktree covers only edits of files inside \
                 it. Allow this one once, or reject it."
                    .to_string(),
            );
            return;
        }
        self.code_assistant.resolve_permission(prompt.id, decision);
        if self.focused_pane() == FocusPane::Inspector {
            // The card goes away, and with it what had the keyboard when that was in it. Rune
            // would hand it to a neighbour, where the next key is text.
            self.keyboard_to(FocusPane::Inspector);
        }
        if !self
            .assistant_runners
            .respond_permission(prompt.id, decision)
        {
            self.status_message =
                Some("That request is no longer waiting for an answer.".to_string());
            return;
        }
        self.status_message = Some(format!("{}: {}", decision.outcome_label(), prompt.title));
    }

    /// The files-modified chip of the last turn, when it changed files.
    pub fn code_files_chip(&self) -> Option<usize> {
        self.code_mode()
            .then(|| self.code_assistant.files_modified())
            .flatten()
    }

    /// "Review changes →": Review View, with the mode that shows what the agent changed,
    /// through the guarded switch of the review.
    pub fn review_code_changes(&mut self, tx: Option<&mut Tx>) {
        let target = match self.config.target {
            DiffTarget::CommittedOnly
            | DiffTarget::SingleCommit { .. }
            | DiffTarget::Range { .. } => DiffTarget::BranchAndWorkingTree,
            _ => DiffTarget::UncommittedOnly,
        };
        self.switch_workspace_view(WorkspaceView::Review, tx);
        if self.config.target == target {
            self.request_reload(crate::worker::AfterReload::Reloaded);
        } else if self.config.target.same_review(&target) {
            // Other changes of the same review: the agent goes on.
            self.set_target(target);
        } else {
            self.request_target_switch(target);
        }
    }

    /// Whether `y`, `Y` and `n` answer the request that waits: Code Mode, a request waiting,
    /// and the side panel's `AI` tab has the keyboard.
    pub(crate) fn takes_permission_keys(&self) -> bool {
        self.code_mode()
            && self.panel_shown()
            && self.inspector_tab == InspectorTab::Assistant
            && self.focused_pane() == FocusPane::Inspector
            && self.code_assistant.waiting_permission().is_some()
    }
}

/// What the status bar says when a request starts to wait and its card is on screen. `None`
/// while the tab is not shown: [`AppState::request_out_of_sight`] says it then, for as long as
/// the request waits.
fn waiting_status(s: &AppState, prompt: &PermissionPrompt) -> Option<String> {
    let what = prompt.kind.label();
    if !(s.panel_shown() && s.inspector_tab == InspectorTab::Assistant) {
        return None;
    }
    let session = if prompt.session_eligible {
        format!(" · {ALLOW_EDITS_KEY}: {ALLOW_EDITS_LABEL}")
    } else {
        String::new()
    };
    Some(format!(
        "The agent asks: {what}. {ALLOW_ONCE_KEY}: {ALLOW_ONCE_LABEL}{session} · {REJECT_KEY}: \
         {REJECT_LABEL}"
    ))
}

/// Rune key of the status bar's line about a request whose card is not on screen.
pub const REQUEST_LINE_KEY: &str = "code-request-out-of-sight";

/// The status bar's line about a request whose card is not on screen; a press leads to it.
pub fn render_request_line(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let sentence = s.request_out_of_sight()?;
    let mut line = row()
        .key(REQUEST_LINE_KEY)
        .role("button")
        .label(format!("{sentence}. Go to the request"))
        .px(8.0)
        .py(2.0)
        .gap(8.0)
        .center_y()
        .radius(4.0)
        .fill(theme.warn)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState| st.show_permission_request())
        .child(text(sentence).font(theme.small(kit)).color(theme.bg));
    if !s.request_card_covered() {
        line = line.child(
            text(SHOW_REQUEST_KEYS)
                .font(theme.mono_small(kit))
                .color(theme.bg),
        );
    }
    Some(line)
}

/// The key that leads to the request that waits.
pub const SHOW_REQUEST_KEYS: &str = "gy";

/// After the view is built: the card it showed counts from the first frame that showed it, and
/// one it did not show, or that a dialog or the start page covers or that is in a window off
/// screen or without the keyboard (`uncovered` false), counts again from when it is seen.
pub fn card_built(s: &AppState, uncovered: bool, now: std::time::Instant) {
    let mut arming = s.permission_arming.get();
    match s.permission_card_built.get().filter(|_| uncovered) {
        Some(id) => arming.show(id, now),
        None => arming.hide(),
    }
    s.permission_arming.set(arming);
}

/// The window went off screen (minimised, hidden, covered whole) or came back
/// (`rune::App::on_visibility`). A card off screen is not seen, though the window may still
/// build frames: it counts again from the first frame once the window is back.
/// Every report starts the count again, one that the window shows included.
pub fn window_visibility(s: &mut AppState, visible: bool, _: &mut Tx) {
    s.window_visible = visible;
    hide_card(s);
}

/// The window got or lost the keyboard (`rune::App::on_focus`). While the reviewer is in
/// another application the card is not taken for seen either, and every report starts the
/// count again, one that the window has the keyboard included.
pub fn window_focus(s: &mut AppState, focused: bool, _: &mut Tx) {
    s.window_focused = focused;
    hide_card(s);
}

fn hide_card(s: &AppState) {
    let mut arming = s.permission_arming.get();
    arming.hide();
    s.permission_arming.set(arming);
}

/// The keys of a waiting request: `y` allows it once, `Y` allows edits until the worktree is
/// left, `n` rejects it, once the card has shown for a moment. Asked from the card, while it
/// has the keyboard, and from `handle_key`, while nothing in the side panel does; a key typed
/// into the question box stays text. A held key's auto-repeat (`repeat`) answers nothing.
pub fn permission_key(s: &mut AppState, e: &KeyEvent, repeat: bool) -> bool {
    if e.mods.cmd || e.mods.ctrl || e.mods.alt || !s.takes_permission_keys() {
        return false;
    }
    let Key::Text(t) = &e.key else {
        return false;
    };
    // `gy` goes to the card; it never answers it.
    if s.pending_g && t == "y" {
        return false;
    }
    let decision = match t.as_str() {
        "y" if !e.mods.shift => PermissionDecision::AllowOnce,
        "Y" | "y" => PermissionDecision::AllowEditsInRepo,
        "n" | "N" => PermissionDecision::Reject,
        _ => return false,
    };
    // Taken, so a held answer key types nothing elsewhere either.
    if repeat {
        return true;
    }
    let armed = s.code_assistant.waiting_permission().is_some_and(|prompt| {
        s.permission_arming
            .get()
            .armed(prompt.id, std::time::Instant::now())
    });
    if !armed {
        s.status_message = Some(TOO_SOON_MESSAGE.to_string());
        return true;
    }
    s.answer_permission(decision);
    true
}

/// Whether a key scrolls the trust question's text: Rune scrolls the focused text with it.
fn scrolls_trust_text(key: &Key) -> bool {
    matches!(
        key,
        Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End
    )
}

/// The keys of the trust question while its text has the keyboard: `Enter` or `y` trusts, `Esc`
/// or `n` cancels, the arrows, Page Up and Page Down, Home and End are left to the text's scroll
/// view, and every other key is eaten while it is open.
pub fn trust_key(s: &mut AppState, e: &KeyEvent) -> bool {
    if scrolls_trust_text(&e.key) {
        return false;
    }
    match &e.key {
        Key::Escape => s.cancel_code_trust(),
        Key::Enter => s.trust_worktree_for_code_mode(),
        Key::Text(t) if !e.mods.cmd && !e.mods.ctrl => match t.as_str() {
            "y" => s.trust_worktree_for_code_mode(),
            "n" | "q" => s.cancel_code_trust(),
            _ => {}
        },
        _ => {}
    }
    true
}

/// The keys of the trust question as the window gets them: what its text leaves, or every key
/// when nothing has the keyboard (a press elsewhere took it away). A page key, Home or End gives
/// the text the keyboard (back) and scrolls it here; an arrow is left to Rune, which scrolls the
/// focused text by a line.
pub fn trust_window_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if !scrolls_trust_text(&e.key) {
        return trust_key(s, e);
    }
    // The arrows are declined unchanged: Rune scrolls the focused text with them, and a key
    // that is declined goes on to the window's `handle_key` too, so it must change nothing.
    let scroll: fn(&mut Tx) = match &e.key {
        Key::PageDown => |tx| tx.scroll_page(CODE_TRUST_TEXT_KEY, 1),
        Key::PageUp => |tx| tx.scroll_page(CODE_TRUST_TEXT_KEY, -1),
        Key::Home => |tx| tx.scroll_to_y(CODE_TRUST_TEXT_KEY, 0.0),
        Key::End => |tx| tx.scroll_to_bottom(CODE_TRUST_TEXT_KEY),
        _ => return false,
    };
    tx.focus(CODE_TRUST_TEXT_KEY, false);
    scroll(tx);
    true
}

/// The first row of the `AI` tab: the `[Ask | Code]` toggle and the amber badge in Code Mode, or
/// the `Read-only` badge in either view of a review read from the repository's history.
/// Nothing while Code Mode is not allowed.
pub fn render_mode_row(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if !s.app_config.assistant.allow_code_mode {
        return None;
    }
    let small = theme.small(kit);
    if !s.code_mode_offered() {
        return Some(
            row().key("assistant-mode-row").w_full().child(
                row()
                    .key(READ_ONLY_BADGE_KEY)
                    .label("The assistant is read-only in this review")
                    .px(8.0)
                    .py(2.0)
                    .radius(10.0)
                    .border(1.0, theme.border_subtle)
                    .child(text(READ_ONLY_BADGE).font(small).color(theme.muted)),
            ),
        );
    }
    let code = s.code_mode();
    let segment = |key: &'static str, label: &'static str, on: bool, fill: rune::Color| {
        row()
            .key(key)
            .role("button")
            .label(label)
            .checked(on)
            .px(10.0)
            .py(3.0)
            .cursor(Cursor::Pointer)
            .fill(if on { fill } else { theme.bg })
            .on_press(move |st: &mut AppState| {
                if st.code_mode() != (key == CODE_MODE_CODE_KEY) {
                    st.toggle_assistant_mode();
                }
            })
            .child(
                text(label)
                    .font(small)
                    .color(if on { theme.on_accent } else { theme.muted }),
            )
    };
    let toggle = row()
        .key("assistant-mode-toggle")
        .radius(6.0)
        .clip_rounded(6.0)
        .border(
            1.0,
            if code {
                theme.warn
            } else {
                theme.border_subtle
            },
        )
        .child(segment(CODE_MODE_ASK_KEY, "Ask", !code, theme.accent))
        .child(segment(CODE_MODE_CODE_KEY, "Code", code, theme.warn));
    let mut line = row()
        .key("assistant-mode-row")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(toggle);
    if code {
        line = line.child(
            row()
                .key(CODE_MODE_BADGE_KEY)
                .px(8.0)
                .py(2.0)
                .radius(4.0)
                .fill(theme.warn)
                .child(
                    text(CODE_MODE_BADGE)
                        .font(theme.section_heading(kit))
                        .color(theme.bg),
                ),
        );
    }
    if !code && s.code_disk.is_checking() {
        line = line.child(
            row()
                .key(CODE_MODE_CHECKING_KEY)
                .child(text(CHECKING_WORKTREE).font(small).color(theme.muted)),
        );
    }
    Some(
        line.child(el().grow(1.0))
            .child(text("ga").font(theme.mono_small(kit)).color(theme.muted)),
    )
}

/// The note under the toggle that says why Code Mode cannot run with this agent, with the
/// button that opens Settings at the Assistant section. Nothing while there is no such note
/// ([`AppState::code_agent_note`]).
pub fn render_agent_note(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let refusal = s.code_agent_note()?;
    Some(
        col()
            .key(CODE_AGENT_NOTE_KEY)
            .w_full()
            .gap(6.0)
            .padding(8.0)
            .radius(6.0)
            .border(1.0, theme.warn)
            .child(
                text(crate::frame_ui::tab_words(&refusal.sentence()))
                    .wrap()
                    .w_full()
                    .font(theme.small(kit))
                    .color(theme.ink),
            )
            .child(
                row().child(
                    row()
                        .key(CODE_AGENT_SETTINGS_KEY)
                        .role("button")
                        .label(OPEN_ASSISTANT_SETTINGS)
                        .px(10.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(theme.bg)
                        .border(1.0, theme.border_subtle)
                        .cursor(Cursor::Pointer)
                        .on_press(|st: &mut AppState| st.open_assistant_settings())
                        .child(
                            text(OPEN_ASSISTANT_SETTINGS)
                                .font(theme.small(kit))
                                .color(theme.accent),
                        ),
                ),
            ),
    )
}

fn button(
    key: &'static str,
    label: String,
    fill: rune::Color,
    ink: rune::Color,
    theme: &GuiTheme,
    kit: &Kit,
    decision: PermissionDecision,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.clone())
        .px(10.0)
        .py(4.0)
        .radius(5.0)
        .fill(fill)
        .border(1.0, theme.border_subtle)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.answer_permission(decision))
        .child(text(label).font(theme.small(kit)).color(ink))
}

/// The card of the request that waits: what the agent asks to do, and its answers. It shows
/// above the question box and takes the keyboard only when the reviewer gives it: a click on
/// it, or the side panel's keyboard with nothing in it focused.
pub fn render_permission_card(
    s: &AppState,
    prompt: &PermissionPrompt,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    s.permission_card_built.set(Some(prompt.id));
    let small = theme.small(kit);
    let mut card = col()
        .key(PERMISSION_CARD_KEY)
        .role("dialog")
        .label(format!("The agent asks: {}", prompt.kind.label()))
        .focusable(true)
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(6.0)
        .fill(theme.warn.alpha(0.10))
        .border(1.0, theme.warn)
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
            permission_key(st, e, tx.key_repeat())
        })
        .child(
            row()
                .gap(6.0)
                .child(text("⚠").font(theme.ui_semibold(kit)).color(theme.warn))
                .child(
                    text(format!("The agent asks: {}", prompt.kind.label()))
                        .font(theme.ui_semibold(kit))
                        .color(theme.warn),
                ),
        );
    card = card.child(render_request(s, prompt, theme, kit));
    if s.permission_request_scrolls == Some((prompt.id, true)) {
        card = card.child(
            text(SCROLL_THE_REQUEST)
                .wrap()
                .font(small)
                .color(theme.warn),
        );
    }
    if let Some(change) = &prompt.change {
        if change.shows_text() {
            card = card.child(
                text(AS_THE_AGENT_DESCRIBES_IT)
                    .wrap()
                    .font(small)
                    .color(theme.ink_secondary),
            );
        }
        card = card.child(render_change(prompt.id, change, theme, kit));
        if s.permission_change_scrolls == Some((prompt.id, true)) {
            let mut words = SCROLL_THE_CHANGE.to_string();
            if let Some(left_out) = change.left_out() {
                words = format!("{words} {left_out}");
            }
            card = card.child(text(words).wrap().font(small).color(theme.warn));
        }
    }
    let mut buttons = row().w_full().gap(6.0).flex_wrap().child(button(
        PERMISSION_ALLOW_ONCE_KEY,
        format!("{ALLOW_ONCE_LABEL} ({ALLOW_ONCE_KEY})"),
        theme.accent,
        theme.on_accent,
        theme,
        kit,
        PermissionDecision::AllowOnce,
    ));
    if prompt.session_eligible {
        buttons = buttons.child(button(
            PERMISSION_ALLOW_EDITS_KEY,
            format!("{ALLOW_EDITS_LABEL} ({ALLOW_EDITS_KEY})"),
            theme.bg,
            theme.ink,
            theme,
            kit,
            PermissionDecision::AllowEditsInRepo,
        ));
    }
    buttons = buttons.child(button(
        PERMISSION_REJECT_KEY,
        format!("{REJECT_LABEL} ({REJECT_KEY})"),
        theme.bg,
        theme.crit,
        theme,
        kit,
        PermissionDecision::Reject,
    ));
    card = card.child(buttons);
    if !s.takes_permission_keys() {
        card = card.child(
            text("Press Tab until the side panel has the keyboard to answer with the keys.")
                .wrap()
                .font(small)
                .color(theme.muted),
        );
    }
    card
}

/// What a request is about, as the rows its card builds: one for each line, or more for a line
/// that is very long.
pub(crate) struct RequestRows {
    /// The whole request: what is listed of it depends on more than its title and targets.
    prompt: PermissionPrompt,
    rows: Vec<RequestRow>,
}

struct RequestRow {
    words: String,
    /// It goes on the line of the row above.
    goes_on: bool,
    /// A sentence of GlintDiff's and not the agent's words.
    note: bool,
}

/// The rows for `prompt`, made once for a request and not in every frame.
fn request_rows(s: &AppState, prompt: &PermissionPrompt) -> Rc<RequestRows> {
    let mut kept = s.permission_request_rows.borrow_mut();
    if let Some(rows) = kept.as_ref()
        && rows.prompt == *prompt
    {
        return Rc::clone(rows);
    }
    let mut rows = Vec::new();
    for detail in prompt.details() {
        let note = matches!(detail, Detail::Note(_));
        for mut line in detail.text().split('\n') {
            let mut goes_on = false;
            while let Some((at, _)) = line.char_indices().nth(REQUEST_ROW_CHARS) {
                let (part, rest) = line.split_at(at);
                rows.push(RequestRow {
                    words: part.to_string(),
                    goes_on,
                    note,
                });
                line = rest;
                goes_on = true;
            }
            rows.push(RequestRow {
                words: line.to_string(),
                goes_on,
                note,
            });
        }
    }
    let rows = Rc::new(RequestRows {
        prompt: prompt.clone(),
        rows,
    });
    *kept = Some(Rc::clone(&rows));
    rows
}

/// The title, command, address or names of a request, whole: every line wraps, and what is too
/// tall for the card scrolls.
fn render_request(s: &AppState, prompt: &PermissionPrompt, theme: &GuiTheme, kit: &Kit) -> El {
    let id = prompt.id;
    let request = request_rows(s, prompt);
    let scrolls = s.permission_request_scrolls == Some((id, true));
    let (count, row_theme, row_kit) = (request.rows.len(), theme.clone(), kit.clone());
    let mut area = col()
        .key(permission_request_key(id))
        .role("group")
        .label("What the agent asks for")
        .focusable(scrolls)
        .w_full()
        .max_h(match prompt.change {
            Some(_) => REQUEST_ABOVE_CHANGE_MAX_HEIGHT,
            None => REQUEST_MAX_HEIGHT,
        })
        .clip_rounded(0.0)
        .scroll(ScrollSpec::default())
        .on_scroll_offset_state(move |st: &mut AppState, at: ScrollPos, tx: &mut Tx| {
            note_scrolls(&mut st.permission_request_scrolls, id, at, tx);
        });
    area = area.child(
        col()
            .w_full()
            .growth(crate::views::rows_land_at_once())
            .virtual_rows(
                count,
                theme.mono_small(kit).line_height + 4.0,
                move |_: &AppState, index| {
                    Cow::Owned(format!("code-permission-request-{id}-row-{index}"))
                },
                move |_: &AppState, index| match request.rows.get(index) {
                    Some(row) => request_row(row, &row_theme, &row_kit),
                    None => el(),
                },
            )
            .virtual_rows_version(id),
    );
    kit.scroll_bar(area)
}

fn request_row(of: &RequestRow, theme: &GuiTheme, kit: &Kit) -> El {
    let font = theme.mono_small(kit);
    let mut cells = row().w_full().py(2.0).gap(4.0);
    if of.goes_on {
        cells = cells.child(text("↪").font(font).color(theme.muted));
    }
    cells.child(
        text(of.words.clone())
            .grow(1.0)
            .min_w(0.0)
            .wrap_anywhere()
            .font(if of.note { theme.small(kit) } else { font })
            .color(if of.note { theme.info } else { theme.ink }),
    )
}

/// Keeps whether the scroll view of the request `id` has more than shows.
fn note_scrolls(kept: &mut Option<(u64, bool)>, id: u64, at: ScrollPos, tx: &mut Tx) {
    let scrolls = Some((id, at.max[1] > 0.5));
    if *kept == scrolls {
        tx.live_only();
    } else {
        *kept = scrolls;
    }
}

/// The change a request describes, in the colors of the diff: rows by index, since a card can
/// hold some hundred of them. A long line goes on below, so no part of it is out of sight.
fn render_change(id: u64, change: &Arc<ProposedChange>, theme: &GuiTheme, kit: &Kit) -> El {
    let digits = change
        .rows
        .iter()
        .filter_map(|row| match row {
            ChangeRow::Line(line) => line.number,
            _ => None,
        })
        .max()
        .map_or(0, |number| number.to_string().len());
    let (rows, row_theme, row_kit) = (change.clone(), theme.clone(), kit.clone());
    kit.scroll_bar(
        col()
            .key(permission_change_key(id))
            .role("group")
            .label("The change the agent describes")
            .focusable(true)
            .w_full()
            .max_h(CHANGE_MAX_HEIGHT)
            .radius(4.0)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .clip_rounded(4.0)
            .scroll(ScrollSpec::default())
            .on_scroll_offset_state(move |st: &mut AppState, at: ScrollPos, tx: &mut Tx| {
                note_scrolls(&mut st.permission_change_scrolls, id, at, tx);
            })
            .child(
                col()
                    .w_full()
                    .py(4.0)
                    .growth(crate::views::rows_land_at_once())
                    .virtual_rows(
                        change.rows.len(),
                        theme.mono_small(kit).line_height + 2.0,
                        move |_: &AppState, index| {
                            Cow::Owned(format!("code-permission-change-{id}-row-{index}"))
                        },
                        move |_: &AppState, index| match rows.rows.get(index) {
                            Some(row) => change_row(row, digits, &row_theme, &row_kit),
                            None => el(),
                        },
                    )
                    .virtual_rows_version(id),
            ),
    )
}

fn change_row(change: &ChangeRow, digits: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let sentence = |words: &str, color| {
        row().w_full().px(8.0).py(2.0).child(
            text(words.to_string())
                .grow(1.0)
                .min_w(0.0)
                .wrap_anywhere()
                .font(theme.small(kit))
                .color(color),
        )
    };
    match change {
        ChangeRow::File { path, counts } => {
            let mut heading = row().w_full().px(8.0).py(3.0).gap(6.0).child(
                text(path.clone())
                    .shrink()
                    .min_w(0.0)
                    .wrap_anywhere()
                    .font(theme.mono_small(kit))
                    .color(theme.ink),
            );
            if let Some((added, removed)) = counts {
                heading = heading
                    .child(
                        text(format!("+{added}"))
                            .font(theme.mono_small(kit))
                            .color(theme.add_sign),
                    )
                    .child(
                        text(format!("−{removed}"))
                            .font(theme.mono_small(kit))
                            .color(theme.del_sign),
                    );
            }
            heading
        }
        ChangeRow::Note(words) => sentence(words, theme.info),
        ChangeRow::LeftOut(words) => sentence(words, theme.warn),
        ChangeRow::Gap => row()
            .w_full()
            .px(8.0)
            .child(text("⋯").font(theme.mono_small(kit)).color(theme.muted)),
        ChangeRow::Line(line) => change_line(line, digits, theme, kit),
    }
}

fn change_line(line: &ChangeLine, digits: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let font = theme.mono_small(kit);
    let (sign, bg, emph_bg, sign_color) = match line.kind {
        DiffLineKind::Context => (" ", theme.bg, theme.bg, theme.muted),
        DiffLineKind::Added => ("+", theme.add_bg, theme.add_emph_bg, theme.add_sign),
        DiffLineKind::Deleted => ("-", theme.del_bg, theme.del_emph_bg, theme.del_sign),
    };
    let mut shown = line.text.clone();
    let mut spans: Vec<Span> = line
        .emphasis
        .iter()
        .map(|range| {
            let mut span = Span::new(range.start, range.end);
            span.bg = Some(emph_bg);
            span
        })
        .collect();
    if let Some(cut) = &line.cut {
        let start = shown.len();
        shown.push_str(cut);
        spans.push(Span::new(start, shown.len()).color(theme.warn));
    }
    let code = if spans.is_empty() {
        text(shown)
    } else {
        rich(shown, spans)
    };
    let number = line.number.map(|n| n.to_string()).unwrap_or_default();
    let mut cells = row().w_full().px(8.0).py(1.0).gap(6.0).fill(bg);
    if digits > 0 {
        cells = cells.child(
            text(format!("{number:>digits$}"))
                .font(font)
                .color(theme.muted),
        );
    }
    cells.child(text(sign).font(font).color(sign_color)).child(
        code.grow(1.0)
            .min_w(0.0)
            .wrap_anywhere()
            .font(font)
            .color(theme.ink),
    )
}

/// A request in the transcript: what was asked and how it was answered.
pub fn render_permission_entry(
    idx: usize,
    prompt: &PermissionPrompt,
    decision: Option<PermissionDecision>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let (badge, color, outcome) = match decision {
        None => ("⚠", theme.warn, "waiting for your answer".to_string()),
        Some(decision) if decision.allows() => {
            ("✓", theme.good, decision.outcome_label().to_string())
        }
        Some(decision) => ("✗", theme.crit, decision.outcome_label().to_string()),
    };
    row()
        .key(format!("code-permission-entry-{idx}"))
        .w_full()
        .px(8.0)
        .py(3.0)
        .gap(6.0)
        .radius(10.0)
        .fill(theme.bg)
        .border(1.0, theme.border_subtle)
        .child(text(badge).font(theme.mono_small(kit)).color(color))
        .child(
            col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                text(format!(
                    "{}: {} · {outcome}",
                    prompt.kind.label(),
                    prompt.title
                ))
                .truncate()
                .font(theme.mono_small(kit))
                .color(color),
            ),
        )
}

/// `N files modified · Review changes →`, which opens Review View with what the agent changed.
pub fn render_files_chip(count: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let label = files_modified_chip(count);
    row()
        .key(FILES_CHIP_KEY)
        .role("button")
        .label(label.clone())
        .px(10.0)
        .py(4.0)
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .fill(theme.warn.alpha(0.12))
        .border(1.0, theme.warn)
        .on_press(|st: &mut AppState, tx: &mut Tx| st.review_code_changes(Some(tx)))
        .child(text(label).font(theme.small(kit)).color(theme.warn))
}

/// Mounts the question before a worktree's first use of Code Mode, while it is open.
pub fn mount_trust_dialog(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(workdir) = &s.code_trust else {
        return;
    };
    let small = theme.small(kit);
    let scrim = crate::dialog_ui::scrim("code-trust-scrim", theme);
    // The card is as tall as its text and never taller than the window: the text shrinks into
    // a scroll view of its own, and the heading and buttons stay in view.
    let mut card = col()
        .key(CODE_TRUST_KEY)
        .role("dialog")
        .label("Trust this worktree for Code Mode?")
        .w(600.0)
        .shrink()
        .min_h(0.0)
        .padding(16.0)
        .gap(10.0)
        .radius(9.0)
        .fill(theme.bg)
        .border(1.0, theme.warn)
        // A press on the card gives its text the keyboard back.
        .on_press(|_: &mut AppState, tx: &mut Tx| tx.focus(CODE_TRUST_TEXT_KEY, false))
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, _: &mut Tx| trust_key(st, e))
        .child(
            text("Trust this worktree for Code Mode?")
                .font(theme.ui_semibold(kit))
                .color(theme.warn),
        );
    let mut sentences = col()
        .key(CODE_TRUST_TEXT_KEY)
        .label("What trusting this worktree permits")
        .focusable(true)
        .no_focus_ring()
        .w_full()
        .shrink()
        .min_h(0.0)
        // Room for the scroll bar beside the text.
        .pr(12.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: s.code_trust_opens_at_end,
        });
    let agent = code_mode_agent(&s.app_config.assistant).unwrap_or(CodeAgent::Opencode);
    for (i, sentence) in trust_question(workdir, agent).into_iter().enumerate() {
        sentences = sentences.child(
            text(sentence)
                .wrap()
                .font(if i == 0 {
                    theme.ui_semibold(kit)
                } else {
                    theme.ui(kit)
                })
                .color(if i == 0 {
                    theme.ink
                } else {
                    theme.ink_secondary
                }),
        );
    }
    card = card.child(kit.scroll_bar(sentences)).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(el().grow(1.0))
            .child(
                row()
                    .key(CODE_TRUST_CANCEL_KEY)
                    .role("button")
                    .label(TRUST_CANCEL_LABEL)
                    .px(12.0)
                    .py(5.0)
                    .radius(5.0)
                    .cursor(Cursor::Pointer)
                    .on_press(|st: &mut AppState| st.cancel_code_trust())
                    .child(
                        text(format!("{TRUST_CANCEL_LABEL} (Esc)"))
                            .font(small)
                            .color(theme.muted),
                    ),
            )
            .child(
                row()
                    .key(CODE_TRUST_CONFIRM_KEY)
                    .role("button")
                    .label(TRUST_CONFIRM_LABEL)
                    .px(12.0)
                    .py(5.0)
                    .radius(5.0)
                    .fill(theme.warn)
                    .cursor(Cursor::Pointer)
                    .on_press(|st: &mut AppState| st.trust_worktree_for_code_mode())
                    .child(
                        text(format!("{TRUST_CONFIRM_LABEL} (Enter)"))
                            .font(small)
                            .color(theme.bg),
                    ),
            ),
    );
    let layer = col()
        .key("code-trust-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .pb(24.0)
        .items_center()
        .child(crate::dialog_ui::modal(
            card,
            CODE_TRUST_KEY,
            AppState::cancel_code_trust,
        ));
    overlays.push(scrim);
    overlays.push(layer);
}

/// The worktree a trust question names, for tests and scenes.
pub fn trust_question_for(s: &AppState) -> Option<&PathBuf> {
    s.code_trust.as_ref()
}
