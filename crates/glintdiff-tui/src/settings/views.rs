//! Review Queue views section of the terminal Settings modal.
//!
//! Rows, sentences and what an action may change come from
//! `glintdiff_core::review_queue::view_settings`, shared with the desktop app. The views are
//! `[[review_queue.views]]` of the Settings draft: every action here changes the draft, Save
//! writes it and Cancel drops it. A view is added or edited in two prompts, its name and then
//! its query; the query prompt says as it is typed what the query does or what is wrong with
//! it, with the term it is about marked. Before the views, two rows turn the queue on or off
//! and set how old a listing may get. After them, one row sets the view the desktop app's Home
//! opens on.

use glintdiff_core::config::{
    MAX_REVIEW_QUEUE_REFRESH_MINUTES, MIN_REVIEW_QUEUE_REFRESH_MINUTES, ReviewQueueConfig,
};
use glintdiff_core::review_queue::QueueView;
use glintdiff_core::review_queue::filters::Listed;
use glintdiff_core::review_queue::view_settings::{
    ABOUT, ADD_VIEW, BUILTIN_NOTE, HEADING, HOME_HEADING, HOME_VIEW_HINT, HOME_VIEW_TITLE,
    NAME_HINT, QUERY_HINT, QueryCheck, RESTORE_BUILTINS, ViewForm, ViewRow, check_query,
    follow_home_view, home_view_label, rows, step_home_view, uses_builtins,
};
use glintdiff_core::settings_changes::SettingId;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{
    CURSOR_MARK, SettingsEditTarget, SettingsOverlayState, SettingsSection, SettingsTextEdit,
};
use crate::filter_help::{FilterHelp, TYPING_HINT};
use crate::state::Msg;
use crate::theme::TuiTheme;

/// What the cursor rests on in the section: the queue's switch or refresh age, a view, one of
/// the two actions after the views, or the view Home opens on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCursor {
    /// Whether the Review Queue is on.
    QueueEnabled,
    /// How old a listing may get before it is fetched again.
    QueueRefresh,
    Row(usize),
    Add,
    Restore,
    /// The view the desktop app's Home opens on.
    HomeView,
}

impl ViewCursor {
    /// The setting of a row that is one value: the queue's switch and refresh age, and
    /// the view Home opens on. `None` on a view, Add and Restore.
    pub fn row_setting(self) -> Option<SettingId> {
        match self {
            Self::QueueEnabled => Some(SettingId::ReviewQueueEnabled),
            Self::QueueRefresh => Some(SettingId::ReviewQueueRefresh),
            Self::HomeView => Some(SettingId::ReviewQueueHomeView),
            _ => None,
        }
    }
}

/// The keys of the section, under the views.
const KEYS: &str = "Enter: edit · J/K: move · d: remove";

/// The heading of the queue's own rows, and what the queue is.
const QUEUE_HEADING: &str = "Review Queue";
const QUEUE_ABOUT: &str = "Open pull requests that wait for you, across repositories (Q)";
const QUEUE_ENABLED_TITLE: &str = "Review Queue";
const QUEUE_ENABLED_HINT: &str = "Asks GitHub with your gh login; off deletes the kept listing";
const QUEUE_REFRESH_TITLE: &str = "Refresh after";
const QUEUE_REFRESH_HINT: &str =
    "←/→ to change · a view older than this is fetched again when shown";

/// Rows before the views: the queue's switch and its refresh age.
pub(super) const QUEUE_ROWS: usize = 2;

/// Rows the cursor can rest on: the switch and the refresh age, every view, then Add and
/// Restore, then the view Home opens on.
pub(super) fn row_count(queue: &ReviewQueueConfig) -> usize {
    QUEUE_ROWS + rows(&queue.views).len() + 3
}

