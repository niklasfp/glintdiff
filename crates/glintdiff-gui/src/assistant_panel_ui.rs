//! The assistant's panel: a heading, the conversation in a scroll view of its own, the card of
//! a request that waits, and the question box, which with the card's buttons is always in view.
//! The conversation gives way first when the room is short.
//!
//! What the rows are, what a question is about and every sentence comes from
//! `glintdiff_core::assistant::panel`; Code Mode's parts are in `code_mode_ui`, a suggested
//! comment in `suggestion_ui` and the prepared answers in `answer_ui`.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;

use glintdiff_core::assistant::code_mode::{PermissionDecision, code_mode_agent};
use glintdiff_core::assistant::panel::{self, PanelRow, Subject};
use glintdiff_core::assistant::{ChatEntry, ToolStatus};
use glintdiff_core::assistant_setup;
use glintdiff_core::code_mode_trust::asks_and_reads;
use glintdiff_core::workspace_view::InspectorTab;
use rune::{Cursor, El, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Kit, Loader, TextInput};

use crate::code_mode_ui::{self, REQUEST_PARTS};
use crate::focus_ui::TrackedScroll;
use crate::markdown_ui::outline_icon;
use crate::theme::GuiTheme;
use crate::{ASSISTANT_INPUT_KEY, AppState};

/// What the next question is about, above the question box.
pub const ASSISTANT_ABOUT_KEY: &str = "assistant-about";
/// The line under the question box: what the assistant may do and who answers.
pub const ASSISTANT_FOOTER_KEY: &str = "assistant-footer";
/// Who answers, which leads to the assistant's settings.
pub const ASSISTANT_NAME_KEY: &str = "assistant-name";
/// The button of a panel whose assistant is off or not ready.
pub const ASSISTANT_SETUP_KEY: &str = "assistant-set-up";
/// The height a row of the conversation is taken for until it has been laid out.
const ROW_HEIGHT: f32 = 40.0;

/// The scroll view of a conversation: Code Mode's or Ask's. Each has its own, so each keeps its
/// place.
pub const fn conversation_key(code: bool) -> &'static str {
    if code {
        "code-conversation"
    } else {
        "assistant-conversation"
    }
}

/// What the panel remembers of one conversation.
#[derive(Default)]
struct Reading {
    /// The groups of steps the reader opened, by their first step.
    open: BTreeSet<usize>,
    /// Where its scroll view was last reported.
    scroll: TrackedScroll,
    /// Where it goes back to when it is on screen again, when it was not at its end.
    again: Option<f32>,
}

impl Reading {
    fn at_end(&self) -> bool {
        let at = self.scroll.get();
        at.offset[1] >= at.max[1] - 1.0
    }
}

/// What the panel keeps from frame to frame.
#[derive(Default)]
pub struct AssistantPanel {
    ask: Reading,
    code: Reading,
    /// The conversation the frame before showed.
    on_screen: Option<bool>,
    /// The next poll goes to the end of the conversation, which is followed from there.
    to_end: bool,
    /// The next poll stops following the end: a card takes room there.
    hold: bool,
    /// The end was followed when the card came up.
    followed: bool,
    /// The request whose card is on screen and which parts of it are whole in view.
    in_view: Cell<Option<(u64, [bool; REQUEST_PARTS])>>,
    /// The same of what has been whole in view since that card came on screen.
    seen: Cell<Option<(u64, [bool; REQUEST_PARTS])>>,
}

impl AssistantPanel {
    fn of(&self, code: bool) -> &Reading {
        if code { &self.code } else { &self.ask }
    }

    fn of_mut(&mut self, code: bool) -> &mut Reading {
        if code { &mut self.code } else { &mut self.ask }
    }

    /// Where the conversation was last reported to be scrolled.
    pub(crate) fn scroll(&self, code: bool) -> rune::ScrollPos {
        self.of(code).scroll.get()
    }

    /// Another conversation takes the place of this one.
    pub(crate) fn forget(&mut self, code: bool) {
        let reading = self.of_mut(code);
        reading.open.clear();
        reading.again = None;
    }

    /// Opens the steps of Ask that start at `entry`, for a scene.
    pub(crate) fn open_steps(&mut self, entry: usize) {
        self.ask.open.insert(entry);
    }

    /// A card came up. What is read stays where it is, so the end is not followed on.
    pub(crate) fn card_came_up(&mut self) {
        self.hold = true;
    }

