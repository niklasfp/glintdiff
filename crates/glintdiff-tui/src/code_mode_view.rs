//! Code Mode in the `AI` tab, as the terminal draws it: the `[Ask | Code]` toggle and the
//! `Read-only` badge, the question before a worktree's first use, the permission card the
//! agent's requests wait on, the line that leads to it from anywhere else, and the
//! files-modified chip. The same parts and keys as the
//! desktop app's `code_mode_ui.rs`; what is allowed and why comes from
//! `glintdiff_core::assistant::code_mode`.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use glintdiff_core::assistant::code_mode::{
    ALLOW_EDITS_LABEL, ALLOW_ONCE_LABEL, AssistantMode, CHECKING_WORKTREE, CODE_MODE_BADGE,
    CodeAgent, CodeModeFacts, CodeModeRefusal, CodeModeState, DiskAnswer, HELD_KEY_GAP,
    PermissionDecision, PermissionKind, PermissionPrompt, READ_ONLY_BADGE, REJECT_LABEL,
    TOO_SOON_MESSAGE, WorktreePresence, agent_in_sentence, code_mode_agent, code_mode_state,
    files_modified_chip, waiting_sentence,
};
use glintdiff_core::code_mode_trust::{TRUST_CANCEL_LABEL, TRUST_CONFIRM_LABEL, trust_question};
use glintdiff_core::git::DiffTarget;
use glintdiff_core::trusted_worktrees::TrustAnswer;

use crate::mouse::Action;
use std::path::Path;

use crate::state::{AppModel, Effect, FocusPane, InspectorTab, Msg, Overlay, WorkspaceView};

/// The keys of a permission card, in the order its buttons are drawn.
pub const ALLOW_ONCE_KEY: char = 'y';
pub const ALLOW_EDITS_KEY: char = 'Y';
pub const REJECT_KEY: char = 'n';

/// `ga` or the toggle: Ask → Code once nothing refuses it, Code → Ask at once.
pub fn toggle(model: &mut AppModel, effects: &mut Vec<Effect>) {
    if model.code_mode() {
        leave(model, effects);
        model.status_message = Some("Ask: the read-only assistant.".to_string());
        return;
    }
    if !model.config.assistant.allow_code_mode {
        model.status_message = Some(CodeModeRefusal::NotAllowed.sentence().to_string());
        return;
    }
    if model.assistant.busy {
        model.status_message = Some(
            "The assistant is still answering in Ask mode. Wait for it, or stop it with Esc, \
             first."
                .to_string(),
        );
        return;
    }
    effects.push(Effect::CheckCodeMode);
}

/// Whether Code Mode may start here, from what was read of the disk so far
/// ([`AppModel::code_disk`]): nothing is read here.
pub fn state(model: &AppModel) -> CodeModeState {
    let workdir = model.context.workdir.as_path();
    code_mode_state(
        &CodeModeFacts {
            allow_code_mode: model.config.assistant.allow_code_mode,
            target: &model.target,
            browse: model.browse_ref(),
            workdir: Some(workdir),
            worktree: WorktreePresence::Present,
            config: &model.config.assistant,
            trusted: false,
        },
        model.code_disk.facts(workdir),
    )
}

/// [`Effect::CheckCodeMode`]: the answer when the disk has been read, else the reviewer is told
/// it is being read and the answer decides when it comes.
pub fn check_now(model: &mut AppModel) -> Option<Msg> {
    match state(model) {
        CodeModeState::Ready => Some(Msg::CodeModeChecked(None)),
        CodeModeState::Refused(refusal) => Some(Msg::CodeModeChecked(Some(refusal))),
        CodeModeState::Checking => {
            model.code_wanted = true;
            model.status_message = Some(CHECKING_WORKTREE.to_string());
            None
        }
    }
}

/// Keeps what Code Mode needs from the disk read while it is allowed and the review is of the
/// checked-out worktree, on a thread of its own; forgets it otherwise, so it is read again.
/// Called by the runtime before each frame.
pub fn keep_disk(model: &mut AppModel) {
    if !model.config.assistant.allow_code_mode || !model.target.is_checked_out() {
        model.code_wanted = false;
        model.code_disk.keep(None, None, || {});
        return;
    }
    let workdir = model.context.workdir.clone();
    let trust_file = model
        .config_paths
        .code_mode_trust_file()
        .map(Path::to_path_buf);
    model
        .code_disk
        .keep(Some(&workdir), trust_file.as_deref(), || {});
}

