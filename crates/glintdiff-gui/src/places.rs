//! Where the reader was: the file, line and scroll position of the main pane, kept as a small
//! value that brings them back.
//!
//! Changes and Code share the main pane, and so do the reviews of the strip. What leaves the
//! pane is therefore not kept in memory: a [`MainPlace`] is taken when it leaves
//! ([`AppState::main_place`]), and [`AppState::open_place`] loads the file again and puts the
//! cursor and the scroll position where they were. It holds a path and a few numbers, never a
//! file, a diff or a row.
//!
//! The scroll position is the row at the top of the pane and how far it is scrolled past, not
//! a distance from the top of the file: the rows of a file that is loaded again have not been
//! measured yet, so a distance would name another line.

use std::collections::BTreeMap;

use glintdiff_core::store::DiffSide;
use rune::{ScrollAnchor, Tx};

use crate::rows::DiffRows;
use crate::views::{DIFF_ROWS_KEY, SOURCE_ROWS_KEY};
use crate::{AppState, DiffLayoutMode, MainViewMode, WorkspaceView};

/// Where the main pane was: a file, a line of it and how far it was scrolled.
#[derive(Clone, Debug, PartialEq)]
pub struct MainPlace {
    pub path: String,
    /// The diff of the file, or its source.
    pub view: MainViewMode,
    /// The cursor's line: its side and number.
    pub side: DiffSide,
    pub line: u32,
    /// The row at the top of the pane by its key within the file, and how far the pane was
    /// scrolled into it.
    pub(crate) top: Option<(String, f64)>,
    /// How far down the rendered preview was, as a fraction, while it showed.
    pub(crate) preview: Option<f32>,
    /// The commit whose version of the source was in the pane.
    pub(crate) rev: Option<String>,
    /// The context of the diff that was expanded.
    pub(crate) expanded_gaps: BTreeMap<usize, usize>,
    pub(crate) expand_all_context: bool,
}

/// What the main pane's list last said about its top row, and the scroll offset it was at then:
/// it is asked again only once the pane has moved.
#[derive(Debug, Default)]
pub(crate) struct TopRow {
    /// The layout of the diff the row is a row of.
    layout: Option<DiffLayoutMode>,
    anchor: Option<(String, f64)>,
    asked_at: Option<(u64, f32)>,
    /// The next polls ask in any case: the app moved the pane, and Rune does not always report
    /// a scroll the app asked for.
    ask_again: u8,
}

impl AppState {
    /// Asks the list of the main pane which row is at its top, when the pane has moved since it
    /// last said so. Called by the poll of every frame, so the answer is of the frame on screen
    /// when a key or a press takes the reader away.
    pub(crate) fn track_top_row(&mut self, tx: &mut Tx) {
        if self.preview.active || self.main_pane_is_empty() {
            return;
        }
        let now = (self.main_rows_stamp(), self.preview.text_scroll_offset());
        if self.top_row.asked_at == Some(now) && self.top_row.ask_again == 0 {
            return;
        }
        self.top_row.ask_again = self.top_row.ask_again.saturating_sub(1);
        self.top_row.asked_at = Some(now);
        let list = match self.main_view_mode {
            MainViewMode::Diff => DIFF_ROWS_KEY,
            MainViewMode::Source => SOURCE_ROWS_KEY,
        };
        tx.read_anchors(list, 1, move |s: &mut AppState, anchors, _| {
            // Another file came into the pane between the question and the answer.
            if s.main_rows_stamp() != now.0 {
                return;
            }
            // The list can still be the one of the file that was in the pane before: its rows
            // carry another mark.
            let mark = s.main_row_key("");
            s.top_row.anchor = anchors
                .into_iter()
                .next()
                .and_then(|a| Some((a.key.strip_prefix(&mark)?.to_string(), a.local_offset)));
        });
    }

    /// Keeps the reader's place when the diff changes its layout, by hand or because the pane
    /// became wider or narrower: the line at the top of the pane stays there. Called by the
    /// poll of every frame, after [`Self::track_top_row`].
    ///
    /// The other layout has other rows, and a selection of code does not survive that: it is
    /// said, or a copy would take the line of the cursor in its place.
    pub(crate) fn follow_layout(&mut self, tx: &Tx) {
        let layout = self.shown_layout();
        let before = self.top_row.layout.replace(layout);
        let Some(before) = before.filter(|&before| before != layout) else {
            return;
        };
        if crate::copy_ui::code_is_selected(tx) {
            self.status_message = Some(
                "The diff is drawn in another layout, so nothing is selected any more.".into(),
            );
        }
        let stamp = self.main_rows_stamp();
        let Some(focused) = self.focused.as_ref().filter(|_| {
            self.main_view_mode == MainViewMode::Diff
                && !self.preview.active
                && self.place_scroll.is_none()
                && self.top_row.asked_at.map(|(rev, _)| rev) == Some(stamp)
        }) else {
            return;
        };
        let Some((key, into)) = &self.top_row.anchor else {
            return;
        };
        let threads = self.threads_in_pane();
        let old = DiffRows::build_with_threads(Some(focused), before, &threads, self.pr_threads());
        let line = (0..old.len())
            .find(|&row| old.key(row, focused) == *key)
            .and_then(|row| old.line_at(row, focused));
        // A row that is no line, a hunk's header or a comment, has one key in both layouts.
        let rows = self.diff_rows();
        let key = line
            .and_then(|(side, line)| rows.row_of_line(side, line))
            .map_or_else(|| key.clone(), |row| rows.key(row, focused));
        let top = (key, *into);
        self.top_row.anchor = Some(top.clone());
        self.place_scroll = Some(top);
    }