    /// The card is gone: the answer goes on, and is followed again if it was before.
    pub(crate) fn card_is_gone(&mut self) {
        self.to_end |= std::mem::take(&mut self.followed);
    }

    /// A part of the card of the request `id` came whole into view, or left it.
    pub(crate) fn note_in_view(&mut self, id: u64, part: usize, whole: bool) {
        let mut parts = self.in_view(id);
        parts[part] = whole;
        self.in_view.set(Some((id, parts)));
    }

    /// No card is on screen.
    pub(crate) fn nothing_in_view(&self) {
        self.in_view.set(None);
    }

    /// The parts of the card of the request `id` that are whole in view.
    pub(crate) fn in_view(&self, id: u64) -> [bool; REQUEST_PARTS] {
        parts_of(&self.in_view, id)
    }

    /// The card of the request `shown` is on screen with nothing over it: what is whole in view
    /// is seen. With no such card nothing was.
    pub(crate) fn note_seen(&self, shown: Option<u64>) {
        self.seen.set(shown.map(|id| {
            let (now, before) = (self.in_view(id), self.seen(id));
            (id, std::array::from_fn(|part| now[part] || before[part]))
        }));
    }

    /// The parts of the card of the request `id` that were whole in view since it came on
    /// screen, also when they were scrolled away since.
    pub(crate) fn seen(&self, id: u64) -> [bool; REQUEST_PARTS] {
        parts_of(&self.seen, id)
    }
}

fn parts_of(kept: &Cell<Option<(u64, [bool; REQUEST_PARTS])>>, id: u64) -> [bool; REQUEST_PARTS] {
    match kept.get() {
        Some((of, parts)) if of == id => parts,
        _ => [false; REQUEST_PARTS],
    }
}

impl AppState {
    /// Whether the panel shows the assistant.
    pub(crate) fn assistant_shown(&self) -> bool {
        self.workspace.is_some()
            && !self.covers_review()
            && self.shows_panel_tab(InspectorTab::Assistant)
    }

    /// The end of the conversation comes into view and is followed: a question was asked.
    pub fn follow_answer(&mut self) {
        self.assistant_panel.to_end = true;
    }

    /// Applies what the panel was asked to scroll, and brings a conversation that is on screen
    /// again back to where it was read. Called by the poll of every frame.
    pub(crate) fn poll_assistant_panel(&mut self, tx: &mut Tx) -> bool {
        let shown = self.assistant_shown().then(|| self.code_mode());
        let panel = &mut self.assistant_panel;
        if panel.on_screen != shown {
            if let Some(left) = panel.on_screen {
                let reading = panel.of_mut(left);
                reading.again = (!reading.at_end()).then(|| reading.scroll.get().offset[1]);
            }
            panel.on_screen = shown;
            if let Some(code) = shown
                && let Some(offset) = panel.of_mut(code).again.take()
            {
                let key = conversation_key(code);
                tx.release_stick_bottom(key);
                tx.scroll_to_instant(key, 0.0, offset);
                panel.to_end = false;
                panel.hold = false;
                return true;
            }
        }
        let Some(code) = shown else {
            // Nobody watched: it opens where it was left, or at its end.
            panel.hold = false;
            if std::mem::take(&mut panel.to_end) {
                let code = self.code_mode();
                self.assistant_panel.of_mut(code).again = None;
            }
            return false;
        };
        let key = conversation_key(code);
        if std::mem::take(&mut panel.hold) {
            panel.followed = panel.of(code).at_end();
            panel.to_end = false;
            tx.release_stick_bottom(key);
            return true;
        }
        if std::mem::take(&mut panel.to_end) {
            tx.scroll_to_bottom_instant(key);
            return true;
        }
        false
    }

    /// Opens or folds the steps that start at `entry`.
    fn toggle_steps(&mut self, entry: usize, tx: &mut Tx) {
        let code = self.code_mode();
        // The line that was pressed stays where it is, also at the end of the conversation.
        tx.release_stick_bottom(conversation_key(code));
        let open = &mut self.assistant_panel.of_mut(code).open;
        if !open.remove(&entry) {
            open.insert(entry);
        }
    }

