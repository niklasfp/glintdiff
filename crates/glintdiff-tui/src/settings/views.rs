//! Review Queue views section of the terminal Settings modal.
//!
//! Rows, sentences and what an action may change come from
//! `glintdiff_core::review_queue::view_settings`, shared with the desktop app. The views are
//! `[[review_queue.views]]` of the Settings draft: every action here changes the draft, Save
//! writes it and Cancel drops it. A view is added or edited in two prompts, its name and then
//! its query; the query prompt says as it is typed what the query does or what is wrong with
//! it, with the term it is about marked.

use glintdiff_core::config::ReviewQueueConfig;
use glintdiff_core::review_queue::view_settings::{
    ABOUT, ADD_VIEW, BUILTIN_NOTE, HEADING, NAME_HINT, QUERY_HINT, QueryCheck, RESTORE_BUILTINS,
    ViewForm, ViewRow, check_query, rows, uses_builtins,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{
    CURSOR_MARK, SettingsEditTarget, SettingsOverlayState, SettingsSection, SettingsTextEdit,
};
use crate::theme::TuiTheme;

/// What the cursor rests on in the section: a view, or one of the two actions after them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCursor {
    Row(usize),
    Add,
    Restore,
}

/// The keys of the section, under the views.
const KEYS: &str = "Enter: edit · J/K: move · d: remove";

/// Rows the cursor can rest on: every view, then Add and Restore.
pub(super) fn row_count(queue: &ReviewQueueConfig) -> usize {
    rows(&queue.views).len() + 2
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
                let restored = self
                    .views
                    .restore_builtins(&mut self.draft.review_queue.views);
                self.clamp_field_index();
                restored
            }
            None => false,
        }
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

    /// `d` on a view: removes it from the draft. `None` when the cursor is not on a view, where
    /// `d` resets the whole list as it resets any other setting.
    pub fn remove_view(&mut self) -> Option<bool> {
        let index = self.view_under_cursor()?;
        let removed = self.views.remove(&mut self.draft.review_queue.views, index);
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
        let problem = if value.is_empty() {
            Some("Enter a name for the view first.".to_string())
        } else {
            self.views
                .draft_name_problem(&self.draft.review_queue.views)
        };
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
        if self.views.submit(&mut self.draft.review_queue.views) {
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
                .draft_name_problem(&self.draft.review_queue.views)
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