/// The disk was read (after the reviewer trusted the worktree, too): Code Mode starts, is
/// refused or asks for trust now if the reviewer asked for it meanwhile.
pub fn disk_answered(model: &mut AppModel, answer: DiskAnswer) {
    if let Some(error) = answer.trust_error {
        model.code_wanted = false;
        model.status_message = Some(format!(
            "Could not record the trust, so Code Mode stays off: {error}"
        ));
        return;
    }
    if !std::mem::take(&mut model.code_wanted) || model.code_mode() {
        return;
    }
    if model.status_message.as_deref() == Some(CHECKING_WORKTREE) {
        model.status_message = None;
    }
    match state(model) {
        CodeModeState::Ready => checked(model, None),
        CodeModeState::Refused(refusal) => checked(model, Some(refusal)),
        CodeModeState::Checking => model.code_wanted = true,
    }
}

/// The trusted worktrees were read, or one was taken off the list: Settings shows them. When
/// one was, what is known of the open worktree's trust is read again, so Code Mode asks its
/// question there the next time.
pub fn trusted_answered(model: &mut AppModel, answer: TrustAnswer, effects: &mut Vec<Effect>) {
    if let Some(row) = answer.stopped {
        if row.open {
            leave(model, effects);
        }
        model.code_wanted = false;
        model.code_disk.keep(None, None, || {});
    }
    show_trusted(model);
}

/// Hands the open Settings dialog the list as it is now; without one, what the last change
/// came to goes to the status line.
pub fn show_trusted(model: &mut AppModel) {
    let list = model.trusted.list().clone();
    if let Overlay::Settings(st) = &mut model.overlay {
        st.set_trusted(list);
    } else if let Some(notice) = list.notice() {
        model.status_message = Some(notice.text.clone());
    }
}

/// What the runtime found about starting Code Mode here.
pub fn checked(model: &mut AppModel, refusal: Option<CodeModeRefusal>) {
    match refusal {
        // What is shown may have changed while the check ran.
        None if !model.target.is_checked_out() => {
            model.status_message = Some(CodeModeRefusal::Snapshot.sentence().to_string());
        }
        None if model.is_read_only_browse() => {
            model.status_message = Some(CodeModeRefusal::BrowsingRevision.sentence().to_string());
        }
        None => {
            model.code_mode_note = false;
            model.assistant_mode = AssistantMode::Code;
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Assistant;
            model.inspector_cursor = 0;
            model.assistant_scroll = 0;
            model.status_message = Some(
                "Code Mode: the agent works in this worktree and asks before every edit, \
                 command and web fetch."
                    .to_string(),
            );
        }
        Some(CodeModeRefusal::Untrusted) => {
            model.overlay = Overlay::CodeModeTrust {
                workdir: model.context.workdir.clone(),
                scroll: 0,
            };
        }
        Some(refusal) => {
            // The agent is the reviewer's to change: the `AI` tab says how, and stays open.
            if refusal.is_assistant_setting() {
                model.code_mode_note = true;
                model.inspector_open = true;
                model.inspector_tab = InspectorTab::Assistant;
            }
            model.status_message = Some(refusal.sentence().to_string());
        }
    }
}

/// Why Code Mode cannot run with the assistant as it is set up, when the reviewer asked for it
/// and that is still so: the backend is not an ACP agent, the agent is not one Code Mode is
/// offered for, or its command has a switch Code Mode refuses. The `AI` tab says so in a note
/// with the way to Settings → Assistant ([`note_rows`]), until the reviewer changes the agent.
pub fn agent_note(model: &AppModel) -> Option<CodeModeRefusal> {
    if !model.code_mode_note
        || model.code_mode()
        || !model.target.is_checked_out()
        || !model.config.assistant.allow_code_mode
    {
        return None;
    }
    code_mode_agent(&model.config.assistant).err()
}

/// The words that take the reviewer from the note to Settings → Assistant.
pub const OPEN_ASSISTANT_SETTINGS: &str = "Open Settings → Assistant (,)";

