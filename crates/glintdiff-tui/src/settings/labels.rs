//! Comment labels section of the terminal Settings modal.
//!
//! Rows, messages and what an action may change come from
//! `glintdiff_core::comment_label_settings`. The labels are `[comments] labels` of the
//! Settings draft: every action here changes the draft, Save writes it and Cancel drops it.
//! The terminal draws no icons; a custom label's icon is shown by its name.

use glintdiff_core::comment_label_settings::{
    ABOUT, ADD_LABEL, CUSTOM_HEADING, EMPTY, LabelForm, LabelRow, LabelRowId, LabelRowKind,
    SYSTEM_HEADING, rows, step_icon,
};
use glintdiff_core::config::CommentsConfig;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{
    CURSOR_MARK, SettingsEditTarget, SettingsOverlayState, SettingsSection, SettingsTextEdit,
};
use crate::theme::TuiTheme;

/// What the cursor rests on in the section: a label, or the action that follows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelCursor {
    Row(LabelRowId),
    Add,
}

/// What the name prompt says a label may be called.
const NAME_HINT: &str = "a lowercase word: a letter a-z, then letters, digits or '-' · e.g. praise";

/// The keys of the section, under the custom labels.
const KEYS: &str = "Enter: rename · ←/→: icon · b: blocking · J/K: move · d: remove";

/// Rows the cursor can rest on: every label, then Add.
pub(super) fn row_count(comments: &CommentsConfig) -> usize {
    rows(&comments.labels).len() + 1
}

impl SettingsOverlayState {
    /// What the cursor rests on, when the comment labels section is active.
    pub fn label_cursor(&self) -> Option<LabelCursor> {
        if self.section != SettingsSection::Comments {
            return None;
        }
        let rows = rows(&self.draft.comments.labels);
        match rows.get(self.field_index) {
            Some(row) => Some(LabelCursor::Row(row.id)),
            None => (self.field_index == rows.len()).then_some(LabelCursor::Add),
        }
    }

    fn label_row_under_cursor(&self) -> Option<LabelRowId> {
        match self.label_cursor()? {
            LabelCursor::Row(id) => Some(id),
            LabelCursor::Add => None,
        }
    }

    /// `Enter` in the section: renames the label under the cursor, or starts a new one. A
    /// system label or a skipped entry is refused with the reason.
    pub fn activate_label(&mut self) {
        match self.label_cursor() {
            Some(LabelCursor::Row(id)) => {
                if self.labels.begin_edit(&self.draft.comments.labels, id) {
                    self.editing = Some(self.label_prompt());
                }
            }
            Some(LabelCursor::Add) => {
                if self.labels.draft.editing.is_some() {
                    self.labels.begin_add();
                }
                self.editing = Some(self.label_prompt());
            }
            None => {}
        }
    }

    /// `←` / `→` on a custom label: steps its icon. Returns whether the draft changed.
    pub fn step_label_icon(&mut self, delta: isize) -> bool {
        let Some(id) = self.label_row_under_cursor() else {
            return false;
        };
        let Some(row) = self.label_rows().into_iter().find(|row| row.id == id) else {
            return false;
        };
        let next = step_icon(row.icon, delta);
        self.labels
            .set_icon(&mut self.draft.comments.labels, id, next)
    }

    /// `b` on a custom label: whether it blocks. Returns whether the draft changed.
    pub fn toggle_label_blocking(&mut self) -> bool {
        let Some(id) = self.label_row_under_cursor() else {
            return false;
        };
        let blocking = self
            .label_rows()
            .into_iter()
            .find(|row| row.id == id)
            .is_some_and(|row| row.blocking);
        self.labels
            .set_blocking(&mut self.draft.comments.labels, id, !blocking)
    }

    /// `J` / `K` on an entry: moves it down or up, and the cursor with it. Returns whether
    /// the draft changed.
    pub fn move_label(&mut self, delta: isize) -> bool {
        let Some(id) = self.label_row_under_cursor() else {
            return false;
        };
        let moved = self
            .labels
            .move_by(&mut self.draft.comments.labels, id, delta);
        if moved {
            self.field_index = self.field_index.saturating_add_signed(delta);
        }
        moved
    }