    /// What keeps the assistant from answering: that it is off, or what its setup lacks.
    fn assistant_problem(&self) -> Option<Option<&'static str>> {
        let config = &self.app_config.assistant;
        if !config.is_enabled() {
            return Some(None);
        }
        assistant_setup::problem_at_a_glance(config).map(Some)
    }

    /// Whether the question box shows. An assistant that is off has none, unless there is text
    /// in it, which is not lost.
    pub(crate) fn assistant_box_shown(&self) -> bool {
        self.app_config.assistant.is_enabled() || !self.assistant_input.text.is_empty()
    }
}

/// The Assistant tab of the side panel, below the row of tabs.
pub fn render_assistant_tab(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let code = s.code_mode();
    let mut pane = col()
        .key("assistant-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .children(heading(s, theme, kit))
        .children(notes(s, theme, kit))
        .child(conversation(s, code, theme, kit));
    // The card stands between the conversation and the question box, which keeps the keyboard
    // if it has it: a key meant for the box never answers the agent.
    if code && let Some(prompt) = s.code_assistant.waiting_permission() {
        pane = pane.child(
            col()
                .w_full()
                .shrink()
                .min_h(0.0)
                .px(12.0)
                .pt(8.0)
                .child(code_mode_ui::render_permission_card(s, prompt, theme, kit)),
        );
    }
    pane.child(composer(s, code, theme, kit))
}

/// The `[Ask | Code]` toggle or the `Read-only` badge, and **Clear**. Nothing when neither has
/// anything to say.
fn heading(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let mode = code_mode_ui::render_mode_row(s, theme, kit);
    let chat = s.shown_assistant();
    let clear = (!chat.entries.is_empty() && !chat.busy).then(|| {
        row()
            .key("assistant-clear")
            .role("button")
            .label("Clear the conversation")
            .px(8.0)
            .py(3.0)
            .radius(5.0)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState| st.clear_assistant())
            .child(
                text("Clear")
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            )
    });
    (mode.is_some() || clear.is_some()).then(|| {
        row()
            .key("assistant-heading")
            .w_full()
            .px(12.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .flex_wrap()
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
            .children(mode)
            .child(el().grow(1.0))
            .children(clear)
    })
}

/// That the panel does not read the older version of the file, and
/// why Code Mode cannot run with this agent once the reviewer asked for it.
fn notes(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let elsewhere = (s.reads_old_version()).then_some(glintdiff_core::refs::VERSION_AI_NOTE);
    let browse = elsewhere.map(|note| {
        text(note)
            .key("assistant-browse-note")
            .w_full()
            .wrap()
            .font(theme.small(kit))
            .color(theme.warn)
    });
    let agent = code_mode_ui::render_agent_note(s, theme, kit);
    (browse.is_some() || agent.is_some()).then(|| {
        col()
            .w_full()
            .px(12.0)
            .pt(8.0)
            .gap(8.0)
            .children(browse)
            .children(agent)
    })
}

/// The conversation, whose rows are built by index for the part in view. It follows an answer
/// that is written until its question is at the top, and holds still from there.
fn conversation(s: &AppState, code: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let chat = s.shown_assistant();
    let reading = s.assistant_panel.of(code);
    let into = reading.scroll.clone();
    let key = conversation_key(code);
    let mut view = col()
        .key(key)
        .role("group")
        .label("Conversation")
        .w_full()
        .grow(1.0)
        .flex_basis(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::stick_bottom())
        .on_scroll_offset(move |at| into.set(at));
    let rows = Rc::new(panel::rows(chat, &reading.open));
    if rows.is_empty() {
        return kit.scroll_bar(view.child(nothing_asked(s, code, theme, kit)));
    }
    let asked = rows.iter().rev().find_map(|row| match row {
        PanelRow::Question { .. } => Some(row.key()),
        _ => None,
    });
    if let Some(asked) = asked {
        view = view.stick_bottom_stop_at(asked, 0.0);
    }
    let keys = Rc::clone(&rows);
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    // While a request waits its card says what is going on.
    let working = chat
        .activity()
        .filter(|_| chat.waiting_permission().is_none());
    let count = rows.len() + usize::from(working.is_some());
    let list = col()
        .w_full()
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            count,
            ROW_HEIGHT,
            move |_: &AppState, at| {
                let key = keys.get(at).map(|row| row.key());
                key.map_or(Cow::Borrowed("assistant-activity"), Cow::Owned)
            },
            move |st: &AppState, at| match rows.get(at) {
                Some(row) => col()
                    .w_full()
                    .px(14.0)
                    .pt(if at == 0 { 12.0 } else { 0.0 })
                    .pb(8.0)
                    .child(panel_row(st, *row, at == 0, &row_theme, &row_kit)),
                None => activity_line(working.unwrap_or_default(), code, &row_theme, &row_kit),
            },
        );
    view = view.child(list);
    kit.scroll_bar(view)
}

