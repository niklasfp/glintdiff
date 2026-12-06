//! Fonts subsection of Appearance & UI in the terminal Settings modal.
//!
//! A terminal owns its own font, so nothing here changes how the TUI draws. The subsection shows
//! and edits the desktop app's `[ui.fonts]` so both frontends offer the same settings; rows,
//! labels, hints and stepping come from `glintdiff_core::font_settings`.

use glintdiff_core::config::FontConfig;
use glintdiff_core::font_settings::{
    self, FontField, FontRole, TERMINAL_FONT_NOTE, field_info, font_rows,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use super::{SettingsEditTarget, SettingsTextEdit};
use crate::theme::TuiTheme;

/// The row at `index` in display order.
fn row_at(index: usize) -> Option<(FontRole, FontField)> {
    font_rows().nth(index)
}

/// Steps the numeric row at `index`; family rows are edited as text instead.
pub(super) fn step(fonts: &mut FontConfig, index: usize, delta: i32) {
    if let Some((role, field)) = row_at(index) {
        font_settings::step_field(fonts, role, field, delta);
    }
}

/// Enter on the row at `index`: opens the family editor, or steps a number up once.
pub(super) fn activate(fonts: &mut FontConfig, index: usize) -> Option<SettingsTextEdit> {
    let (role, field) = row_at(index)?;
    if !field.is_text() {
        font_settings::step_field(fonts, role, field, 1);
        return None;
    }
    let info = field_info(role, field);
    Some(SettingsTextEdit {
        label: info.label.to_string(),
        hint: format!("e.g. {}  (blank = default)", info.placeholder),
        buffer: font_settings::family(fonts, role).trim().to_string(),
        target: SettingsEditTarget::FontFamily(role),
    })
}

/// Appends the Fonts subsection body: the terminal note, then each role's rows under its heading.
/// Field indices start at `base_index`.
pub(super) fn push_lines<'a>(
    lines: &mut Vec<Line<'a>>,
    fonts: &FontConfig,
    base_index: usize,
    theme: &TuiTheme,
    field_row: &dyn Fn(usize, &str, String, &str) -> Line<'a>,
) {
    lines.push(Line::styled(
        format!("   {TERMINAL_FONT_NOTE}"),
        Style::default().fg(theme.muted),
    ));

    let mut index = base_index;
    for role in FontRole::ALL {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!("   {} · {}", role.title(), role.purpose()),
            Style::default()
                .fg(theme.ink_secondary)
                .add_modifier(Modifier::BOLD),
        ));
        for &field in role.fields() {
            let info = field_info(role, field);
            let hint = if field.is_text() {
                format!("{} · Enter to edit", info.hint)
            } else {
                format!("{} · ←/→", info.hint)
            };
            lines.push(field_row(
                index,
                info.label,
                font_settings::field_value_label(fonts, role, field),
                &hint,
            ));
            index += 1;
        }
    }
}