    /// `d` on a label: removes the entry from the draft, or says why a system label cannot
    /// be removed. `None` when the cursor is on Add, where `d` resets the whole list as it
    /// resets any other setting.
    pub fn remove_label(&mut self) -> Option<bool> {
        let id = self.label_row_under_cursor()?;
        let removed = self.labels.remove(&mut self.draft.comments.labels, id);
        // After the last label the cursor goes to the one above it, not onto Add, where
        // another `d` would reset the whole list.
        if removed
            && let LabelRowId::Entry(index) = id
            && index > 0
            && index == self.draft.comments.labels.len()
        {
            self.field_index = self.field_index.saturating_sub(1);
        }
        self.clamp_field_index();
        Some(removed)
    }

    fn label_rows(&self) -> Vec<LabelRow> {
        rows(&self.draft.comments.labels)
    }

    /// The inline editor of the name of the label being added or renamed.
    fn label_prompt(&self) -> SettingsTextEdit {
        SettingsTextEdit {
            label: format!("{} · Name", self.labels.draft_title()),
            hint: NAME_HINT.to_string(),
            buffer: self.labels.draft.name.clone(),
            target: SettingsEditTarget::CommentLabel,
        }
    }

    /// `Enter` in the name prompt: adds or renames the label. A name that is refused keeps
    /// the prompt open with the reason. A new label is added at the end, and the cursor goes
    /// to it.
    pub(super) fn commit_label_edit(&mut self, edit: SettingsTextEdit, value: String) {
        self.labels.draft.name = value.clone();
        let adding = self.labels.draft.editing.is_none();
        if self.labels.submit(&mut self.draft.comments.labels) {
            if adding {
                self.field_index = self.label_rows().len() - 1;
            }
        } else {
            self.editing = Some(SettingsTextEdit {
                hint: self
                    .labels
                    .notice
                    .as_ref()
                    .map_or_else(|| NAME_HINT.to_string(), |n| n.text.clone()),
                buffer: value,
                ..edit
            });
        }
    }
}

/// Appends the section body: the built-in labels, the custom labels with their keys, Add,
/// what the last action did, and what a label is.
pub(super) fn push_lines<'a>(
    lines: &mut Vec<Line<'a>>,
    comments: &CommentsConfig,
    form: &LabelForm,
    field_index: usize,
    theme: &TuiTheme,
    field_row: &dyn Fn(usize, &str, String, &str) -> Line<'a>,
) {
    let muted = Style::default().fg(theme.muted);
    let heading = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let rows = rows(&comments.labels);

    lines.push(Line::styled(format!("   {SYSTEM_HEADING}"), heading));
    let mut custom_started = false;
    for (index, row) in rows.iter().enumerate() {
        if !row.is_system() && !custom_started {
            custom_started = true;
            lines.push(Line::raw(""));
            lines.push(Line::styled(format!("   {CUSTOM_HEADING}"), heading));
        }
        lines.push(label_line(row, index == field_index, theme));
        for warning in &row.warnings {
            let color = if row.kind == LabelRowKind::Skipped {
                theme.crit
            } else {
                theme.warn
            };
            lines.push(Line::styled(
                format!("     ! {warning}"),
                Style::default().fg(color),
            ));
        }
    }
    if !custom_started {
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!("   {CUSTOM_HEADING}"), heading));
        lines.push(Line::styled(format!("   {EMPTY}"), muted));
    } else {
        lines.push(Line::styled(format!("     {KEYS}"), muted));
    }
    lines.push(Line::raw(""));

    let draft = &form.draft;
    let add_hint = if draft.is_blank() || draft.editing.is_some() {
        "name it, then pick its icon and blocking on its row".to_string()
    } else {
        format!("continues with {}", draft.name)
    };
    lines.push(field_row(
        rows.len(),
        ADD_LABEL,
        "[Enter]".to_string(),
        &add_hint,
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

/// One label: no change marker (the list as a whole has one, on Add), the cursor mark, the
/// name in its theme colour, then what it is.
fn label_line<'a>(row: &LabelRow, selected: bool, theme: &TuiTheme) -> Line<'a> {
    let cursor = if selected { CURSOR_MARK } else { ' ' };
    let mut name_style = match row.kind {
        LabelRowKind::Skipped => Style::default().fg(theme.muted),
        _ => Style::default().fg(theme.tag_color(&row.name)),
    };
    let mut value_style = Style::default().fg(theme.ink_secondary);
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