/// The rows of the `AI` tab's note about Code Mode's agent ([`agent_note`]), wrapped to `width`:
/// the sentence, then the action that opens Settings at the Assistant section.
pub fn note_rows(model: &AppModel, width: usize) -> Vec<(Line<'static>, Vec<Segment>)> {
    let Some(refusal) = agent_note(model) else {
        return Vec::new();
    };
    let t = &model.tui_theme;
    let mut rows: Vec<(Line<'static>, Vec<Segment>)> =
        wrap_words(&refusal.sentence(), width.saturating_sub(2))
            .into_iter()
            .map(|row| {
                let text = format!(" {row}");
                (
                    Line::styled(text.clone(), Style::default().fg(t.warn)),
                    vec![(text, None)],
                )
            })
            .collect();
    let action = format!(" {OPEN_ASSISTANT_SETTINGS} ");
    rows.push((
        Line::from(vec![
            Span::raw(" "),
            Span::styled(
                action.clone(),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
        ]),
        vec![
            (" ".to_string(), None),
            (action, Some(Action::OpenAssistantSettings)),
        ],
    ));
    rows
}

/// `text` in rows of at most `width` columns, broken between words.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let width = width.max(8);
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        if !row.is_empty() && row.width() + 1 + word.width() > width {
            rows.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.push_str(word);
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// Code Mode is left: back to Ask, and the runtime stops what Code Mode started. A Code Mode
/// that was asked for and waits for the disk to be read does not start any more either.
pub fn leave(model: &mut AppModel, effects: &mut Vec<Effect>) {
    if std::mem::take(&mut model.code_wanted)
        && model.status_message.as_deref() == Some(CHECKING_WORKTREE)
    {
        model.status_message = None;
    }
    if !model.code_mode() {
        return;
    }
    model.assistant_mode = AssistantMode::ReviewReadOnly;
    model.inspector_cursor = 0;
    model.assistant_scroll = 0;
    effects.push(Effect::LeaveCodeMode);
}

/// `y`, `Y`, `n` or a button of the card: the answer to the request that waits.
pub fn answer(model: &mut AppModel, decision: PermissionDecision, effects: &mut Vec<Effect>) {
    let Some(prompt) = model.code_assistant.waiting_permission().cloned() else {
        model.status_message = Some("No request of the agent waits for an answer.".to_string());
        return;
    };
    if decision == PermissionDecision::AllowEditsInRepo && !prompt.session_eligible {
        model.status_message = Some(
            "Allowing edits until you leave this worktree covers only edits of files inside it. \
             Allow this one once, or reject it."
                .to_string(),
        );
        return;
    }
    model.code_assistant.resolve_permission(prompt.id, decision);
    model.status_message = Some(format!("{}: {}", decision.outcome_label(), prompt.title));
    effects.push(Effect::RespondPermission {
        id: prompt.id,
        decision,
    });
}

/// After a frame: the card it showed counts from the first frame that showed it, and one it did
/// not show (another tab, a dialog over it, a terminal without the keyboard) counts again from
/// when it is seen.
pub fn card_drawn(model: &mut AppModel, now: std::time::Instant) {
    let visible = model.permission_card_drawn.get().filter(|_| {
        model.terminal_focused
            && matches!(
                model.overlay,
                Overlay::None | Overlay::AssistantPrompt { .. }
            )
    });
    match visible {
        Some(id) => model.permission_arming.show(id, now),
        None => model.permission_arming.hide(),
    }
}

/// The terminal got or lost the keyboard, where it reports that: while the reviewer is in
/// another window the card is not taken for seen, and it counts again from the first frame
/// after the terminal has the keyboard back. Every report starts the count again, one that the
/// terminal has the keyboard included.
pub fn terminal_focus(model: &mut AppModel, focused: bool) {
    model.terminal_focused = focused;
    model.permission_arming.hide();
}

/// `y`, `Y` or `n` on the card: the answer, once the card has shown for a moment; before that
/// the key is held back, so a key typed for something else as the card appears never answers.
/// A key held down answers nothing either: the terminal reports only presses
/// (`KeyEventKind::Press`), and without a protocol that marks repeats a held key's repeats are
/// presses too, so a card's key that comes within [`HELD_KEY_GAP`] of the last one is taken
/// for one.
pub fn key_answer(
    model: &mut AppModel,
    decision: PermissionDecision,
    now: std::time::Instant,
    effects: &mut Vec<Effect>,
) {
    let Some(id) = model
        .code_assistant
        .waiting_permission()
        .map(|prompt| prompt.id)
    else {
        return answer(model, decision, effects);
    };
    let held = model
        .permission_key_at
        .is_some_and(|at| now.saturating_duration_since(at) < HELD_KEY_GAP);
    model.permission_key_at = Some(now);
    if held {
        return;
    }
    if !model.permission_arming.armed(id, now) {
        model.status_message = Some(TOO_SOON_MESSAGE.to_string());
        return;
    }
    answer(model, decision, effects);
}

/// "Review changes →": Review View, with the mode that shows what the agent changed.
pub fn review_changes(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let target = match model.target {
        DiffTarget::CommittedOnly | DiffTarget::SingleCommit { .. } | DiffTarget::Range { .. } => {
            DiffTarget::BranchAndWorkingTree
        }
        _ => DiffTarget::UncommittedOnly,
    };
    model.switch_workspace_view(WorkspaceView::Review, effects);
    if !model.target.same_review(&target) {
        model.request_review_switch(target, None, None, None, effects);
        return;
    }
    // Other changes of the same review: the agent goes on.
    model.target = target;
    model.reload_seq += 1;
    model.reading.ask_to_reread();
    model.status_message = Some("Showing what the Code Mode agent changed.".to_string());
    effects.push(Effect::RequestReload);
}

/// The agent of the turn that runs or ran last, as a sentence names it.
pub fn agent_name(model: &AppModel) -> &'static str {
    agent_in_sentence(model.code_agent)
}

/// The agent at work, for a change found on disk now.
pub fn agent_at_work(model: &AppModel) -> Option<&'static str> {
    model.code_assistant.busy.then(|| agent_name(model))
}

/// Asks the worker whether the file on screen has changed under the reader, once something the
/// agent did may have changed it.
pub fn look_at_shown_file(
    model: &mut AppModel,
    agent: Option<&'static str>,
    effects: &mut Vec<Effect>,
) {
    // A file on its way is looked at once it is there; it may have been read before the change.
    // The look asked for first says who a change is laid on: before the agent started, nobody.
    if model.loading_file {
        model.look_after_load.get_or_insert(agent);
        return;
    }
    if model.shown_version().is_some() && model.repo_target().includes_working_tree() {
        effects.push(Effect::CompareShown { agent });
    }
}

/// The key that leads to the request that waits: `gy`.
pub const SHOW_REQUEST_KEYS: &str = "gy";

/// What the footer says while a request waits and its card is not on screen, whatever else it
/// says: who asks for what, and the way there. `None` while the card shows, which says it
/// itself. Asked after the workspace of the frame was drawn.
pub fn waiting_line(model: &AppModel) -> Option<String> {
    let prompt = model
        .code_assistant
        .waiting_permission()
        .filter(|_| model.code_mode())?;
    let covered = !matches!(
        model.overlay,
        Overlay::None | Overlay::AssistantPrompt { .. }
    );
    if model.permission_card_drawn.get().is_some() && !covered {
        return None;
    }
    let sentence = waiting_sentence(agent_name(model), prompt);
    Some(if covered {
        format!(" ⚠ {sentence} ")
    } else {
        format!(" ⚠ {sentence} · {SHOW_REQUEST_KEYS}: answer ")
    })
}

/// `gy` or a press on the footer's line: the side panel's `AI` tab with the keyboard, where
/// the card is.
pub fn show_request(model: &mut AppModel) {
    if !model.code_mode() || model.code_assistant.waiting_permission().is_none() {
        model.status_message = Some("No request of the agent waits for an answer.".to_string());
        return;
    }
    model.inspector_open = true;
    model.inspector_tab = InspectorTab::Assistant;
    model.focus = FocusPane::Inspector;
    model.assistant_scroll = 0;
}

/// What the status line says when a request starts to wait and its card is on screen: the keys
/// of the answers it may get, "Allow edits until you leave this worktree" only where the call
/// may be allowed so. `None` while the tab is not shown: [`waiting_line`] says it then, for as
/// long as the request waits.
pub fn waiting_status(model: &AppModel, prompt: &PermissionPrompt) -> Option<String> {
    let what = prompt.kind.label();
    if !model.inspector_open || model.inspector_tab != InspectorTab::Assistant {
        return None;
    }
    if model.focus != FocusPane::Inspector {
        return Some(format!(
            "The agent asks: {what}. {SHOW_REQUEST_KEYS}: go to its card in the AI tab."
        ));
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

/// Whether a permission key reaches the card: Code Mode, a request waiting, and the side
/// panel's `AI` tab has the keyboard.
pub fn takes_permission_keys(model: &AppModel) -> bool {
    model.overlay == Overlay::None
        && model.code_mode()
        && model.inspector_open
        && model.focus == FocusPane::Inspector
        && model.inspector_tab == InspectorTab::Assistant
        // A filter of the navigator that still takes what is typed keeps its keys.
        && !model.history.filter_focused
        && !model.branches.filter_focused
        && model.code_assistant.waiting_permission().is_some()
}

/// A piece of a row as wide as its text, and what a press on it does.
pub type Segment = (String, Option<Action>);

/// The decision a key gives, when [`takes_permission_keys`].
pub fn permission_key(ch: char) -> Option<PermissionDecision> {
    match ch {
        ALLOW_ONCE_KEY => Some(PermissionDecision::AllowOnce),
        ALLOW_EDITS_KEY => Some(PermissionDecision::AllowEditsInRepo),
        REJECT_KEY => Some(PermissionDecision::Reject),
        _ => None,
    }
}

/// The first row of the `AI` tab while Code Mode is allowed: the `[Ask | Code]` toggle, or the
/// `Read-only` badge in either view of a review read from the repository's history. `None`
/// while Code Mode is not allowed.
pub fn mode_row(model: &AppModel) -> Option<(Line<'static>, Vec<Segment>)> {
    if !model.config.assistant.allow_code_mode {
        return None;
    }
    let t = &model.tui_theme;
    if !model.code_mode_offered() {
        let badge = format!(" {READ_ONLY_BADGE} ");
        return Some((
            Line::from(vec![
                Span::raw(" "),
                Span::styled(badge.clone(), t.badge_style()),
            ]),
            vec![(" ".to_string(), None), (badge, None)],
        ));
    }
    let code = model.code_mode();
    let segment = |mode: AssistantMode| {
        let label = format!(" {} ", mode.label());
        let style = match (mode, model.assistant_mode == mode) {
            (AssistantMode::Code, true) => Style::default()
                .fg(t.warn)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
            (_, true) => t.badge_style(),
            (_, false) => Style::default().fg(t.muted),
        };
        (label, style)
    };
    let (ask, ask_style) = segment(AssistantMode::ReviewReadOnly);
    let (code_label, code_style) = segment(AssistantMode::Code);
    let mut spans = vec![
        Span::styled(" [", Style::default().fg(t.muted)),
        Span::styled(ask.clone(), ask_style),
        Span::styled("|", Style::default().fg(t.muted)),
        Span::styled(code_label.clone(), code_style),
        Span::styled("]", Style::default().fg(t.muted)),
    ];
    let mut segments = vec![
        (" [".to_string(), None),
        (ask, code.then_some(Action::ToggleAssistantMode)),
        ("|".to_string(), None),
        (code_label, (!code).then_some(Action::ToggleAssistantMode)),
        ("]".to_string(), None),
    ];
    if code {
        let badge = format!(" {CODE_MODE_BADGE} ");
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            badge.clone(),
            Style::default()
                .fg(t.warn)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        ));
        segments.push((" ".to_string(), None));
        segments.push((badge, None));
    } else if model.code_disk.is_checking() {
        let note = format!(" {CHECKING_WORKTREE}");
        spans.push(Span::styled(note.clone(), Style::default().fg(t.muted)));
        segments.push((note, None));
    } else {
        spans.push(Span::styled("  ga", Style::default().fg(t.muted)));
        segments.push(("  ga".to_string(), None));
    }
    Some((Line::from(spans), segments))
}

/// The chip row a Code Mode turn that changed files leaves: the first row the cursor can rest
/// on, `Enter` opens Review View on the changes.
pub fn chip_line(model: &AppModel, count: usize) -> Line<'static> {
    let t = &model.tui_theme;
    Line::from(vec![
        Span::styled(" ◆ ", Style::default().fg(t.warn)),
        Span::styled(
            files_modified_chip(count),
            Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
        ),
    ])
}