    /// The app moves the main pane: which row is at its top then is asked in any case.
    pub(crate) fn main_pane_was_moved(&mut self) {
        self.top_row.ask_again = 2;
    }

    /// What the main pane shows and where, or `None` while it shows no file.
    pub fn main_place(&self) -> Option<MainPlace> {
        // While a place is being returned to, it is still where the reader is.
        if let Some(place) = &self.returning_to {
            return Some(place.clone());
        }
        let path = self.shown_path()?.to_string();
        let (side, line, _) = self.active_diff_cursor.unwrap_or((DiffSide::New, 1, None));
        Some(MainPlace {
            path,
            view: self.main_view_mode,
            side,
            line,
            top: self.top_row.anchor.clone().filter(|_| {
                self.top_row.asked_at.map(|(rev, _)| rev) == Some(self.main_rows_stamp())
            }),
            preview: self.preview.active.then(|| self.preview.preview_fraction()),
            rev: self.source_rev.clone(),
            expanded_gaps: self.diff_opts.expanded_gaps.clone(),
            expand_all_context: self.diff_opts.expand_all_context,
        })
    }

    /// Whether the pane shows `place` already, so that only the cursor and the scroll position
    /// have to go back.
    fn pane_shows(&self, place: &MainPlace) -> bool {
        self.shows_selected_file()
            && self.shown_path() == Some(place.path.as_str())
            && self.main_view_mode == place.view
            && self.source_rev == place.rev
            && self.pending_load().is_none()
            && !self.is_reloading()
    }

    /// Brings `place` back: its file, the cursor's line and the scroll position. The file is
    /// loaded when it is not in the pane, and the rest follows when it has arrived.
    ///
    /// Returns whether the review has the file: a changed file that is no change any more has
    /// no diff to return to, unless its text from before is still being read.
    pub(crate) fn open_place(&mut self, place: MainPlace) -> bool {
        let changed = self.entries.iter().any(|e| e.stat.path == place.path)
            || self.still_read_change(&place.path).is_some();
        if place.view == MainViewMode::Diff && (!changed || self.view() != WorkspaceView::Review) {
            return false;
        }
        self.clear_pending_jump();
        if self.pane_shows(&place) {
            self.returning_to = Some(place.clone());
            self.arrive_at_place(&place.path);
            return true;
        }
        self.diff_opts.expanded_gaps = place.expanded_gaps.clone();
        self.diff_opts.expand_all_context = place.expand_all_context;
        self.returning_to = Some(place.clone());
        match (place.view, &place.rev) {
            (MainViewMode::Diff, _) => self.select_file(&place.path),
            (MainViewMode::Source, Some(rev)) => {
                self.open_repo_file_at_rev(&place.path, rev, place.line);
            }
            (MainViewMode::Source, None) => self.load_source(&place.path),
        }
        true
    }

    /// A file arrived in the pane. When it is the one being returned to, the cursor goes to its
    /// line and the pane to where it was scrolled; any other file ends the return.
    pub(crate) fn arrive_at_place(&mut self, loaded: &str) {
        let Some(place) = self.returning_to.take() else {
            return;
        };
        if place.path != loaded || place.view != self.main_view_mode {
            return;
        }
        let line = match place.view {
            MainViewMode::Diff => self.diff_rows().nearest_line(place.side, place.line),
            MainViewMode::Source => {
                let count = self.source_lines().len() as u32;
                (count > 0).then(|| place.line.clamp(1, count))
            }
        };
        if let Some(line) = line {
            self.active_diff_cursor = Some((place.side, line, None));
        }
        self.highlighted_line = None;
        self.pending_scroll_key = None;
        self.pending_scroll_then = None;
        if place.preview.is_some() != self.preview.active && self.preview_subject().is_some() {
            self.toggle_preview();
        }
        match place.preview {
            Some(fraction) if self.preview.active => self.preview.return_to_fraction(fraction),
            _ => self.place_scroll = place.top.filter(|_| !self.preview.active),
        }
        // Without a row to put at the top the cursor's line is what has to be in view.
        if self.place_scroll.is_none() && !self.preview.active {
            self.scroll_to_cursor_line();
        }
    }

    /// The cursor's line is brought into view by the next poll.
    fn scroll_to_cursor_line(&mut self) {
        if let Some((side, line)) = self.cursor_line() {
            self.pending_scroll_key = Some(match self.main_view_mode {
                MainViewMode::Diff => self.diff_line_key(side, line),
                MainViewMode::Source => self.source_line_key(line),
            });
        }
    }

    /// Whether the file in the pane still has the row `key`.
    fn pane_has_row(&self, key: &str) -> bool {
        match self.main_view_mode {
            MainViewMode::Source => key
                .strip_prefix("source-line-")
                .and_then(|n| n.parse::<usize>().ok())
                .is_some_and(|n| (1..=self.source_lines().len()).contains(&n)),
            MainViewMode::Diff => {
                let rows = self.diff_rows();
                self.focused
                    .as_ref()
                    .is_some_and(|f| (0..rows.len()).any(|row| rows.key(row, f) == key))
            }
        }
    }

    /// Moves the pane to where the place it returned to was scrolled. Returns whether it asked
    /// for that; it then goes before any other scroll that was asked for.
    pub(crate) fn apply_place_scroll(&mut self, tx: &mut Tx) -> bool {
        let Some((key, into)) = self.place_scroll.take() else {
            return false;
        };
        if !self.pane_has_row(&key) {
            // The row is gone from the file: the cursor's line is what is left of the place.
            self.scroll_to_cursor_line();
            return false;
        }
        tx.scroll_to_anchor(ScrollAnchor::new(self.main_row_key(&key), into));
        self.pending_scroll_top = false;
        self.pending_scroll_key = None;
        self.pending_scroll_then = None;
        true
    }
}