/// What the assistant is at, below what it said so far.
fn activity_line(activity: &str, code: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let font = theme.small(kit);
    let color = if code { theme.warn } else { theme.accent };
    row()
        .w_full()
        .px(14.0)
        .pb(12.0)
        .gap(8.0)
        .center_y()
        .child(Loader::new().size(font.size).color(color).build(kit))
        .child(text(activity.to_string()).font(font).color(theme.muted))
}

/// What stands where no question was asked yet: what the assistant is for or, without one, the
/// way to set it up.
fn nothing_asked(s: &AppState, code: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let (title, words) = match s.assistant_problem() {
        Some(None) => (panel::OFF_TITLE.to_string(), panel::OFF_TEXT.to_string()),
        Some(Some(problem)) => (panel::NOT_READY_TITLE.to_string(), problem.to_string()),
        None if code => {
            let agent = code_mode_agent(&s.app_config.assistant).ok();
            let place = s.workspace.as_ref().and_then(|ws| {
                let name = ws.context.workdir.file_name()?;
                Some(name.to_string_lossy().into_owned())
            });
            let place = place.unwrap_or_else(|| "this worktree".to_string());
            (
                format!(
                    "{} can change files in {place}.",
                    agent.map_or("The agent", |agent| agent.name())
                ),
                format!(
                    "{} What it changed is one press away when it is done.",
                    agent.map_or("It asks you before every edit.", asks_and_reads)
                ),
            )
        }
        None => (
            "Ask about what is on screen.".to_string(),
            "An answer names the lines it rests on. A suggested comment stays a suggestion until \
             you add it to the review."
                .to_string(),
        ),
    };
    let set_up = s.assistant_problem().map(|problem| {
        row().pt(6.0).child(set_up_button(
            if problem.is_none() {
                panel::OFF_BUTTON
            } else {
                panel::NOT_READY_BUTTON
            },
            theme,
            kit,
        ))
    });
    col()
        .key("assistant-empty")
        .w_full()
        .px(14.0)
        .py(18.0)
        .gap(6.0)
        .child(
            text(title)
                .wrap()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(words)
                .wrap()
                .font(theme.ui(kit))
                .color(theme.ink_secondary),
        )
        .children(set_up)
}

fn set_up_button(label: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key(ASSISTANT_SETUP_KEY)
        .role("button")
        .focusable(true)
        .press_on_return()
        .label(label)
        .px(12.0)
        .py(5.0)
        .radius(5.0)
        .fill(theme.accent)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState| st.open_assistant_settings())
        .child(text(label).font(theme.small(kit)).color(theme.on_accent))
}

fn panel_row(s: &AppState, of: PanelRow, first: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let chat = s.shown_assistant();
    let entry = |at: usize| chat.entries.get(at);
    match of {
        PanelRow::Question { entry: at } => match entry(at) {
            Some(ChatEntry::User { text, about }) => {
                question(text, about.as_ref(), first, theme, kit)
            }
            _ => el(),
        },
        PanelRow::Answer { entry: at } => match entry(at) {
            Some(ChatEntry::Assistant { text, streaming }) => {
                crate::assistant_ui::render_answer(s, at, text, *streaming, theme, kit)
            }
            _ => el(),
        },
        PanelRow::Steps {
            entry: at,
            count,
            failed,
            running,
            open,
        } => {
            let running = running.and_then(|step| match entry(step) {
                Some(ChatEntry::Tool { summary, .. }) => Some(summary.as_str()),
                _ => None,
            });
            steps_line(
                at,
                panel::steps_label(count, failed),
                running,
                failed > 0,
                open,
                theme,
                kit,
            )
        }
        PanelRow::Step { entry: at } => match entry(at) {
            Some(ChatEntry::Tool {
                summary, status, ..
            }) => step(summary, *status, theme, kit),
            _ => el(),
        },
        PanelRow::Notice { entry: at } => match entry(at) {
            Some(ChatEntry::Notice { text: words }) => text(words.clone())
                .w_full()
                .wrap()
                .font(theme.small(kit))
                .color(theme.warn),
            _ => el(),
        },
        PanelRow::Error { entry: at } => match entry(at) {
            Some(ChatEntry::Error { text: words }) => col()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(6.0)
                .fill(theme.crit.alpha(0.12))
                .child(
                    text(words.clone())
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.crit),
                ),
            _ => el(),
        },
        PanelRow::Request { entry: at, call } => match entry(at) {
            Some(ChatEntry::Permission { prompt, decision }) => {
                let (what, outcome) = panel::request_line(prompt, *decision, call);
                answered_request(&what, &outcome, *decision, theme, kit)
            }
            _ => el(),
        },
        PanelRow::FilesChanged { count, newest, .. } => {
            let label = panel::files_changed_by(count, s.code_agent_name());
            code_mode_ui::render_files_changed(label, newest, theme, kit)
        }
        PanelRow::Suggestion { id } => {
            match chat.proposals.iter().find(|proposal| proposal.id == id) {
                Some(proposal) => crate::suggestion_ui::render_in_panel(s, proposal, theme, kit),
                None => el(),
            }
        }
        PanelRow::Suggested { id } => match chat.answered_suggestion(id) {
            Some(words) => text(words)
                .w_full()
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
            None => el(),
        },
    }
}