/// The rows of the card of the request that waits, pinned above the status line, with the
/// action each row is.
pub fn permission_card(
    model: &AppModel,
    prompt: &PermissionPrompt,
    width: usize,
) -> Vec<(Line<'static>, Option<Action>)> {
    let t = &model.tui_theme;
    let mut rows: Vec<(Line<'static>, Option<Action>)> = Vec::new();
    rows.push((
        Line::from(vec![
            Span::styled(" ⚠ The agent asks: ", Style::default().fg(t.warn)),
            Span::styled(
                prompt.kind.label().to_string(),
                Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
            ),
        ]),
        None,
    ));
    let mut details: Vec<String> = prompt.targets.clone();
    if details.is_empty() || !details.iter().any(|target| prompt.title.contains(target)) {
        details.insert(0, prompt.title.clone());
    }
    // A path keeps its file name when it is cut, a command or an address its start.
    let paths = matches!(
        prompt.kind,
        PermissionKind::Edit
            | PermissionKind::Delete
            | PermissionKind::Move
            | PermissionKind::Read
            | PermissionKind::Search
    );
    let room = width.saturating_sub(3);
    for (i, detail) in details.iter().take(3).enumerate() {
        let is_title = i == 0 && !prompt.targets.iter().any(|target| target == detail);
        let shown = if paths && !is_title {
            glintdiff_core::comment_location::shorten_path(detail, room).into_owned()
        } else {
            clip(detail, room)
        };
        rows.push((
            Line::styled(format!("   {shown}"), Style::default().fg(t.ink)),
            None,
        ));
    }
    let button = |key: char, label: &str, decision: PermissionDecision| {
        (
            Line::from(vec![
                Span::raw("   "),
                Span::styled(
                    format!("[{key}]"),
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    clip(&format!(" {label}"), width.saturating_sub(6)),
                    Style::default().fg(t.ink),
                ),
            ]),
            Some(Action::Permission(decision)),
        )
    };
    rows.push(button(
        ALLOW_ONCE_KEY,
        ALLOW_ONCE_LABEL,
        PermissionDecision::AllowOnce,
    ));
    if prompt.session_eligible {
        rows.push(button(
            ALLOW_EDITS_KEY,
            ALLOW_EDITS_LABEL,
            PermissionDecision::AllowEditsInRepo,
        ));
    }
    rows.push(button(REJECT_KEY, REJECT_LABEL, PermissionDecision::Reject));
    if model.focus != FocusPane::Inspector {
        rows.push((
            Line::styled(
                clip("   Tab to the side panel to answer with the keys.", width),
                Style::default().fg(t.muted),
            ),
            None,
        ));
    }
    rows
}

/// A permission request in the transcript: what was asked and, once answered, the answer.
pub fn permission_entry(
    model: &AppModel,
    prompt: &PermissionPrompt,
    decision: Option<PermissionDecision>,
    width: usize,
) -> Vec<Line<'static>> {
    let t = &model.tui_theme;
    let (mark, style, outcome) = match decision {
        None => (
            " ⚠ ",
            Style::default().fg(t.warn),
            "waiting for you".to_string(),
        ),
        Some(decision) if decision.allows() => (
            " ✓ ",
            Style::default().fg(t.good),
            decision.outcome_label().to_string(),
        ),
        Some(decision) => (
            " ✗ ",
            Style::default().fg(t.muted),
            decision.outcome_label().to_string(),
        ),
    };
    vec![Line::styled(
        clip(
            &format!(
                "{mark}{}: {} · {outcome}",
                prompt.kind.label(),
                prompt.title
            ),
            width,
        ),
        style,
    )]
}

