//! Submodule pointer changes in `glintdiff-gui`.
//!
//! A submodule pointer that was added, removed or moved is a row of the change list like a
//! file, but there is no file behind it: only the commit it pointed at and the one it points
//! at now. This module draws that as the body of the diff pane and refuses the actions that
//! need a file. What the lines say comes from `glintdiff_core::git`, so the TUI shows the
//! same.

use glintdiff_core::git::{FileChangeStat, SubmoduleBodyLine};
use glintdiff_core::overview::files::line_counts;
use glintdiff_core::preview::in_place_of_counts;
use rune::{El, col, row, text};
use rune_kit::Kit;

use crate::theme::GuiTheme;
use crate::{AppState, MainViewMode};

/// Key of the card that states a submodule pointer change in the diff pane.
pub const POINTER_CARD_KEY: &str = "submodule-pointer";

/// Why a submodule does not open in the editor.
pub(crate) const NO_EDITOR_FOR_SUBMODULE: &str = "A submodule has no file to open in an editor.";

impl AppState {
    /// Whether the main pane shows a submodule pointer: a row with no file behind it, so
    /// there is no source to switch to, no full file to expand and nothing to open in an
    /// editor.
    pub fn shows_submodule_pointer(&self) -> bool {
        self.main_view_mode == MainViewMode::Diff
            && self.focused.as_ref().is_some_and(|f| f.stat.is_submodule())
    }

    /// Whether the path of the row in the main pane is a submodule now: a pointer row, or the
    /// row of a file a submodule has replaced. What is on disk there is the submodule's
    /// directory, so there is nothing to open in an editor.
    pub fn shows_submodule_path(&self) -> bool {
        self.main_view_mode == MainViewMode::Diff
            && self
                .focused
                .as_ref()
                .is_some_and(|f| f.stat.is_submodule() || f.stat.is_submodule_now())
    }

    /// Refuses the switch to the source view while the pane shows a submodule pointer,
    /// saying why in the status bar. Returns whether it refused.
    pub(crate) fn refuse_source_of_submodule(&mut self) -> bool {
        let refuse = self.shows_submodule_pointer();
        if refuse {
            self.status_message =
                Some("A submodule has no file to show: only its pointer changed.".to_string());
        }
        refuse
    }

    /// Refuses the editor while the path in the pane is a submodule, saying why in the
    /// status bar. Returns whether it refused.
    pub(crate) fn refuse_editor_at_submodule(&mut self) -> bool {
        let refuse = self.shows_submodule_path();
        if refuse {
            self.status_message = Some(NO_EDITOR_FOR_SUBMODULE.to_string());
        }
        refuse
    }
}

/// What changed in a navigator row, after its name: the line counts of a file, or what it is
/// where its lines are not counted (`Image`, `Binary`, the size of a very large one), the short
/// commit ids of a submodule pointer (`abc1234..def5678`), or both for a file that shares
/// its path with one.
pub fn change_labels(stat: &FileChangeStat, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let counts = (
        format!("+{}", stat.additions),
        format!("-{}", stat.deletions),
    );
    labels_with(stat, counts, theme, kit)
}

/// [`change_labels`] as the Overview has them: written as in its table of files, where a side
/// without a line is left out.
pub(crate) fn overview_labels(stat: &FileChangeStat, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let counts = line_counts(stat.additions as u64, stat.deletions as u64);
    labels_with(stat, counts, theme, kit)
}

fn labels_with(
    stat: &FileChangeStat,
    (added, deleted): (String, String),
    theme: &GuiTheme,
    kit: &Kit,
) -> Vec<El> {
    let mut labels = Vec::new();
    if !stat.has_counts() {
        // The line counts are on their way: one mark where they will be.
        return vec![text("…").font(theme.mono_small(kit)).color(theme.muted)];
    }
    if let Some(said) = in_place_of_counts(stat) {
        labels.push(text(said).font(theme.small(kit)).color(theme.muted));
    } else if !stat.is_submodule() {
        let sides = [(added, theme.add_sign), (deleted, theme.del_sign)];
        let sides = sides.into_iter().filter(|(lines, _)| !lines.is_empty());
        labels.extend(sides.map(|(lines, color)| {
            let lines = text(lines).font(theme.mono_small(kit));
            lines.color(color)
        }));
    }
    if let Some(pointer) = &stat.submodule {
        labels.push(
            text(pointer.compact())
                .font(theme.mono_small(kit))
                .color(theme.info),
        );
    }
    labels
}

/// The card at the top of the diff pane for the submodule pointer change of a row: what
/// happened and both commit ids in full. The path stands above the pane already. `None` for a
/// row without one.
pub fn pointer_card(stat: &FileChangeStat, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let lines = stat.submodule_body();
    if lines.is_empty() {
        return None;
    }
    let mut card = col()
        .key(POINTER_CARD_KEY)
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(4.0)
        .radius(6.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle);
    let is_path = |line: &SubmoduleBodyLine| match line {
        SubmoduleBodyLine::Detail { value, .. } => *value == stat.path,
        _ => false,
    };
    for line in lines.into_iter().filter(|line| !is_path(line)) {
        card = card.child(match line {
            SubmoduleBodyLine::Headline(headline) => text(headline)
                .wrap()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
            SubmoduleBodyLine::Detail { label, value } => row()
                .w_full()
                .gap(10.0)
                .child(
                    col()
                        .w(theme.text_width(84.0))
                        .child(text(label).font(theme.small(kit)).color(theme.muted)),
                )
                .child(
                    col().grow(1.0).min_w(0.0).child(
                        text(value)
                            .wrap_anywhere()
                            .font(theme.mono(kit))
                            .color(theme.ink),
                    ),
                ),
            SubmoduleBodyLine::Note(note) => {
                text(note).wrap().font(theme.small(kit)).color(theme.muted)
            }
        });
    }
    Some(card)
}