/// What stands in the place of a file's name for a question that is about none.
pub(crate) const WHOLE_BRANCH: &str = "The whole branch";

/// What the reviewer asked, with the name of the file it was about. Turns are set apart by a
/// line.
fn question(words: &str, about: Option<&Subject>, first: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let mut line = row().w_full().gap(10.0).child(
        text(words.to_string())
            .grow(1.0)
            .min_w(0.0)
            .wrap_anywhere()
            .font(theme.ui_semibold(kit))
            .color(theme.ink),
    );
    line = line.child(match about {
        Some(about) => text(about.file_name().to_string())
            .max_w(160.0)
            .truncate()
            .help(match &about.place {
                Some(place) => format!("{}, {place}", about.path),
                None => about.path.clone(),
            })
            .font(theme.mono_small(kit))
            .color(theme.muted),
        None => text(WHOLE_BRANCH).font(theme.small(kit)).color(theme.muted),
    });
    if first {
        return line;
    }
    col()
        .w_full()
        .pt(10.0)
        .gap(14.0)
        .child(el().w_full().h(1.0).fill(theme.border_subtle))
        .child(line)
}

/// What the assistant did, as one line that opens. While it works the line names the step that
/// runs, so nothing below moves with every step.
fn steps_line(
    entry: usize,
    label: String,
    running: Option<&str>,
    failed: bool,
    open: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let font = theme.small(kit);
    let mut line = row()
        .key(format!("assistant-steps-line-{entry}"))
        .role("button")
        .label(label.clone())
        .expanded(open)
        .max_w_full()
        .py(2.0)
        .gap(6.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState, tx: &mut Tx| st.toggle_steps(entry, tx))
        .child(
            icon(if open { &FOLD } else { &UNFOLD }, font.size)
                .color(theme.muted)
                .a11y_hidden(),
        )
        .child(
            text(label)
                .font(font)
                .color(if failed { theme.warn } else { theme.muted }),
        );
    if let Some(running) = running {
        line = line.child(
            text(running.replace('\n', " "))
                .shrink()
                .min_w(0.0)
                .truncate()
                .font(theme.mono_small(kit))
                .color(theme.muted),
        );
    }
    line
}

fn step(summary: &str, status: ToolStatus, theme: &GuiTheme, kit: &Kit) -> El {
    let color = match status {
        ToolStatus::Running => theme.warn,
        ToolStatus::Done => theme.muted,
        ToolStatus::Failed => theme.crit,
    };
    let font = theme.mono_small(kit);
    row()
        .w_full()
        .pl(18.0)
        .gap(6.0)
        .child(text(status.badge()).font(font).color(color))
        .child(
            text(summary.to_string())
                .grow(1.0)
                .min_w(0.0)
                .wrap_anywhere()
                .font(font)
                .color(theme.ink_secondary),
        )
}