/// The setting shown at `index` of the section: the switch, the refresh age, the views as one
/// setting on the Add row, and the view Home opens on.
pub(super) fn setting_at(queue: &ReviewQueueConfig, index: usize) -> Option<SettingId> {
    match index {
        0 => return Some(SettingId::ReviewQueueEnabled),
        1 => return Some(SettingId::ReviewQueueRefresh),
        _ => {}
    }
    let count = QUEUE_ROWS + rows(&queue.views).len();
    match index.checked_sub(count)? {
        0 => Some(SettingId::ReviewQueueViews),
        2 => Some(SettingId::ReviewQueueHomeView),
        _ => None,
    }
}

impl SettingsOverlayState {
    /// What the cursor rests on, when the views section is active.
    pub fn view_cursor(&self) -> Option<ViewCursor> {
        if self.section != SettingsSection::QueueViews {
            return None;
        }
        let count = QUEUE_ROWS + rows(&self.draft.review_queue.views).len();
        match self.field_index {
            0 => Some(ViewCursor::QueueEnabled),
            1 => Some(ViewCursor::QueueRefresh),
            index if index < count => Some(ViewCursor::Row(index - QUEUE_ROWS)),
            index if index == count => Some(ViewCursor::Add),
            index if index == count + 1 => Some(ViewCursor::Restore),
            index if index == count + 2 => Some(ViewCursor::HomeView),
            _ => None,
        }
    }

    fn view_under_cursor(&self) -> Option<usize> {
        match self.view_cursor()? {
            ViewCursor::Row(index) => Some(index),
            _ => None,
        }
    }

    /// `Enter` in the section: edits the view under the cursor, starts a new one, or brings
    /// the built-in views back. Returns whether the draft changed.
    pub fn activate_view(&mut self) -> bool {
        match self.view_cursor() {
            Some(ViewCursor::Row(index)) => {
                if self.views.begin_edit(&self.draft.review_queue.views, index) {
                    self.editing = Some(self.view_name_prompt());
                }
                false
            }
            Some(ViewCursor::Add) => {
                if self.views.draft.editing.is_some() {
                    self.views.begin_add();
                }
                self.editing = Some(self.view_name_prompt());
                false
            }
            Some(ViewCursor::Restore) => {
                let before = self.draft.review_queue.views.clone();
                let restored = self
                    .views
                    .restore_builtins(&mut self.draft.review_queue.views);
                self.views_changed_from(&before);
                // The rows after the views moved with the list: the cursor stays on Restore.
                self.field_index = QUEUE_ROWS + rows(&self.draft.review_queue.views).len() + 1;
                restored
            }
            Some(ViewCursor::QueueEnabled | ViewCursor::QueueRefresh | ViewCursor::HomeView) => {
                self.step_queue_row(1)
            }
            None => false,
        }
    }

    /// `←` / `→` (and `Enter`) on a row that steps: the queue on or off, its refresh age a
    /// minute shorter or longer, the view Home opens on the one before or after. Returns
    /// whether the draft changed.
    pub fn step_queue_row(&mut self, delta: i32) -> bool {
        let cursor = self.view_cursor();
        let queue = &mut self.draft.review_queue;
        match cursor {
            Some(ViewCursor::QueueEnabled) => {
                queue.enabled = !queue.enabled;
                true
            }
            Some(ViewCursor::QueueRefresh) => {
                let before = queue.refresh_after_minutes;
                let next = i64::from(before) + i64::from(delta);
                queue.refresh_after_minutes = next.clamp(
                    i64::from(MIN_REVIEW_QUEUE_REFRESH_MINUTES),
                    i64::from(MAX_REVIEW_QUEUE_REFRESH_MINUTES),
                ) as u32;
                queue.refresh_after_minutes != before
            }
            Some(ViewCursor::HomeView) => {
                let next = step_home_view(&queue.home_view, &queue.views, delta >= 0);
                let changed = next != queue.home_view;
                queue.home_view = next;
                changed
            }
            _ => false,
        }
    }

    /// The views of the draft changed from `before`: the view Home opens on
    /// follows a rename and is let go of with its view.
    fn views_changed_from(&mut self, before: &[QueueView]) {
        let queue = &mut self.draft.review_queue;
        follow_home_view(&mut queue.home_view, before, &queue.views);
    }

