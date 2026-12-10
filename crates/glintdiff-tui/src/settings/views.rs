//! Review Queue views section of the terminal Settings modal.
//!
//! Rows, sentences and what an action may change come from
//! `glintdiff_core::review_queue::view_settings`, shared with the desktop app. The views are
//! `[[review_queue.views]]` of the Settings draft: every action here changes the draft, Save
//! writes it and Cancel drops it. A view is added or edited in two prompts, its name and then
//! its query; the query prompt says as it is typed what the query does or what is wrong with
//! it, with the term it is about marked. After the views, three rows set Home's Suggested
//! reviews in the desktop app: shown or not, the view they come from, and their filter.

use glintdiff_core::config::ReviewQueueConfig;
use glintdiff_core::review_queue::QueueView;
use glintdiff_core::review_queue::view_settings::{
    ABOUT, ADD_VIEW, BUILTIN_NOTE, HEADING, HOME_FILTER_EMPTY, HOME_FILTER_HINT, HOME_FILTER_READ,
    HOME_FILTER_TITLE, HOME_HEADING, HOME_SHOW_HINT, HOME_SHOW_TITLE, HOME_VIEW_HINT,
    HOME_VIEW_TITLE, NAME_HINT, QUERY_HINT, QueryCheck, RESTORE_BUILTINS, ViewForm, ViewRow,
    check_home_filter, check_query, follow_home_view, home_view_label, rows, step_home_view,
    uses_builtins,
};
use glintdiff_core::settings_changes::SettingId;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{
    CURSOR_MARK, SettingsEditTarget, SettingsOverlayState, SettingsSection, SettingsTextEdit,
};
use crate::theme::TuiTheme;

/// What the cursor rests on in the section: a view, one of the two actions after them, or a
/// row of Home's Suggested reviews.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCursor {
    Row(usize),
    Add,
    Restore,
    /// Whether Home shows Suggested reviews.
    HomeSuggestions,
    /// The view they come from.
    HomeView,
    /// Their filter.
    HomeFilter,
}

impl ViewCursor {
    /// The setting of a row of Home's Suggested reviews.
    pub fn home_setting(self) -> Option<SettingId> {
        match self {
            Self::HomeSuggestions => Some(SettingId::ReviewQueueHomeSuggestions),
            Self::HomeView => Some(SettingId::ReviewQueueHomeView),
            Self::HomeFilter => Some(SettingId::ReviewQueueHomeFilter),
            _ => None,
        }
    }
}

/// The keys of the section, under the views.
const KEYS: &str = "Enter: edit · J/K: move · d: remove";

/// Rows the cursor can rest on: every view, then Add and Restore, then the three rows of
/// Home's Suggested reviews.
pub(super) fn row_count(queue: &ReviewQueueConfig) -> usize {
    rows(&queue.views).len() + 5
}

/// The setting shown at `index` of the section: the views as one setting on the Add row, and
/// each row of Home's Suggested reviews.
pub(super) fn setting_at(queue: &ReviewQueueConfig, index: usize) -> Option<SettingId> {
    let count = rows(&queue.views).len();
    match index.checked_sub(count)? {
        0 => Some(SettingId::ReviewQueueViews),
        2 => Some(SettingId::ReviewQueueHomeSuggestions),
        3 => Some(SettingId::ReviewQueueHomeView),
        4 => Some(SettingId::ReviewQueueHomeFilter),
        _ => None,
    }
}