/// A request that was answered: what was asked for and how it was answered.
fn answered_request(
    what: &str,
    outcome: &str,
    decision: Option<PermissionDecision>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let (mark, color) = match decision {
        None => (&WAITS, theme.warn),
        Some(decision) if decision.allows() => (&DONE, theme.good),
        Some(_) => (&NOT_DONE, theme.muted),
    };
    let font = theme.mono_small(kit);
    row()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .h(font.line_height)
                .center_y()
                .child(icon(mark, font.size + 1.0).color(color).a11y_hidden()),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(what.replace('\n', " "))
                        .truncate()
                        .font(font)
                        .color(theme.ink_secondary),
                )
                .child(
                    text(outcome.to_string())
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        )
}

/// The questions that are one press away, what the next question is about, the question box with
/// its button, and what the assistant may do.
fn composer(s: &AppState, code: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let chat = s.shown_assistant();
    let waits = code && chat.waiting_permission().is_some();
    let mut stack = col()
        .key("assistant-composer")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(7.0);
    if s.assistant_box_shown() {
        // A request comes before the next question: the room is the card's.
        if !waits {
            stack = stack
                .child(quick_questions(s, code, theme, kit))
                .child(about_line(s, theme, kit));
        }
        stack = stack.child(question_box(s, code, chat.busy, theme, kit));
    }
    if !s.app_config.assistant.is_enabled() && s.assistant_box_shown() {
        return stack;
    }
    if !s.app_config.assistant.is_enabled() {
        // The empty panel has the button; a conversation from before still shows, so it is
        // here then.
        if chat.entries.is_empty() {
            return el();
        }
        return stack
            .child(
                text(panel::OFF_TITLE)
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            )
            .child(row().child(set_up_button(panel::OFF_BUTTON, theme, kit)));
    }
    if let Some(Some(problem)) = s.assistant_problem()
        && !chat.entries.is_empty()
    {
        stack = stack
            .child(
                text(problem)
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.warn),
            )
            .child(row().child(set_up_button(panel::NOT_READY_BUTTON, theme, kit)));
    }
    stack
        .child(footer(s, code, theme, kit))
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
}

fn quick_questions(s: &AppState, code: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let ctx = s.assistant_context();
    let busy = s.shown_assistant().busy;
    let ready = s.assistant_problem().is_none();
    let mut pills = row()
        .key("assistant-quick-actions")
        .w_full()
        .gap(6.0)
        .flex_wrap();
    for &action in s.quick_actions() {
        let available = ready && !busy && action.prompt(&ctx).is_some();
        let ink = match (available, code) {
            (false, _) => theme.muted,
            (true, true) => theme.warn,
            (true, false) => theme.ink_secondary,
        };
        pills = pills.child(
            row()
                .key(format!("assistant-quick-{}", action.key()))
                .role("button")
                .max_w_full()
                .label(action.label())
                .disabled(!available)
                .px(10.0)
                .py(3.0)
                .radius(12.0)
                .border(1.0, theme.border_subtle)
                .cursor(if available {
                    Cursor::Pointer
                } else {
                    Cursor::Default
                })
                .on_press(move |st: &mut AppState| st.run_assistant_quick_action(action))
                .child(
                    text(action.label())
                        .min_w(0.0)
                        .truncate()
                        .font(theme.small(kit))
                        .color(ink),
                ),
        );
    }
    pills
}

/// The file in the pane and the hunk or line in it, which go along with the next question.
fn about_line(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let about = Subject::of(&s.assistant_context());
    let font = theme.small(kit);
    let words = match &about {
        Some(Subject {
            path,
            place: Some(place),
        }) => format!("The question is about {path}, {place}"),
        Some(Subject { path, place: None }) => format!("The question is about {path}"),
        None => "The question is about the whole branch".to_string(),
    };
    let mut line = row()
        .key(ASSISTANT_ABOUT_KEY)
        .role("group")
        .label(words.clone())
        .help(words)
        .w_full()
        .gap(6.0)
        .center_y()
        .child(icon(&FILE, font.size).color(theme.muted).a11y_hidden());
    match about {
        Some(about) => {
            line = line.child(
                text(about.file_name().to_string())
                    .shrink()
                    .min_w(0.0)
                    .truncate()
                    .font(theme.mono_small(kit))
                    .color(theme.ink_secondary),
            );
            if let Some(place) = about.place {
                line = line.child(text(place).font(font).color(theme.muted));
            }
        }
        None => {
            line = line.child(text(WHOLE_BRANCH).font(font).color(theme.muted));
        }
    }
    line
}

