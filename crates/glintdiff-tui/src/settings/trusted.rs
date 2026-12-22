//! The trusted worktrees below "Allow Code Mode" in the terminal Settings modal.
//!
//! Rows, sentences and what a change does come from `glintdiff_core::trusted_worktrees`. The
//! list is in the state directory, not in `config.toml`, so nothing here goes through the
//! Settings draft: the reducer turns "Stop trusting" into an effect, and the runtime writes it
//! on a thread of its own.

use glintdiff_core::assistant_setup;
use glintdiff_core::trusted_worktrees::{
    ABOUT, MISSING_LABEL, STOP_LABEL, TITLE, TrustedList, TrustedRow,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use super::{SettingsOverlayState, SettingsSection};
use crate::theme::TuiTheme;

impl SettingsOverlayState {
    /// The trusted worktree under the cursor. None while a search is shown, which draws no
    /// cursor.
    pub fn selected_trusted(&self) -> Option<&TrustedRow> {
        if self.section != SettingsSection::Assistant || !self.search_query.trim().is_empty() {
            return None;
        }
        let fields = assistant_setup::visible_fields(&self.draft.assistant).len();
        self.trusted
            .rows()
            .get(self.field_index.checked_sub(fields)?)
    }

    /// Shows the list as it is now, with the cursor on the worktree it was on where that is
    /// still listed.
    pub fn set_trusted(&mut self, list: TrustedList) {
        let selected = self.selected_trusted().map(|row| row.path.clone());
        self.trusted = list;
        if let Some(path) = selected {
            let fields = assistant_setup::visible_fields(&self.draft.assistant).len();
            if let Some(index) = self.trusted.rows().iter().position(|row| row.path == path) {
                self.field_index = fields + index;
            }
        }
        self.clamp_field_index();
    }
}

/// Appends the list; its rows follow the `first` rows of the assistant form.
pub(super) fn push_lines<'a>(
    lines: &mut Vec<Line<'a>>,
    list: &TrustedList,
    first: usize,
    theme: &TuiTheme,
    field_row: &dyn Fn(usize, &str, String, &str) -> Line<'a>,
) {
    let muted = Style::default().fg(theme.muted);
    lines.push(Line::styled(
        format!(" {TITLE}"),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::styled(format!("   {ABOUT}"), muted));
    if let Some(sentence) = list.placeholder() {
        lines.push(Line::styled(format!("   {sentence}"), muted));
    }
    for (index, row) in list.rows().iter().enumerate() {
        lines.push(field_row(
            first + index,
            &row.label,
            format!("[{STOP_LABEL}]"),
            if row.missing { MISSING_LABEL } else { "" },
        ));
    }
    if let Some(notice) = list.notice() {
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
}