    /// `J` / `K` on a view: moves it down or up, and the cursor with it. Returns whether the
    /// draft changed.
    pub fn move_view(&mut self, delta: isize) -> bool {
        let Some(index) = self.view_under_cursor() else {
            return false;
        };
        let moved = self
            .views
            .move_by(&mut self.draft.review_queue.views, index, delta);
        if moved {
            self.field_index = self.field_index.saturating_add_signed(delta);
        }
        moved
    }

    /// `d` on a view: removes it from the draft. `None` when the cursor is on Add or Restore,
    /// where `d` does nothing (`D` resets the section and Restore brings the built-in views back).
    pub fn remove_view(&mut self) -> Option<bool> {
        let index = self.view_under_cursor()?;
        let before = self.draft.review_queue.views.clone();
        let removed = self.views.remove(&mut self.draft.review_queue.views, index);
        self.views_changed_from(&before);
        // After the last view the cursor goes to the one above it, not onto Add.
        let count = rows(&self.draft.review_queue.views).len();
        if removed && index >= count {
            self.field_index = QUEUE_ROWS + count.saturating_sub(1);
        }
        self.clamp_field_index();
        Some(removed)
    }

    /// The prompt of the name of the view being added or edited.
    fn view_name_prompt(&self) -> SettingsTextEdit {
        SettingsTextEdit {
            label: format!("{} · Name", self.views.draft_title()),
            hint: NAME_HINT.to_string(),
            buffer: self.views.draft.name.clone(),
            target: SettingsEditTarget::QueueViewName,
        }
    }

    /// The query of the view being added or edited is what is typed.
    pub(crate) fn types_view_query(&self) -> bool {
        self.editing
            .as_ref()
            .is_some_and(|edit| edit.target == SettingsEditTarget::QueueViewQuery)
    }

    /// A key in the query prompt that its list of what can be typed takes: `?` lists every
    /// filter, `Tab` completes, the arrows and `Enter` choose and take, and `Esc` closes the
    /// list alone. Returns whether it was one.
    pub(crate) fn query_help_key(&mut self, msg: &Msg) -> bool {
        if !self.types_view_query() {
            return false;
        }
        let help = &mut self.query_help;
        let written = match msg {
            Msg::OverlayTab => help.complete(),
            Msg::OverlayConfirm if help.has_chosen() => help.take(None),
            Msg::OverlayCancel if help.is_open() => {
                help.close();
                None
            }
            Msg::MoveDown | Msg::MoveUp if help.is_open() => {
                help.step(matches!(msg, Msg::MoveDown));
                None
            }
            Msg::OverlayChar('?') if help.asks_here() => {
                help.ask();
                None
            }
            _ => return false,
        };
        if let (Some(text), Some(edit)) = (written, &mut self.editing) {
            edit.buffer = text;
        }
        true
    }

    /// The query may have changed: works out what can be typed next, for a queue that holds
    /// `listed`, or that no query is typed any more.
    pub(crate) fn follow_view_query(&mut self, listed: Option<&Listed>) {
        match (&self.editing, listed) {
            (Some(edit), Some(listed)) => self.query_help.follow(&edit.buffer, listed),
            _ => self.query_help = FilterHelp::default(),
        }
    }

    /// The prompt of the query of the view being added or edited.
    fn view_query_prompt(&self) -> SettingsTextEdit {
        SettingsTextEdit {
            label: format!("{} · Query", self.views.draft_title()),
            hint: QUERY_HINT.to_string(),
            buffer: self.views.draft.query.clone(),
            target: SettingsEditTarget::QueueViewQuery,
        }
    }

    /// `Enter` in the name prompt: a name that can be used goes on to the query prompt; one
    /// that cannot keeps the prompt open with the reason.
    pub(super) fn commit_view_name(&mut self, edit: SettingsTextEdit, value: String) {
        self.views.draft.name = value.clone();
        let problem = self.views.name_refusal(&self.draft.review_queue.views);
        self.editing = Some(match problem {
            Some(problem) => SettingsTextEdit {
                hint: problem,
                buffer: value,
                ..edit
            },
            None => self.view_query_prompt(),
        });
    }

