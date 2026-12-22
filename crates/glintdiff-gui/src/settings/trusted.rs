//! The trusted worktrees below "Allow Code Mode" in the desktop Settings dialog.
//!
//! Rows, sentences and what a change does come from `glintdiff_core::trusted_worktrees`, shared
//! with the terminal UI. The list is in the state directory, not in `config.toml`, so nothing
//! here goes through the Settings draft: "Stop trusting" is written at once, on a thread of
//! its own, and Save, Cancel and the reset actions leave the list alone.

use std::path::{Path, PathBuf};

use glintdiff_core::trusted_worktrees::{
    ABOUT, MISSING_LABEL, SEARCH_TERMS, STOP_LABEL, TITLE, TrustedRow,
};
use rune::{Cursor, El, col, row, text};
use rune_kit::Kit;

use super::{Marks, settings_group};
use crate::AppState;
use crate::theme::GuiTheme;

/// Rune key of the note above the rows.
pub const TRUSTED_NOTE_KEY: &str = "settings-trusted-note";
/// Rune key of the line shown in place of the rows.
pub const TRUSTED_EMPTY_KEY: &str = "settings-trusted-empty";
/// Rune key of what the last "Stop trusting" came to.
pub const TRUSTED_NOTICE_KEY: &str = "settings-trusted-notice";

/// Rune key of the "Stop trusting" button of the row at `index`.
pub fn stop_key(index: usize) -> String {
    format!("settings-trusted-{index}-stop")
}

impl AppState {
    /// Settings opens: the list is read, on its thread.
    pub(crate) fn open_trusted(&mut self) {
        let workdir = self.open_workdir();
        let notify = self.wake_window();
        self.trusted
            .open(&self.config_paths, workdir.as_deref(), notify);
        self.poll_trusted();
    }

    /// The section is opened: another running GlintDiff may have changed the list.
    pub(crate) fn refresh_trusted(&mut self) {
        let workdir = self.open_workdir();
        let notify = self.wake_window();
        self.trusted
            .refresh(&self.config_paths, workdir.as_deref(), notify);
        self.poll_trusted();
    }

    /// "Stop trusting" on the worktree listed as `path`. When it is the open one, Code Mode is
    /// left first: a waiting request is cancelled and the agent stopped before anything else.
    pub fn stop_trusting(&mut self, path: &Path) {
        let list = self.trusted.list();
        let Some(row) = list
            .rows()
            .iter()
            .find(|row| row.path == path)
            .filter(|_| !list.is_stopping())
        else {
            return;
        };
        if row.open {
            self.leave_code_mode();
        }
        let workdir = self.open_workdir();
        let notify = self.wake_window();
        self.trusted
            .stop_trusting(&self.config_paths, workdir.as_deref(), path, notify);
        self.poll_trusted();
    }

    /// Applies the answer of the thread once it is there. Headless renders, scenes and tests
    /// wait for it. Returns whether anything changed.
    pub(crate) fn poll_trusted(&mut self) -> bool {
        let answer = if self.background.waits() {
            self.trusted.wait()
        } else {
            self.trusted.poll()
        };
        let Some(answer) = answer else {
            return false;
        };
        if let Some(row) = answer.stopped {
            if row.open {
                self.leave_code_mode();
            }
            // What is known of the open worktree's trust is read again, so Code Mode asks its
            // question there the next time.
            self.code_wanted = false;
            self.code_disk.keep(None, None, || {});
        }
        // Settings was closed meanwhile: said where it is seen.
        if !self.settings.open
            && let Some(notice) = self.trusted.list().notice()
        {
            self.status_message = Some(notice.text.clone());
        }
        true
    }

    fn open_workdir(&self) -> Option<PathBuf> {
        self.workspace.as_ref().map(|ws| ws.context.workdir.clone())
    }

    fn wake_window(&self) -> impl FnOnce() + Send + 'static {
        let waker = self.repository.waker();
        move || {
            if let Some(wake) = waker {
                wake();
            }
        }
    }
}

fn row_haystack(row: &TrustedRow) -> String {
    format!("{SEARCH_TERMS} {}", row.label)
}

/// Number of rows that pass the search; with none trusted, the line that says so is one. None
/// of them is a setting, so "Modified only" shows none.
pub(crate) fn match_count(s: &AppState, marks: &Marks<'_>, query: &str) -> usize {
    let rows = s.trusted.list().rows();
    if rows.is_empty() {
        return usize::from(marks.shows_extra(query, SEARCH_TERMS));
    }
    rows.iter()
        .filter(|row| marks.shows_extra(query, &row_haystack(row)))
        .count()
}

/// Appends the list.
pub(crate) fn append_trusted_group(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    body: El,
) -> El {
    if match_count(s, marks, query) == 0 {
        return body;
    }
    let list = s.trusted.list();
    let mut note = col()
        .key(TRUSTED_NOTE_KEY)
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(4.0)
        .child(text(ABOUT).wrap().font(theme.small(kit)).color(theme.muted));
    if let Some(notice) = list.notice() {
        let (mark, color) = if notice.is_error {
            ("✗", theme.crit)
        } else {
            ("✓", theme.good)
        };
        note = note.child(
            text(format!("{mark} {}", notice.text))
                .key(TRUSTED_NOTICE_KEY)
                .wrap()
                .font(theme.small(kit))
                .color(color),
        );
    }
    let mut rows = vec![note];
    if let Some(sentence) = list.placeholder() {
        rows.push(
            row().w_full().px(14.0).py(11.0).child(
                text(sentence)
                    .key(TRUSTED_EMPTY_KEY)
                    .font(theme.small(kit))
                    .color(theme.muted),
            ),
        );
    }
    for (index, worktree) in list.rows().iter().enumerate() {
        if marks.shows_extra(query, &row_haystack(worktree)) {
            rows.push(trusted_row(index, worktree, theme, kit));
        }
    }
    body.child(settings_group(TITLE, rows, theme, kit))
}

/// One worktree: its path, whether it is missing, and the button.
fn trusted_row(index: usize, worktree: &TrustedRow, theme: &GuiTheme, kit: &Kit) -> El {
    let path = worktree.path.clone();
    let mut line = row()
        .key(format!("settings-trusted-{index}"))
        .w_full()
        .px(14.0)
        .py(9.0)
        .gap(12.0)
        .center_y()
        .child(
            text(worktree.label.clone())
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme.mono_small(kit))
                .color(if worktree.missing {
                    theme.muted
                } else {
                    theme.ink
                }),
        );
    if worktree.missing {
        line = line.child(
            text(MISSING_LABEL)
                .key(format!("settings-trusted-{index}-missing"))
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }
    line.child(
        row()
            .key(stop_key(index))
            .role("button")
            .label(format!("{STOP_LABEL} {}", worktree.label))
            .px(10.0)
            .py(5.0)
            .radius(6.0)
            .cursor(Cursor::Pointer)
            .fill(theme.panel)
            .border(1.0, theme.border_subtle)
            .on_press(move |st: &mut AppState| st.stop_trusting(&path))
            .child(
                text(STOP_LABEL)
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            ),
    )
}