fn question_box(s: &AppState, code: bool, busy: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let button = |key: &'static str, label: &'static str, words: &'static str, ink| {
        row()
            .key(key)
            .role("button")
            .label(label)
            .px(8.0)
            .py(2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .child(text(words).font(theme.small(kit)).color(ink))
    };
    let trailing = if busy {
        button("assistant-stop", "Stop the answer", "Stop", theme.crit)
            .border(1.0, theme.crit.alpha(0.5))
            .on_press(|st: &mut AppState| st.cancel_assistant())
    } else {
        let empty = s.assistant_input.text.trim().is_empty();
        let ink = if empty { theme.muted } else { theme.accent };
        button("assistant-send", "Ask", "Ask", ink)
            .on_press(|st: &mut AppState| st.submit_assistant_input())
    };
    let input = TextInput::new(&s.assistant_input)
        .label(if code {
            "Ask the Code Mode agent"
        } else {
            "Ask the review assistant"
        })
        .placeholder(if code {
            "Ask for a change"
        } else {
            "Ask about it"
        })
        .width(None)
        .trailing(trailing)
        .on_edit(|st: &mut AppState| &mut st.assistant_input)
        .on_submit(|st: &mut AppState, _| st.submit_assistant_input())
        .build(kit);
    col().key(ASSISTANT_INPUT_KEY).w_full().child(input)
}

/// What the assistant may do, and who answers.
fn footer(s: &AppState, code: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let edits_allowed = s.assistant_runners.code.edits_allowed();
    let may_do = panel::may_do(s.assistant_mode, edits_allowed);
    let name = s.app_config.assistant.summary();
    let font = theme.small(kit);
    let ink = if code { theme.warn } else { theme.muted };
    row()
        .key(ASSISTANT_FOOTER_KEY)
        .role("group")
        .label(format!("{may_do}. {name} answers."))
        .w_full()
        .gap(6.0)
        .child(
            row().h(font.line_height).center_y().child(
                icon(if code { &PEN } else { &LOCK }, font.size)
                    .color(ink)
                    .a11y_hidden(),
            ),
        )
        .child(
            text(may_do)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(font)
                .color(ink),
        )
        .child(
            row()
                .key(ASSISTANT_NAME_KEY)
                .role("button")
                .label(format!("{name}: open the assistant's settings"))
                .help("Open the assistant's settings")
                .max_w(150.0)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| st.open_assistant_settings())
                .child(
                    text(name)
                        .min_w(0.0)
                        .truncate()
                        .font(font)
                        .color(theme.ink_secondary),
                ),
        )
}

static UNFOLD: rune::Icon = outline_icon!(
    "glintdiff-steps-unfold",
    r#"<path d="M6 3.5L10.5 8L6 12.5"/>"#
);
static FOLD: rune::Icon = outline_icon!(
    "glintdiff-steps-fold",
    r#"<path d="M3.5 6L8 10.5L12.5 6"/>"#
);
static DONE: rune::Icon = outline_icon!(
    "glintdiff-request-done",
    r#"<path d="M3 8.5L6.5 12L13 4.5"/>"#
);
static NOT_DONE: rune::Icon = outline_icon!(
    "glintdiff-request-not-done",
    r#"<path d="M4 4L12 12"/><path d="M12 4L4 12"/>"#
);
/// A clock: the request waits behind another.
static WAITS: rune::Icon = outline_icon!(
    "glintdiff-request-waits",
    r#"<circle cx="8" cy="8" r="6.25"/><path d="M8 4.5V8L10.5 9.5"/>"#
);
/// A page with a folded corner.
static FILE: rune::Icon = outline_icon!(
    "glintdiff-assistant-file",
    r#"<path d="M3.25 1.75H9.75L12.75 4.75V14.25H3.25Z"/><path d="M9.75 1.75V4.75H12.75"/>"#
);
static LOCK: rune::Icon = outline_icon!(
    "glintdiff-assistant-lock",
    r#"<rect x="3" y="7" width="10" height="7" rx="1.25"/><path d="M5.25 7V4.75A2.75 2.75 0 0 1 10.75 4.75V7"/>"#
);
static PEN: rune::Icon = outline_icon!(
    "glintdiff-assistant-pen",
    r#"<path d="M10.75 2.5L13.5 5.25L5.5 13.25H2.75V10.5Z"/><path d="M9 4.25L11.75 7"/>"#
);