    /// `Enter` in the query prompt: adds or updates the view. A query that is refused keeps the
    /// prompt open with the reason; a name taken meanwhile goes back to the name prompt. A new
    /// view is added at the end, and the cursor goes to it.
    pub(super) fn commit_view_query(&mut self, edit: SettingsTextEdit, value: String) {
        self.views.draft.query = value.clone();
        let adding = self.views.draft.editing.is_none();
        let before = self.draft.review_queue.views.clone();
        if self.views.submit(&mut self.draft.review_queue.views) {
            self.views_changed_from(&before);
            if adding {
                self.field_index = QUEUE_ROWS + rows(&self.draft.review_queue.views).len() - 1;
            }
            return;
        }
        let reason = self
            .views
            .notice
            .as_ref()
            .map_or_else(|| QUERY_HINT.to_string(), |notice| notice.text.clone());
        // What is typed is judged as it stands now.
        self.query_help.close();
        self.editing = Some(
            if self
                .views
                .name_refusal(&self.draft.review_queue.views)
                .is_some()
            {
                SettingsTextEdit {
                    hint: reason,
                    ..self.view_name_prompt()
                }
            } else {
                SettingsTextEdit {
                    hint: reason,
                    buffer: value,
                    ..edit
                }
            },
        );
    }
}

/// What the query prompt says under what is typed: the hint while it is empty, else what the
/// query does or what is wrong with it. The second value says whether it is a problem.
pub(super) fn query_prompt_hint(
    st: &SettingsOverlayState,
    edit: &SettingsTextEdit,
) -> (String, bool) {
    let buffer = edit.buffer.as_str();
    // `Enter` refused this very text.
    if edit.hint != QUERY_HINT && st.views.draft.query == buffer {
        return (
            match st.query_help.sentence(true) {
                Some(sentence) => format!("The query cannot be used: {sentence}"),
                None => edit.hint.clone(),
            },
            true,
        );
    }
    if buffer.trim().is_empty() {
        return (format!("{QUERY_HINT} · {TYPING_HINT}"), false);
    }
    if st.query_help.is_unfinished() {
        return (TYPING_HINT.to_string(), false);
    }
    if let Some(sentence) = st.query_help.sentence(true) {
        return (sentence, true);
    }
    let check = check_query(buffer);
    (check.sentence().to_string(), check.problem().is_some())
}

/// The query being typed, with the term a problem is about marked.
pub(super) fn query_prompt_spans<'a>(
    st: &SettingsOverlayState,
    buffer: &str,
    theme: &TuiTheme,
) -> Vec<Span<'a>> {
    let typed = Style::default().fg(theme.ink).add_modifier(Modifier::BOLD);
    match check_query(buffer) {
        QueryCheck::Problem(problem)
            if !buffer.trim().is_empty() && !st.query_help.is_unfinished() =>
        {
            let (before, marked, after) = problem.split(buffer);
            vec![
                Span::styled(before.to_string(), typed),
                Span::styled(
                    marked.to_string(),
                    typed.fg(theme.crit).add_modifier(Modifier::UNDERLINED),
                ),
                Span::styled(after.to_string(), typed),
            ]
        }
        _ => vec![Span::styled(buffer.to_string(), typed)],
    }
}

