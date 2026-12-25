//! Issue tracker patterns section of the terminal Settings modal.
//!
//! Rows, labels, validation and messages come from `glintdiff_core::autolink_settings`. The
//! patterns live in the repository's review database, not in `config.toml`, so nothing here
//! goes through the Settings draft: an action yields a [`PatternRequest`], the reducer turns
//! it into an effect, and the runtime writes it to the store or sends the import to the
//! worker thread.

use glintdiff_core::autolink_settings::{
    ABOUT, ADD_LABEL, APPLIES_AT_ONCE, EMPTY, IMPORT_HINT, IMPORTING, NoticeKind, PatternChange,
    PatternField, PatternForm,
};
use ratatui::style::Style;
use ratatui::text::Line;

use super::{SettingsEditTarget, SettingsOverlayState, SettingsSection, SettingsTextEdit};
use crate::theme::TuiTheme;

/// What the cursor rests on in the section: a stored pattern, or one of the actions that
/// follow them. There is no import where the repository is not on GitHub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatternCursor {
    /// The stored pattern at this index of the form's rows.
    Pattern(usize),
    Add,
    Import,
}

/// What an action in the section asks the runtime to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternRequest {
    /// Write a change to the stored patterns.
    Apply(PatternChange),
    /// Copy the patterns from GitHub: a network request, run on the worker thread.
    Import,
}

/// Rows the cursor can rest on: every stored pattern, then Add and, on GitHub, Import.
pub(super) fn row_count(form: &PatternForm) -> usize {
    form.rows().len() + 1 + usize::from(form.scope.github.is_some())
}

fn cursor_at(form: &PatternForm, index: usize) -> Option<PatternCursor> {
    let patterns = form.rows().len();
    match index {
        i if i < patterns => Some(PatternCursor::Pattern(i)),
        i if i == patterns => Some(PatternCursor::Add),
        i if i == patterns + 1 && form.scope.github.is_some() => Some(PatternCursor::Import),
        _ => None,
    }
}

impl SettingsOverlayState {
    /// What the cursor rests on, when the patterns section is active.
    pub fn pattern_cursor(&self) -> Option<PatternCursor> {
        if self.section != SettingsSection::Patterns {
            return None;
        }
        cursor_at(&self.patterns, self.field_index)
    }

    /// Runs `change` on the patterns and keeps the cursor on what it was on: the same
    /// pattern, wherever it is listed now, or the same action below the patterns. Rows come
    /// and go when patterns are stored, removed or read again.
    pub fn update_patterns<T>(&mut self, change: impl FnOnce(&mut PatternForm) -> T) -> T {
        let cursor = self.pattern_cursor();
        let prefix = self.selected_pattern_prefix();
        let result = change(&mut self.patterns);
        let patterns = self.patterns.rows().len();
        match cursor {
            Some(PatternCursor::Add) => self.field_index = patterns,
            Some(PatternCursor::Import) => self.field_index = patterns + 1,
            Some(PatternCursor::Pattern(_)) => {
                let moved_to = prefix.and_then(|prefix| {
                    self.patterns
                        .rows()
                        .iter()
                        .position(|row| row.link.key_prefix.eq_ignore_ascii_case(&prefix))
                });
                if let Some(index) = moved_to {
                    self.field_index = index;
                }
            }
            None => {}
        }
        self.clamp_field_index();
        result
    }

    /// Prefix of the stored pattern under the cursor.
    fn selected_pattern_prefix(&self) -> Option<String> {
        match self.pattern_cursor()? {
            PatternCursor::Pattern(index) => self
                .patterns
                .rows()
                .get(index)
                .map(|row| row.link.key_prefix.clone()),
            _ => None,
        }
    }

    /// `Enter` in the section: edits the pattern under the cursor, starts a new one, or asks
    /// for the import. Editing and adding open the inline text editor on the key prefix; the
    /// URL template follows.
    pub fn activate_pattern(&mut self) -> Option<PatternRequest> {
        match self.pattern_cursor()? {
            PatternCursor::Pattern(_) => {
                let prefix = self.selected_pattern_prefix()?;
                if self.patterns.begin_edit(&prefix) {
                    self.editing = Some(self.pattern_prompt(PatternField::Prefix));
                }
                None
            }
            PatternCursor::Add => {
                // A draft left by an edit is not a new pattern. One left by a removal is kept:
                // going through the prompts again adds the removed pattern back.
                if self.patterns.draft.editing.is_some() {
                    self.patterns.begin_add();
                }
                self.editing = Some(self.pattern_prompt(PatternField::Prefix));
                None
            }
            // Only this, the user's own keypress on the row, ever asks for the import.
            PatternCursor::Import => self
                .patterns
                .begin_import()
                .then_some(PatternRequest::Import),
        }
    }

    /// `←` / `→` on a stored pattern: makes it numeric or alphanumeric.
    pub fn toggle_pattern_reference(&mut self) -> Option<PatternRequest> {
        let prefix = self.selected_pattern_prefix()?;
        let alphanumeric = self.patterns.row(&prefix)?.link.is_alphanumeric;
        match self.patterns.set_reference(&prefix, !alphanumeric) {
            Ok(change) => Some(PatternRequest::Apply(change)),
            Err(reason) => {
                self.patterns.fail(reason);
                None
            }
        }
    }

