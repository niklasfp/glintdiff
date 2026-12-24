//! The trusted worktrees below "Allow Code Mode".
//!
//! Rows, sentences and what a change does come from `glintdiff_core::trusted_worktrees`, shared
//! with the terminal UI. The list is in the state directory, not in `config.toml`: "Stop
//! trusting" is written there, on a thread of its own, and no reset touches the list.

use std::path::{Path, PathBuf};

use glintdiff_core::trusted_worktrees::{
    MEANING, MISSING_LABEL, SEARCH_TERMS, STOP_LABEL, TITLE, TrustedRow,
};
use rune::{El, col, row, text};

use super::page::{Cx, Group, Row, Tone, about, button, note_el};
use crate::AppState;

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
            && let Some(notice) = self.trusted.list().notice().cloned()
        {
            self.say_outcome(match notice.is_error {
                true => Err(notice.text),
                false => Ok(notice.text),
            });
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

/// The list, below its meaning and what the last action did. None of its rows is a setting.
pub(super) fn group<'a>(cx: &Cx<'a>) -> Group<'a> {
    let list = cx.s.trusted.list();
    let mut rows = vec![Row::note(note)];
    if list.placeholder().is_some() {
        rows.push(Row::extra(SEARCH_TERMS, |cx: &Cx<'a>| {
            let sentence = cx.s.trusted.list().placeholder().unwrap_or_default();
            about(TRUSTED_EMPTY_KEY, sentence, cx)
        }));
    }
    for (index, worktree) in list.rows().iter().enumerate() {
        rows.push(Row::extra(
            format!("{SEARCH_TERMS} {}", worktree.label),
            move |cx| trusted_row(index, worktree, cx),
        ));
    }
    Group::new(TITLE, rows)
}

fn note(cx: &Cx<'_>) -> El {
    let note =
        col()
            .key(TRUSTED_NOTE_KEY)
            .w_full()
            .child(about("settings-trusted-about", MEANING, cx));
    let Some(notice) = cx.s.trusted.list().notice() else {
        return note;
    };
    let tone = if notice.is_error {
        Tone::Problem
    } else {
        Tone::Good
    };
    note.pb(8.0)
        .child(note_el(TRUSTED_NOTICE_KEY, &notice.text, tone, cx).role("status"))
}

/// One worktree: its path, whether it is missing, and the button.
fn trusted_row(index: usize, worktree: &TrustedRow, cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let path = worktree.path.clone();
    let mut line = row()
        .key(format!("settings-trusted-{index}"))
        .w_full()
        .py(9.0)
        .gap(12.0)
        .center_y()
        .child(
            text(worktree.label.clone())
                .grow(1.0)
                .min_w(0.0)
                .wrap_anywhere()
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
        button(
            &stop_key(index),
            STOP_LABEL,
            cx,
            move |st: &mut AppState| st.stop_trusting(&path),
        )
        .label(format!("{STOP_LABEL} {}", worktree.label)),
    )
}