/// Appends the section body: the queue's switch and refresh age, the views with what each is,
/// the keys, Add, Restore, the view Home opens on, what the last action did, and what a view
/// is.
pub(super) fn push_lines<'a>(
    lines: &mut Vec<Line<'a>>,
    queue: &ReviewQueueConfig,
    form: &ViewForm,
    field_index: usize,
    theme: &TuiTheme,
    field_row: &dyn Fn(usize, &str, String, &str) -> Line<'a>,
) {
    let muted = Style::default().fg(theme.muted);
    let heading = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let rows = rows(&queue.views);

    lines.push(Line::from(vec![
        Span::styled(format!("   {QUEUE_HEADING}"), heading),
        Span::styled(format!("  {QUEUE_ABOUT}"), muted),
    ]));
    lines.push(field_row(
        0,
        QUEUE_ENABLED_TITLE,
        if queue.enabled {
            "[✓] On".to_string()
        } else {
            "[ ] Off".to_string()
        },
        QUEUE_ENABLED_HINT,
    ));
    lines.push(field_row(
        1,
        QUEUE_REFRESH_TITLE,
        format!("‹ {} min ›", queue.refresh_after_minutes),
        QUEUE_REFRESH_HINT,
    ));
    lines.push(Line::raw(""));

    let first = QUEUE_ROWS;
    lines.push(Line::styled(format!("   {HEADING}"), heading));
    if uses_builtins(&queue.views) {
        lines.push(Line::styled(format!("   {BUILTIN_NOTE}"), muted));
    }
    for row in &rows {
        lines.push(view_line(row, first + row.index == field_index, theme));
        lines.push(Line::styled(
            format!("       {}", row.query),
            Style::default().fg(theme.ink_secondary),
        ));
        for problem in row.problems() {
            lines.push(Line::styled(
                format!("     ! {problem}"),
                Style::default().fg(theme.crit),
            ));
        }
    }
    lines.push(Line::styled(format!("     {KEYS}"), muted));
    lines.push(Line::raw(""));

    let draft = &form.draft;
    let add_hint = if draft.is_blank() || draft.editing.is_some() {
        "a name, then a query".to_string()
    } else {
        format!("continues with {}", draft.name)
    };
    lines.push(field_row(
        first + rows.len(),
        ADD_VIEW,
        "[Enter]".to_string(),
        &add_hint,
    ));
    lines.push(field_row(
        first + rows.len() + 1,
        RESTORE_BUILTINS,
        "[Enter]".to_string(),
        if uses_builtins(&queue.views) {
            "they are the ones shown"
        } else {
            "your views are removed from the draft"
        },
    ));

    // The view the desktop app's Home opens on.
    lines.push(Line::raw(""));
    lines.push(Line::styled(format!("   {HOME_HEADING}"), heading));
    lines.push(field_row(
        first + rows.len() + 2,
        HOME_VIEW_TITLE,
        format!("‹ {} ›", home_view_label(&queue.home_view, &queue.views)),
        HOME_VIEW_HINT,
    ));

    if let Some(notice) = &form.notice {
        lines.push(Line::raw(""));
        let (mark, color) = if notice.is_error {
            ('!', theme.crit)
        } else {
            ('✓', theme.good)
        };
        lines.push(Line::styled(
            format!("   {mark} {}", notice.text),
            Style::default().fg(color),
        ));
    }

    lines.push(Line::raw(""));
    for sentence in ABOUT {
        lines.push(Line::styled(format!("   {sentence}"), muted));
    }
}

/// One view: no change marker (the list as a whole has one, on Add), the cursor mark, the
/// name, then what kind of view it is.
fn view_line<'a>(row: &ViewRow, selected: bool, theme: &TuiTheme) -> Line<'a> {
    let cursor = if selected { CURSOR_MARK } else { ' ' };
    let mut name_style = if row.is_usable() && row.name_problem.is_none() {
        Style::default().fg(theme.ink)
    } else {
        Style::default().fg(theme.muted)
    };
    let mut value_style = Style::default().fg(if row.check.is_custom_search() {
        theme.info
    } else {
        theme.ink_secondary
    });
    if selected {
        name_style = theme
            .cursor_style()
            .fg(name_style.fg.unwrap_or(theme.ink))
            .add_modifier(Modifier::BOLD);
        value_style = theme.cursor_style().fg(theme.accent_secondary);
    }
    let name = row.display_name();
    Line::from(vec![
        Span::raw(" "),
        Span::styled(format!("{cursor} {name:<30}"), name_style),
        Span::styled(format!(" {} ", row.summary()), value_style),
    ])
}