    /// `d` on a stored pattern: asks before removing it. False when the cursor is not on a
    /// pattern.
    pub fn ask_remove_pattern(&mut self) -> bool {
        self.confirm_remove = self.selected_pattern_prefix();
        self.confirm_remove.is_some()
    }

    /// `Enter` on the question: the removal to store.
    pub fn confirm_remove_pattern(&mut self) -> Option<PatternRequest> {
        let prefix = self.confirm_remove.take()?;
        self.patterns.remove(&prefix).map(PatternRequest::Apply)
    }

    /// The inline editor for one text field of the pattern being added or edited.
    fn pattern_prompt(&self, field: PatternField) -> SettingsTextEdit {
        let info = field.info();
        SettingsTextEdit {
            label: format!("{} · {}", self.patterns.draft_title(), info.label),
            hint: format!("{} · e.g. {}", info.hint, info.placeholder),
            buffer: self.patterns.draft.value(field).to_string(),
            target: SettingsEditTarget::Pattern(field),
        }
    }

    /// `Enter` in the inline editor of a pattern field. The key prefix leads on to the URL
    /// template, and the template to the change that stores the pattern. A value that is
    /// refused keeps the editor open with the reason, and nothing is stored.
    pub(super) fn commit_pattern_edit(
        &mut self,
        field: PatternField,
        edit: SettingsTextEdit,
        value: String,
    ) -> Option<PatternChange> {
        self.patterns.draft.set_value(field, &value);
        let refused = |hint: String| SettingsTextEdit {
            hint,
            buffer: value.clone(),
            ..edit.clone()
        };
        match field {
            PatternField::Prefix => {
                self.editing = Some(match self.patterns.field_problem(PatternField::Prefix) {
                    Some(reason) => refused(reason),
                    None => {
                        let mut next = self.pattern_prompt(PatternField::Template);
                        // Say before the last step when another stored pattern is replaced.
                        if let Some(note) = self.patterns.draft_note() {
                            next.hint = note;
                        }
                        next
                    }
                });
                None
            }
            PatternField::Template => match self.patterns.submit() {
                Ok(change) => Some(change),
                Err(reason) => {
                    self.editing = Some(refused(reason));
                    None
                }
            },
            PatternField::Reference => None,
        }
    }
}

/// Appends the section body: which repository it is about, the stored patterns, the actions,
/// what the last action did, and what a pattern is.
pub(super) fn push_lines<'a>(
    lines: &mut Vec<Line<'a>>,
    form: &PatternForm,
    theme: &TuiTheme,
    field_row: &dyn Fn(usize, &str, String, &str) -> Line<'a>,
) {
    let muted = Style::default().fg(theme.muted);
    lines.push(Line::raw(format!("   {}", form.scope.note())));
    lines.push(Line::styled(format!("   {APPLIES_AT_ONCE}"), muted));
    lines.push(Line::raw(""));

    let patterns = form.rows().len();
    for (index, row) in form.rows().iter().enumerate() {
        lines.push(field_row(
            index,
            &row.link.key_prefix,
            row.link.url_template.clone(),
            row.reference_label(),
        ));
        if let Some(problem) = row.problem_line() {
            lines.push(Line::styled(
                format!("     ! {problem}"),
                Style::default().fg(theme.crit),
            ));
        }
    }
    if patterns == 0 {
        lines.push(Line::styled(format!("   {EMPTY}"), muted));
    } else {
        lines.push(Line::styled(
            "     Enter: edit · ←/→: numeric or alphanumeric · d: remove (asks first)",
            muted,
        ));
    }
    lines.push(Line::raw(""));

    let draft = &form.draft;
    let add_hint = if draft.is_blank() || draft.editing.is_some() {
        "key prefix, then URL template".to_string()
    } else {
        format!("continues with {} → {}", draft.prefix, draft.template)
    };
    lines.push(field_row(
        patterns,
        ADD_LABEL,
        "[Enter]".to_string(),
        &add_hint,
    ));
    if let Some(label) = form.scope.import_label() {
        let value = if form.importing { IMPORTING } else { "[Enter]" };
        lines.push(field_row(
            patterns + 1,
            &label,
            value.to_string(),
            IMPORT_HINT,
        ));
    }

    if let Some(notice) = &form.notice {
        lines.push(Line::raw(""));
        let (mark, color) = match notice.kind {
            NoticeKind::Changed => ("✓ ", theme.good),
            NoticeKind::Unchanged => ("", theme.ink),
            NoticeKind::Failed => ("! ", theme.crit),
        };
        lines.push(Line::styled(
            format!("   {mark}{}", notice.text),
            Style::default().fg(color),
        ));
    }

    lines.push(Line::raw(""));
    for sentence in ABOUT {
        lines.push(Line::styled(format!("   {sentence}"), muted));
    }
}