impl SettingsOverlayState {
    /// What the cursor rests on, when the views section is active.
    pub fn view_cursor(&self) -> Option<ViewCursor> {
        if self.section != SettingsSection::QueueViews {
            return None;
        }
        let count = rows(&self.draft.review_queue.views).len();
        match self.field_index {
            index if index < count => Some(ViewCursor::Row(index)),
            index if index == count => Some(ViewCursor::Add),
            index if index == count + 1 => Some(ViewCursor::Restore),
            index if index == count + 2 => Some(ViewCursor::HomeSuggestions),
            index if index == count + 3 => Some(ViewCursor::HomeView),
            index if index == count + 4 => Some(ViewCursor::HomeFilter),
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
                self.field_index = rows(&self.draft.review_queue.views).len() + 1;
                restored
            }
            Some(ViewCursor::HomeSuggestions | ViewCursor::HomeView) => self.step_home(1),
            Some(ViewCursor::HomeFilter) => {
                self.editing = Some(SettingsTextEdit {
                    label: format!("{HOME_HEADING} · {HOME_FILTER_TITLE}"),
                    hint: HOME_FILTER_HINT.to_string(),
                    buffer: self.draft.review_queue.home_filter.clone(),
                    target: SettingsEditTarget::HomeFilter,
                });
                false
            }
            None => false,
        }
    }

    /// `←` / `→` (and `Enter`) on the switch or the view of Home's Suggested reviews: shown or
    /// hidden, the view before or after. Returns whether the draft changed.
    pub fn step_home(&mut self, delta: i32) -> bool {
        let cursor = self.view_cursor();
        let queue = &mut self.draft.review_queue;
        match cursor {
            Some(ViewCursor::HomeSuggestions) => {
                queue.home_suggestions = !queue.home_suggestions;
                true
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

    /// `Enter` in the filter prompt of Suggested reviews: written as typed but trimmed, since
    /// one that cannot be read is left out by Home and said under its row.
    pub(super) fn commit_home_filter(&mut self, value: String) {
        self.draft.review_queue.home_filter = value.trim().to_string();
    }

    /// The views of the draft changed from `before`: the view Suggested reviews come from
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
            self.field_index = count.saturating_sub(1);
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
                self.field_index = rows(&self.draft.review_queue.views).len() - 1;
            }
            return;
        }
        let reason = self
            .views
            .notice
            .as_ref()
            .map_or_else(|| QUERY_HINT.to_string(), |notice| notice.text.clone());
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
pub(super) fn query_prompt_hint(buffer: &str) -> (String, bool) {
    if buffer.trim().is_empty() {
        return (QUERY_HINT.to_string(), false);
    }
    let check = check_query(buffer);
    (check.sentence().to_string(), check.problem().is_some())
}

/// The query being typed, with the term a problem is about marked.
pub(super) fn query_prompt_spans<'a>(buffer: &str, theme: &TuiTheme) -> Vec<Span<'a>> {
    let typed = Style::default().fg(theme.ink).add_modifier(Modifier::BOLD);
    match check_query(buffer) {
        QueryCheck::Problem(problem) if !buffer.trim().is_empty() => {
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

/// Appends the section body: the views with what each is, the keys, Add, Restore, what the
/// last action did, and what a view is.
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

    lines.push(Line::styled(format!("   {HEADING}"), heading));
    if uses_builtins(&queue.views) {
        lines.push(Line::styled(format!("   {BUILTIN_NOTE}"), muted));
    }
    for row in &rows {
        lines.push(view_line(row, row.index == field_index, theme));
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
        rows.len(),
        ADD_VIEW,
        "[Enter]".to_string(),
        &add_hint,
    ));
    lines.push(field_row(
        rows.len() + 1,
        RESTORE_BUILTINS,
        "[Enter]".to_string(),
        if uses_builtins(&queue.views) {
            "they are the ones shown"
        } else {
            "your views are removed from the draft"
        },
    ));

    // Home's Suggested reviews, in the desktop app.
    lines.push(Line::raw(""));
    lines.push(Line::styled(format!("   {HOME_HEADING}"), heading));
    lines.push(field_row(
        rows.len() + 2,
        HOME_SHOW_TITLE,
        if queue.home_suggestions {
            "[✓] On".to_string()
        } else {
            "[ ] Off".to_string()
        },
        HOME_SHOW_HINT,
    ));
    lines.push(field_row(
        rows.len() + 3,
        HOME_VIEW_TITLE,
        format!("‹ {} ›", home_view_label(&queue.home_view, &queue.views)),
        HOME_VIEW_HINT,
    ));
    let filter = queue.home_filter.trim();
    lines.push(field_row(
        rows.len() + 4,
        HOME_FILTER_TITLE,
        if filter.is_empty() {
            "none".to_string()
        } else {
            filter.to_string()
        },
        HOME_FILTER_HINT,
    ));
    let (check, color) = match check_home_filter(filter) {
        None => (HOME_FILTER_EMPTY.to_string(), theme.muted),
        Some(Ok(())) => (HOME_FILTER_READ.to_string(), theme.muted),
        Some(Err(problem)) => (problem.message, theme.crit),
    };
    lines.push(Line::styled(
        format!("     {check}"),
        Style::default().fg(color),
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