/// How the trust question was drawn: the offset of its text on screen, how far it can scroll,
/// and how many of its rows show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrustDialogDrawn {
    pub scroll: usize,
    pub max_scroll: usize,
    pub page: usize,
}

/// The question before Code Mode first starts in a worktree. Its keys stay on the last rows
/// whatever the size; the text above them scrolls from `scroll` when it does not fit, and the
/// bottom border says which way there is more.
pub fn render_trust_dialog(
    model: &AppModel,
    frame: &mut Frame<'_>,
    area: Rect,
    workdir: &std::path::Path,
    scroll: usize,
) -> TrustDialogDrawn {
    let t = &model.tui_theme;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let agent = code_mode_agent(&model.config.assistant).unwrap_or(CodeAgent::Opencode);
    let sentences = trust_question(workdir, agent);
    let count = sentences.len();
    for (i, sentence) in sentences.into_iter().enumerate() {
        let style = if i == 0 {
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.ink)
        };
        lines.push(Line::styled(sentence, style));
        if i + 1 < count {
            lines.push(Line::raw(""));
        }
    }
    let confirm = format!("Enter: {TRUST_CONFIRM_LABEL}");
    let cancel = format!("Esc: {TRUST_CANCEL_LABEL}");
    const GAP: &str = "    ";
    let confirm_style = Style::default().fg(t.warn).add_modifier(Modifier::BOLD);
    let cancel_style = Style::default().fg(t.ink_secondary);
    let text = Paragraph::new(lines)
        .style(t.surface_style())
        .wrap(Wrap { trim: false });
    // Wide enough at a small terminal that the sentences every agent shares fit above the
    // keys at 80 by 24.
    let width = (area.width.saturating_mul(70) / 100)
        .max(area.width.min(76))
        .min(area.width);
    // Both keys on one row where they fit; else each on a row of its own, `Esc` last, so a
    // narrow terminal never loses the way out.
    let one_row = {
        use unicode_width::UnicodeWidthStr;
        confirm.width() + GAP.len() + cancel.width() <= usize::from(width.saturating_sub(4))
    };
    let key_rows: u16 = if one_row { 1 } else { 2 };
    // The rows the text takes as it is wrapped, word by word, then a blank row and the keys'
    // own rows, and the border: the keys are drawn apart, so they stay on screen however the
    // text wraps or scrolls.
    let text_rows = text.line_count(width.saturating_sub(4).max(1));
    let height = u16::try_from(text_rows)
        .unwrap_or(u16::MAX)
        .saturating_add(3 + key_rows)
        .min(area.height);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .title(" Trust this worktree for Code Mode? ")
        .borders(Borders::ALL)
        .padding(ratatui::widgets::Padding::horizontal(1))
        .style(t.surface_style())
        .border_style(Style::default().fg(t.warn));
    let inner = block.inner(popup);
    // Where the screen is too short for two rows of keys, `Esc` keeps its row and the confirm
    // key goes.
    let key_rows = key_rows.min(inner.height);
    // The text's rows: all of the inside but the keys' rows and the blank row above them,
    // which goes first when the screen is very short.
    let text_height = inner
        .height
        .saturating_sub(if inner.height >= key_rows + 3 {
            key_rows + 1
        } else {
            key_rows
        });
    let page = usize::from(text_height);
    let max_scroll = text_rows.saturating_sub(page);
    let scroll = scroll.min(max_scroll);
    // The hint sits in the bottom border, so the text loses no row to it.
    let block = if max_scroll == 0 {
        block
    } else {
        let hint = if scroll == 0 {
            " ↓ more below: j/k or PgDn to scroll "
        } else if scroll < max_scroll {
            " ↑↓ more above and below: j/k to scroll "
        } else {
            " ↑ more above: k or PgUp to scroll "
        };
        block.title_bottom(Line::styled(hint, Style::default().fg(t.muted)).centered())
    };
    frame.render_widget(block, popup);
    frame.render_widget(
        text.scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)),
        Rect {
            height: text_height,
            ..inner
        },
    );
    model.hits.add(popup, crate::mouse::Hit::Dialog);
    let last = inner.bottom().saturating_sub(1);
    let row = |y: u16| Rect {
        y,
        height: inner.height.min(1),
        ..inner
    };
    if one_row {
        let buttons = Line::from(vec![
            Span::styled(confirm.clone(), confirm_style),
            Span::raw(GAP),
            Span::styled(cancel.clone(), cancel_style),
        ]);
        frame.render_widget(Paragraph::new(buttons).style(t.surface_style()), row(last));
        model.hits.add_segments(
            inner.x,
            last,
            inner.right(),
            &[
                (confirm.as_str(), Some(Action::Confirm)),
                (GAP, None),
                (cancel.as_str(), Some(Action::Cancel)),
            ],
        );
    } else {
        if key_rows == 2 {
            let y = last.saturating_sub(1);
            frame.render_widget(
                Paragraph::new(Line::styled(confirm.clone(), confirm_style))
                    .style(t.surface_style()),
                row(y),
            );
            model.hits.add_segments(
                inner.x,
                y,
                inner.right(),
                &[(confirm.as_str(), Some(Action::Confirm))],
            );
        }
        frame.render_widget(
            Paragraph::new(Line::styled(cancel.clone(), cancel_style)).style(t.surface_style()),
            row(last),
        );
        model.hits.add_segments(
            inner.x,
            last,
            inner.right(),
            &[(cancel.as_str(), Some(Action::Cancel))],
        );
    }
    TrustDialogDrawn {
        scroll,
        max_scroll,
        page,
    }
}

/// Cuts `text` to `max` columns with an ellipsis.
fn clip(text: &str, max: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.width() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}
