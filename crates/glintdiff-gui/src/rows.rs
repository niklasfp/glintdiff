//! Row models of the lists that can be long: the diff, the Source view, the file navigator and
//! the command palette.
//!
//! Each list is one flat sequence of rows, so a row is addressed by its index. A model holds
//! only what says which row is where (indexes into the data in `AppState`); what a row shows
//! is read from that data when the row is drawn. `views.rs` hands a model to Rune's virtual
//! rows, which build the rows in view by index, so a frame costs what is on screen, not what
//! is in the file or the change set.
//!
//! The models are kept in `AppState` ([`RowCache`]) and rebuilt when the data they were made
//! from changes: whoever replaces `focused` or `source_view` calls
//! [`AppState::main_rows_changed`], and whoever changes which files the navigator lists, or
//! their order, calls [`AppState::nav_rows_changed`]. The small settings a model also
//! depends on (layout, filter, mode, scope, collapsed groups, the palette's query) are
//! compared each time, so setting one of those needs no call.
//!
//! Nothing in this module draws: it has no Rune types, and its tests are plain unit tests.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::diff::{DiffLine, DiffLineKind};
use glintdiff_core::git::{FlatTreeRow, flatten_directory_tree};
use glintdiff_core::providers::PrReviewThread;
use glintdiff_core::review_threads::{PlacedThread, ThreadPlace};
use glintdiff_core::search::SearchMatch;
use glintdiff_core::store::{AnchorKind, CommentProposal, DerivedStatus, DiffSide, ReviewComment};
use glintdiff_core::workspace_view::{TreeBadge, WorkspaceView};
use glintdiff_core::{FocusedFileView, ReviewedFileEntry};

use crate::changes_ui::NextFile;
use crate::overview_ui::OverviewPage;
use crate::review_bar::{BarPlace, ReviewBar};
use crate::{
    AppState, DiffLayoutMode, NavFilter, NavScope, NavViewMode, PaletteEntry, PaletteGroup,
};

// ----- The diff ---------------------------------------------------------------------------

/// One row of the diff pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffRow {
    /// A comment on the file as a whole, above the hunks. `comment` indexes
    /// `FocusedFileView::comments`.
    FileComment { comment: usize },
    /// The "hidden lines" row that expands context. `gap` is the gap's index: the hunk it
    /// stands before, or the number of hunks for the one after the last hunk.
    Gap { gap: usize },
    /// The header of a hunk, which is also the top of its card.
    HunkHeader { hunk: usize },
    /// A line of a hunk: `line` indexes `DiffHunk::lines` in the Unified layout and
    /// `DiffHunk::side_by_side` in the Split layout.
    Line { hunk: usize, line: usize },
    /// A comment inside the card of hunk `hunk`: under the line it is anchored to, or, for a
    /// comment on the hunk itself, under the hunk's header.
    LineComment { hunk: usize, comment: usize },
    /// A pull request thread on the file as a whole, or one that cannot be placed on a line
    /// (it says why), above the hunks. `thread` indexes [`DiffRows::threads`].
    FileThread { thread: usize },
    /// A pull request thread under the line it is on, inside the card of hunk `hunk`.
    /// `thread` indexes [`DiffRows::threads`].
    LineThread { hunk: usize, thread: usize },
    /// A comment the assistant suggests for the file, above its hunks. `suggestion` indexes
    /// the drafts the rows show ([`DiffRows::suggestion_of_row`]).
    FileSuggestion { suggestion: usize },
    /// One for a line or a hunk, inside the card of hunk `hunk`.
    LineSuggestion { hunk: usize, suggestion: usize },
    /// The last row of a file on the Changes tab: which file is next, and the button that
    /// goes there.
    NextFile,
}

impl DiffRow {
    /// Whether the row is part of a hunk's card (its header, a line, a comment in the card).
    pub fn in_card(self) -> bool {
        matches!(
            self,
            Self::HunkHeader { .. }
                | Self::Line { .. }
                | Self::LineComment { .. }
                | Self::LineThread { .. }
                | Self::LineSuggestion { .. }
        )
    }

    /// Whether the row is a comment card: a comment of the reviewer's, a thread from GitHub or a
    /// comment the assistant suggests.
    pub fn is_card(self) -> bool {
        matches!(
            self,
            Self::FileComment { .. }
                | Self::LineComment { .. }
                | Self::FileThread { .. }
                | Self::LineThread { .. }
                | Self::FileSuggestion { .. }
                | Self::LineSuggestion { .. }
        )
    }

    /// Whether the row starts a block of its own: blocks are set apart from what is above.
    pub fn starts_block(self) -> bool {
        matches!(
            self,
            Self::FileComment { .. }
                | Self::FileThread { .. }
                | Self::FileSuggestion { .. }
                | Self::Gap { .. }
                | Self::HunkHeader { .. }
                | Self::NextFile
        )
    }
}

/// The side and the number a line of the Unified layout is known by: a context or added line
/// by its number in the new file, a deleted line by its number in the old one.
pub fn unified_line_anchor(line: &DiffLine) -> (DiffSide, Option<u32>) {
    match line.kind {
        DiffLineKind::Context => (DiffSide::New, line.new_line.or(line.old_line)),
        DiffLineKind::Added => (DiffSide::New, line.new_line),
        DiffLineKind::Deleted => (DiffSide::Old, line.old_line),
    }
}

/// The rows of the diff of one file in one layout, in the order they are shown.
///
/// A file that has no lines to show (a binary file, one over the size cap, a submodule
/// pointer) has no rows: the pane shows a notice for those, and the file's comments under it.
#[derive(Debug, PartialEq, Eq)]
pub struct DiffRows {
    layout: DiffLayoutMode,
    rows: Vec<DiffRow>,
    /// `(line number, row)` for every line of the old file that has a row, by line number.
    old_lines: Vec<(u32, usize)>,
    /// The same for the new file.
    new_lines: Vec<(u32, usize)>,
    /// `(row, n)` for a row that shows a comment on a hunk a further time: hunks with the
    /// same changed lines have one hash, and the comment is under each. `n` counts the hunks
    /// above that show it. By row.
    repeats: Vec<(usize, usize)>,
    /// The pull request threads of the file the rows show, with their places; the thread
    /// rows index it. A thread is shown once.
    threads: Vec<PlacedThread>,
    /// The host's id of each of `threads`, for the rows' keys.
    thread_ids: Vec<String>,
    /// The ids of the suggested comments the rows show; each is shown once.
    suggestion_ids: Vec<i64>,
}

impl DiffRows {
    fn empty(layout: DiffLayoutMode) -> Self {
        Self {
            layout,
            rows: Vec::new(),
            old_lines: Vec::new(),
            new_lines: Vec::new(),
            repeats: Vec::new(),
            threads: Vec::new(),
            thread_ids: Vec::new(),
            suggestion_ids: Vec::new(),
        }
    }

    /// The rows of `focused` in `layout`, without pull request threads and suggestions.
    pub fn build(focused: Option<&FocusedFileView>, layout: DiffLayoutMode) -> Self {
        Self::build_with(focused, layout, &[], &[], &[])
    }

    /// The rows of `focused` in `layout`, with `threads`, the pull request's threads placed in
    /// the file's diff (`review_threads::placed_in_file`); `all` is the pull request's threads,
    /// which they index. A thread on a line goes under it after the reviewer's comments there;
    /// one on the file, or one that has no line in the diff, goes above the hunks after the
    /// file's comments.
    ///
    /// Of `suggestions`, the comments the assistant suggests in the review, the ones on this
    /// file follow the comments and threads of their place. One on a line or a hunk the diff
    /// does not have shows in the assistant's panel only.
    pub fn build_with(
        focused: Option<&FocusedFileView>,
        layout: DiffLayoutMode,
        threads: &[PlacedThread],
        all: &[PrReviewThread],
        suggestions: &[CommentProposal],
    ) -> Self {
        let mut out = Self::empty(layout);
        let Some(focused) = focused else {
            return out;
        };
        if focused.has_no_lines() {
            return out;
        }
        let mut threads_on_old: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut threads_on_new: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut file_threads: Vec<usize> = Vec::new();
        for placed in threads {
            let Some(thread) = all.get(placed.index) else {
                continue;
            };
            let at = out.threads.len();
            out.threads.push(*placed);
            out.thread_ids.push(thread.id.clone());
            match placed.place {
                ThreadPlace::Line { side, line } => match side {
                    DiffSide::Old => threads_on_old.entry(line).or_default().push(at),
                    DiffSide::New => threads_on_new.entry(line).or_default().push(at),
                },
                ThreadPlace::File | ThreadPlace::Unplaced(_) => file_threads.push(at),
            }
        }

        // The comments under a line or a hunk's header, found once instead of once per row.
        let mut on_old: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut on_new: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut on_hunk: HashMap<&str, Vec<usize>> = HashMap::new();
        // How many hunks so far showed the comments on a hash.
        let mut shown_by: HashMap<&str, usize> = HashMap::new();
        for (index, comment) in focused.comments.iter().enumerate() {
            match comment.anchor_kind {
                AnchorKind::File => out.rows.push(DiffRow::FileComment { comment: index }),
                AnchorKind::Line | AnchorKind::Range => {
                    if let Some(line) = comment.start_line {
                        let by_line = match comment.side {
                            DiffSide::Old => &mut on_old,
                            DiffSide::New => &mut on_new,
                        };
                        by_line.entry(line).or_default().push(index);
                    }
                }
                // A comment on a hunk names it by the hash of its changed lines. One whose
                // hunk the diff does not have (the lines were edited since, or are not a hunk
                // of their own with these options) is not in the pane.
                AnchorKind::Hunk => {
                    if let Some(hash) = comment.hunk_hash.as_deref() {
                        on_hunk.entry(hash).or_default().push(index);
                    }
                }
                AnchorKind::Branch => {}
            }
        }
        out.rows.extend(
            file_threads
                .into_iter()
                .map(|thread| DiffRow::FileThread { thread }),
        );

        let mut suggested_on_line: HashMap<(DiffSide, u32), Vec<usize>> = HashMap::new();
        let mut suggested_on_hunk: HashMap<&str, Vec<usize>> = HashMap::new();
        for draft in suggestions {
            if !crate::suggestion_ui::is_on(draft, &focused.stat.path) {
                continue;
            }
            let at = out.suggestion_ids.len();
            out.suggestion_ids.push(draft.id);
            match (
                draft.anchor_kind,
                draft.start_line,
                draft.hunk_hash.as_deref(),
            ) {
                (AnchorKind::Line | AnchorKind::Range, Some(line), _) => {
                    let on = suggested_on_line.entry((draft.side, line));
                    on.or_default().push(at);
                }
                (AnchorKind::Hunk, _, Some(hash)) => {
                    suggested_on_hunk.entry(hash).or_default().push(at);
                }
                _ => out.rows.push(DiffRow::FileSuggestion { suggestion: at }),
            }
        }

        for (hunk_index, hunk) in focused.diff.hunks.iter().enumerate() {
            if hunk.hidden_before > 0 {
                out.rows.push(DiffRow::Gap { gap: hunk_index });
            }
            out.rows.push(DiffRow::HunkHeader { hunk: hunk_index });
            // Hunks with the same changed lines have the same hash: a comment on one of them
            // is under each, as their review state is one.
            if let Some(found) = on_hunk.get(hunk.hunk_hash.as_str()) {
                let before = shown_by.entry(hunk.hunk_hash.as_str()).or_default();
                for &comment in found {
                    if *before > 0 {
                        out.repeats.push((out.rows.len(), *before));
                    }
                    out.rows.push(DiffRow::LineComment {
                        hunk: hunk_index,
                        comment,
                    });
                }
                *before += 1;
            }
            // Hunks with the same lines: a draft shows under the first, since it is one draft.
            let on_hunk = suggested_on_hunk.remove(hunk.hunk_hash.as_str());
            let suggested = |suggestion| DiffRow::LineSuggestion {
                hunk: hunk_index,
                suggestion,
            };
            out.rows
                .extend(on_hunk.into_iter().flatten().map(suggested));
            let count = match layout {
                DiffLayoutMode::Unified => hunk.lines.len(),
                DiffLayoutMode::SideBySide => hunk.side_by_side.len(),
            };
            for line_index in 0..count {
                let (old, new) = match layout {
                    DiffLayoutMode::Unified => {
                        let line = &hunk.lines[line_index];
                        (line.old_line, line.new_line)
                    }
                    DiffLayoutMode::SideBySide => {
                        let pair = &hunk.side_by_side[line_index];
                        (
                            pair.left.as_ref().and_then(|l| l.old_line),
                            pair.right.as_ref().and_then(|l| l.new_line),
                        )
                    }
                };
                let row = out.rows.len();
                out.rows.push(DiffRow::Line {
                    hunk: hunk_index,
                    line: line_index,
                });
                if let Some(n) = old {
                    out.old_lines.push((n, row));
                }
                if let Some(n) = new {
                    out.new_lines.push((n, row));
                }
                // Comments keep the order they are stored in, whichever side they are on.
                let mut under: Vec<usize> = Vec::new();
                if let Some(found) = old.and_then(|n| on_old.get(&n)) {
                    under.extend(found);
                }
                if let Some(found) = new.and_then(|n| on_new.get(&n)) {
                    under.extend(found);
                }
                under.sort_unstable();
                out.rows
                    .extend(under.into_iter().map(|comment| DiffRow::LineComment {
                        hunk: hunk_index,
                        comment,
                    }));
                let mut thread_rows: Vec<usize> = Vec::new();
                if let Some(found) = old.and_then(|n| threads_on_old.remove(&n)) {
                    thread_rows.extend(found);
                }
                if let Some(found) = new.and_then(|n| threads_on_new.remove(&n)) {
                    thread_rows.extend(found);
                }
                thread_rows.sort_unstable();
                out.rows
                    .extend(thread_rows.into_iter().map(|thread| DiffRow::LineThread {
                        hunk: hunk_index,
                        thread,
                    }));
                let on_line = [
                    old.map(|n| (DiffSide::Old, n)),
                    new.map(|n| (DiffSide::New, n)),
                ]
                .into_iter()
                .flatten()
                .filter_map(|line| suggested_on_line.remove(&line));
                out.rows.extend(on_line.flatten().map(suggested));
            }
        }
        if focused.diff.hidden_after > 0 {
            out.rows.push(DiffRow::Gap {
                gap: focused.diff.hunks.len(),
            });
        }

        // Line numbers rise through a diff. Should a diff ever repeat one, the first row wins.
        for lines in [&mut out.old_lines, &mut out.new_lines] {
            lines.sort_by_key(|&(line, row)| (line, row));
            lines.dedup_by_key(|&mut (line, _)| line);
        }
        out
    }

    /// The same rows with the one that names the next file after them. A diff without rows
    /// has none: the pane shows it under what it shows instead.
    pub fn with_next_file(mut self) -> Self {
        if !self.rows.is_empty() {
            self.rows.push(DiffRow::NextFile);
        }
        self
    }

    pub fn layout(&self) -> DiffLayoutMode {
        self.layout
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, row: usize) -> Option<DiffRow> {
        self.rows.get(row).copied()
    }

    pub fn rows(&self) -> &[DiffRow] {
        &self.rows
    }

    /// Whether `row` is the last row of its hunk's card.
    pub fn ends_card(&self, row: usize) -> bool {
        self.get(row).is_some_and(DiffRow::in_card)
            && !matches!(
                self.get(row + 1),
                Some(
                    DiffRow::Line { .. }
                        | DiffRow::LineComment { .. }
                        | DiffRow::LineThread { .. }
                        | DiffRow::LineSuggestion { .. }
                )
            )
    }

    /// The row that shows line `line` of the old or the new file, if the diff has it.
    pub fn row_of_line(&self, side: DiffSide, line: u32) -> Option<usize> {
        let lines = match side {
            DiffSide::Old => &self.old_lines,
            DiffSide::New => &self.new_lines,
        };
        lines
            .binary_search_by_key(&line, |&(n, _)| n)
            .ok()
            .map(|at| lines[at].1)
    }

    /// The line a row shows, as the side and number a cursor on that row would have: the new
    /// file's line where the row has one, else the old file's. `None` for rows that are not
    /// lines, and when `focused` is not the file these rows were built from.
    pub fn line_at(&self, row: usize, focused: &FocusedFileView) -> Option<(DiffSide, u32)> {
        let DiffRow::Line { hunk, line } = self.get(row)? else {
            return None;
        };
        let hunk = focused.diff.hunks.get(hunk)?;
        match self.layout {
            DiffLayoutMode::Unified => {
                let (side, number) = unified_line_anchor(hunk.lines.get(line)?);
                Some((side, number?))
            }
            DiffLayoutMode::SideBySide => {
                let pair = hunk.side_by_side.get(line)?;
                let new = pair.right.as_ref().and_then(|l| l.new_line);
                let old = pair.left.as_ref().and_then(|l| l.old_line);
                new.map(|n| (DiffSide::New, n))
                    .or(old.map(|n| (DiffSide::Old, n)))
            }
        }
    }

    /// The row `steps` line rows away from `row`, down for a positive number: where a cursor
    /// that rests on lines ends up. Whatever else is between two lines (a hunk header, a gap,
    /// a comment, a kind of row added later) is stepped over, and the walk stops at the first
    /// and the last line of the diff. `row` itself when there is no line that way.
    pub fn step_lines(&self, row: usize, steps: isize) -> usize {
        let mut at = row;
        let mut probe = row;
        for _ in 0..steps.unsigned_abs() {
            let found = if steps > 0 {
                (probe + 1..self.rows.len()).find(|&r| self.is_line(r))
            } else {
                (0..probe.min(self.rows.len()))
                    .rev()
                    .find(|&r| self.is_line(r))
            };
            match found {
                Some(next) => (at, probe) = (next, next),
                None => break,
            }
        }
        at
    }

    fn is_line(&self, row: usize) -> bool {
        matches!(self.rows.get(row), Some(DiffRow::Line { .. }))
    }

    /// The first row that is a line.
    pub fn first_line_row(&self) -> Option<usize> {
        (0..self.rows.len()).find(|&row| self.is_line(row))
    }

    /// The last row that is a line.
    pub fn last_line_row(&self) -> Option<usize> {
        (0..self.rows.len()).rev().find(|&row| self.is_line(row))
    }

    /// The hunk a row belongs to: the row of its header, of one of its lines or of a comment
    /// under one. `None` for a row outside the hunks.
    pub fn hunk_at(&self, row: usize) -> Option<usize> {
        match self.get(row)? {
            DiffRow::HunkHeader { hunk }
            | DiffRow::Line { hunk, .. }
            | DiffRow::LineComment { hunk, .. }
            | DiffRow::LineThread { hunk, .. }
            | DiffRow::LineSuggestion { hunk, .. } => Some(hunk),
            DiffRow::FileComment { .. }
            | DiffRow::FileThread { .. }
            | DiffRow::FileSuggestion { .. }
            | DiffRow::Gap { .. }
            | DiffRow::NextFile => None,
        }
    }

    /// The row of a hunk's header.
    pub fn hunk_header_row(&self, hunk: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| *row == DiffRow::HunkHeader { hunk })
    }

    /// The row of the first line of a hunk.
    pub fn first_line_of_hunk(&self, hunk: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, DiffRow::Line { hunk: h, .. } if *h == hunk))
    }

    /// The line of the new side that row `row` shows or, for a row that shows a deleted line
    /// only, that the first row after it shows; the last one before it at the end of the
    /// diff.
    pub fn new_line_near(&self, row: usize, focused: &FocusedFileView) -> Option<u32> {
        let new_line = |row: usize| match self.line_at(row, focused) {
            Some((DiffSide::New, line)) => Some(line),
            _ => None,
        };
        let walk = |step: isize| {
            let mut at = row;
            loop {
                if let Some(line) = new_line(at) {
                    return Some(line);
                }
                let next = self.step_lines(at, step);
                if next == at {
                    return None;
                }
                at = next;
            }
        };
        walk(1).or_else(|| walk(-1))
    }

    /// The line on `side` that is shown and nearest to `line`: `line` itself when the diff
    /// shows it, else the next one below it, else the last one above. For a cursor whose
    /// line is no longer shown after the diff was computed again.
    pub fn nearest_line(&self, side: DiffSide, line: u32) -> Option<u32> {
        let lines = match side {
            DiffSide::Old => &self.old_lines,
            DiffSide::New => &self.new_lines,
        };
        let at = lines.partition_point(|&(n, _)| n < line);
        lines.get(at).or(lines.last()).map(|&(n, _)| n)
    }

    /// How many lines a row takes on average when a line of code holds `columns` characters
    /// before it wraps. A row that is not a line counts as one.
    ///
    /// The list takes rows it has not laid out to be this tall, so the nearer this is to the
    /// truth, the less the list's height is corrected while it is scrolled through.
    pub fn average_lines(&self, focused: &FocusedFileView, columns: usize) -> f32 {
        if self.rows.is_empty() {
            return 1.0;
        }
        let wrapped =
            |line: Option<&DiffLine>| line.map_or(1, |l| lines_at(l.content.len(), columns));
        let mut total = 0usize;
        for row in &self.rows {
            total += match *row {
                DiffRow::Line { hunk, line } => {
                    let hunk = focused.diff.hunks.get(hunk);
                    match self.layout {
                        DiffLayoutMode::Unified => wrapped(hunk.and_then(|h| h.lines.get(line))),
                        DiffLayoutMode::SideBySide => {
                            let pair = hunk.and_then(|h| h.side_by_side.get(line));
                            wrapped(pair.and_then(|p| p.left.as_ref()))
                                .max(wrapped(pair.and_then(|p| p.right.as_ref())))
                        }
                    }
                }
                _ => 1,
            };
        }
        total as f32 / self.rows.len() as f32
    }

    /// The key of a row: what the row is, not where it is, so a row keeps its key (and with it
    /// its measured height and its place on screen) when the diff is computed again with
    /// other options. Unique within the rows of one file.
    pub fn key(&self, row: usize, focused: &FocusedFileView) -> String {
        let comment_key = |comment: usize| match focused.comments.get(comment) {
            Some(c) => format!("diff-comment-{}", c.id),
            None => format!("diff-comment-at-{row}"),
        };
        let thread_key = |thread: usize| match self.thread_ids.get(thread) {
            Some(id) => format!("diff-thread-{id}"),
            None => format!("diff-thread-at-{row}"),
        };
        match self.get(row) {
            Some(row @ (DiffRow::FileSuggestion { .. } | DiffRow::LineSuggestion { .. })) => {
                format!(
                    "diff-suggestion-{}",
                    self.suggestion_of_row(row).unwrap_or_default()
                )
            }
            Some(DiffRow::FileThread { thread } | DiffRow::LineThread { thread, .. }) => {
                thread_key(thread)
            }
            Some(DiffRow::FileComment { comment }) => comment_key(comment),
            Some(DiffRow::LineComment { comment, .. }) => {
                // A comment on a hunk has a row under every hunk with that hash: the rows
                // after the first say which one of them they are.
                match self.repeats.binary_search_by_key(&row, |&(at, _)| at) {
                    Ok(found) => {
                        format!("{}-repeat-{}", comment_key(comment), self.repeats[found].1)
                    }
                    Err(_) => comment_key(comment),
                }
            }
            // A gap is known by where the hunk above it ends, and a hunk by where it starts:
            // the index of either changes when the diff is computed again with other options.
            // Expanding a gap moves the start of the hunk under it, so the gap's own row must
            // not be named after that: it is the row that was pressed, and it keeps its place
            // while the lines it reveals come in below it.
            Some(DiffRow::Gap { gap }) => {
                let hunks = &focused.diff.hunks;
                match gap.checked_sub(1).and_then(|above| hunks.get(above)) {
                    _ if gap >= hunks.len() => "diff-gap-end".to_string(),
                    Some(above) => format!(
                        "diff-gap-after-{}-{}",
                        above.old_start + above.old_count,
                        above.new_start + above.new_count
                    ),
                    None => "diff-gap-top".to_string(),
                }
            }
            Some(DiffRow::HunkHeader { hunk }) => match focused.diff.hunks.get(hunk) {
                Some(hunk) => format!("hunk-card-{}-{}", hunk.old_start, hunk.new_start),
                None => format!("hunk-card-at-{hunk}"),
            },
            Some(DiffRow::NextFile) => "diff-next-file".to_string(),
            Some(DiffRow::Line { hunk, line }) => {
                let lines = focused.diff.hunks.get(hunk);
                match self.layout {
                    DiffLayoutMode::Unified => {
                        match lines
                            .and_then(|h| h.lines.get(line))
                            .map(unified_line_anchor)
                        {
                            Some((side, Some(number))) => {
                                format!("diff-row-u-{}-{number}", side_tag(side))
                            }
                            _ => format!("diff-row-u-at-{hunk}-{line}"),
                        }
                    }
                    DiffLayoutMode::SideBySide => {
                        let pair = lines.and_then(|h| h.side_by_side.get(line));
                        let old = pair.and_then(|p| p.left.as_ref()).and_then(|l| l.old_line);
                        let new = pair.and_then(|p| p.right.as_ref()).and_then(|l| l.new_line);
                        match (old, new) {
                            (None, None) => format!("diff-row-s-at-{hunk}-{line}"),
                            (old, new) => {
                                let number = |n: Option<u32>| n.map(|n| n.to_string());
                                format!(
                                    "diff-row-s-{}-{}",
                                    number(old).unwrap_or_default(),
                                    number(new).unwrap_or_default()
                                )
                            }
                        }
                    }
                }
            }
            None => String::new(),
        }
    }
}

/// Lines a text of `len` characters takes when a line holds `columns` of them. A line that
/// is not drawn to its end takes what its drawn part takes.
pub(crate) fn lines_at(len: usize, columns: usize) -> usize {
    len.min(glintdiff_core::MAX_LINE_DISPLAY_CHARS)
        .div_ceil(columns.max(1))
        .max(1)
}

fn side_tag(side: DiffSide) -> &'static str {
    match side {
        DiffSide::Old => "old",
        DiffSide::New => "new",
    }
}

impl DiffRows {
    /// The pull request thread a row shows, when the row is a thread: where it is in the pull
    /// request's threads, and where it was placed.
    pub fn thread_of_row(&self, row: DiffRow) -> Option<PlacedThread> {
        match row {
            DiffRow::FileThread { thread } | DiffRow::LineThread { thread, .. } => {
                self.threads.get(thread).copied()
            }
            _ => None,
        }
    }

    /// The id of the suggested comment a row shows, when the row is one.
    pub fn suggestion_of_row(&self, row: DiffRow) -> Option<i64> {
        match row {
            DiffRow::FileSuggestion { suggestion } | DiffRow::LineSuggestion { suggestion, .. } => {
                self.suggestion_ids.get(suggestion).copied()
            }
            _ => None,
        }
    }

    /// The host's id of the thread a row shows.
    pub fn thread_id_of_row(&self, row: DiffRow) -> Option<&str> {
        match row {
            DiffRow::FileThread { thread } | DiffRow::LineThread { thread, .. } => {
                self.thread_ids.get(thread).map(String::as_str)
            }
            _ => None,
        }
    }
}

/// The comment a row shows, when the row is a comment and `focused` still has it.
pub fn comment_of_row(row: DiffRow, focused: &FocusedFileView) -> Option<&ReviewComment> {
    match row {
        DiffRow::FileComment { comment } | DiffRow::LineComment { comment, .. } => {
            focused.comments.get(comment)
        }
        _ => None,
    }
}

// ----- The Source view --------------------------------------------------------------------

/// Where each line of a file's text is, so line `n` is found without walking the text. Row
/// `i` of the Source view is line `i + 1`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SourceLines {
    ranges: Vec<Range<usize>>,
}

impl SourceLines {
    /// The lines of `text`, split as `str::lines` splits them.
    pub fn of(text: &str) -> Self {
        let mut ranges = Vec::new();
        let mut start = 0;
        for piece in text.split_inclusive('\n') {
            let content = match piece.strip_suffix('\n') {
                Some(line) => line.strip_suffix('\r').unwrap_or(line),
                None => piece,
            };
            ranges.push(start..start + content.len());
            start += piece.len();
        }
        Self { ranges }
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// How many lines a line of the file takes on average when a line holds `columns`
    /// characters before it wraps (see [`DiffRows::average_lines`]).
    pub fn average_lines(&self, columns: usize) -> f32 {
        if self.ranges.is_empty() {
            return 1.0;
        }
        let total: usize = self
            .ranges
            .iter()
            .map(|range| lines_at(range.len(), columns))
            .sum();
        total as f32 / self.ranges.len() as f32
    }

    /// Line `index` (from 0) of `text`, which must be the text these lines were found in:
    /// `None` when it is not, or when there is no such line.
    pub fn line<'a>(&self, text: &'a str, index: usize) -> Option<&'a str> {
        text.get(self.ranges.get(index)?.clone())
    }
}

// ----- The file navigator -----------------------------------------------------------------

/// One row of the file navigator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavRow {
    /// The heading of a triage group.
    Bucket {
        bucket: TriageBucket,
        count: usize,
        collapsed: bool,
    },
    /// A changed file in a list that is not a tree. `entry` indexes `AppState::entries`.
    Entry { entry: usize },
    /// A folder or a file of the directory tree; `entry` is the changed file a file row is,
    /// if it is one, and `badge` its change badge.
    Tree {
        row: FlatTreeRow,
        entry: Option<usize>,
        badge: Option<TreeBadge>,
    },
    /// A changed symbol of the file in the pane, under that file. `item` indexes
    /// `ChangesUi::symbols`.
    Symbol { item: usize },
}

/// What the navigator's rows are made from.
pub struct NavInputs<'a> {
    pub entries: &'a [ReviewedFileEntry],
    pub repo_files: &'a [String],
    pub view: WorkspaceView,
    pub scope: NavScope,
    pub mode: NavViewMode,
    pub filter: NavFilter,
    pub collapsed_buckets: &'a HashSet<TriageBucket>,
    pub collapsed_dirs: &'a HashSet<String>,
    /// Whether the order by size of change can be shown: every row has line counts, or will
    /// not get any. While it cannot, that order is path order, so that no row moves each time
    /// the counts of some rows arrive.
    pub counts_settled: bool,
}

/// The rows of the file navigator, in the order they are shown: those of the list, which are
/// kept while the file in the pane changes, and the symbols that come and go with that file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NavRows {
    listed: Rc<Vec<NavRow>>,
    /// The symbols, and the row of the list they are before.
    symbols: Vec<NavRow>,
    symbols_at: usize,
}

impl NavFilter {
    /// Whether the filter lets `entry` through.
    pub fn admits(self, entry: &ReviewedFileEntry) -> bool {
        match self {
            Self::All => true,
            Self::UnreviewedOnly => !entry.is_read(),
            Self::FlaggedOrStaleOnly => entry.needs_attention(),
        }
    }
}

impl NavRows {
    /// The rows of the list, without the symbols of the file in the pane.
    pub fn build(inputs: &NavInputs<'_>) -> Self {
        Self {
            listed: Rc::new(Self::build_listed(inputs)),
            ..Self::default()
        }
    }

    /// These rows with `count` symbols under the file `path`. The rows of the list are shared.
    pub fn with_symbols(&self, path: &str, count: usize, entries: &[ReviewedFileEntry]) -> Self {
        let listed = Self {
            listed: Rc::clone(&self.listed),
            ..Self::default()
        };
        match listed.row_of_file(path, entries) {
            Some(at) if count > 0 => Self {
                symbols: (0..count).map(|item| NavRow::Symbol { item }).collect(),
                symbols_at: at + 1,
                ..listed
            },
            _ => listed,
        }
    }

    /// The row of the file `path`.
    pub fn row_of_file(&self, path: &str, entries: &[ReviewedFileEntry]) -> Option<usize> {
        (0..self.len()).find(|&row| self.file_path(row, entries) == Some(path))
    }

    fn build_listed(inputs: &NavInputs<'_>) -> Vec<NavRow> {
        let entries = inputs.entries;
        // The changed files the filter lets through, as indexes into `entries`.
        let mut shown: Vec<usize> = (0..entries.len())
            .filter(|&i| inputs.filter.admits(&entries[i]))
            .collect();
        let path = |i: usize| entries[i].stat.path.as_str();

        if inputs.scope == NavScope::AllFiles || inputs.mode == NavViewMode::DirectoryTree {
            let changed: HashSet<&str> = entries.iter().map(|e| e.stat.path.as_str()).collect();
            let by_path: HashMap<&str, usize> = entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.stat.path.as_str(), i))
                .collect();
            let (paths, badges_owned) = match inputs.scope {
                NavScope::AllFiles if inputs.view == WorkspaceView::Repo => {
                    // Deleted and renamed-away paths stay in the tree so their badges show.
                    let tree =
                        glintdiff_core::workspace_view::RepoTree::build(inputs.repo_files, entries);
                    (tree.paths, Some(tree.badges))
                }
                NavScope::AllFiles => (inputs.repo_files.to_vec(), None),
                NavScope::Changed => (shown.iter().map(|&i| path(i).to_string()).collect(), None),
            };
            let badge_of = |path: &str| {
                badges_owned
                    .as_ref()
                    .and_then(|badges| badges.get(path).copied())
                    .or_else(|| {
                        by_path
                            .get(path)
                            .map(|&index| TreeBadge::of_review(&entries[index].stat))
                    })
            };
            let rows = flatten_directory_tree(
                &paths.iter().map(String::as_str).collect::<Vec<_>>(),
                inputs.collapsed_dirs,
                &changed,
                true,
            )
            .into_iter()
            .map(|row| {
                let (entry, badge) = match &row {
                    FlatTreeRow::File { path, .. } => {
                        (by_path.get(path.as_str()).copied(), badge_of(path))
                    }
                    FlatTreeRow::Dir { .. } => (None, None),
                };
                NavRow::Tree { row, entry, badge }
            })
            .collect();
            return rows;
        }

        let mut rows = Vec::with_capacity(shown.len() + TriageBucket::ALL.len());
        match inputs.mode {
            NavViewMode::TriageGroups => {
                for bucket in TriageBucket::ALL {
                    let mut group: Vec<usize> = shown
                        .iter()
                        .copied()
                        .filter(|&i| entries[i].effective_bucket == bucket)
                        .collect();
                    if group.is_empty() {
                        continue;
                    }
                    group.sort_by(|&a, &b| path(a).cmp(path(b)));
                    let collapsed = inputs.collapsed_buckets.contains(&bucket);
                    rows.push(NavRow::Bucket {
                        bucket,
                        count: group.len(),
                        collapsed,
                    });
                    if !collapsed {
                        rows.extend(group.into_iter().map(|entry| NavRow::Entry { entry }));
                    }
                }
                return rows;
            }
            NavViewMode::FlatChurn => {
                let churn = |i: usize| {
                    if inputs.counts_settled {
                        entries[i].stat.additions + entries[i].stat.deletions
                    } else {
                        0
                    }
                };
                shown.sort_by(|&a, &b| churn(b).cmp(&churn(a)).then_with(|| path(a).cmp(path(b))));
            }
            NavViewMode::FlatPath => shown.sort_by(|&a, &b| path(a).cmp(path(b))),
            NavViewMode::FlatUnreviewed => {
                let rank = |i: usize| match entries[i].status {
                    _ if entries[i].is_read() => 4,
                    DerivedStatus::Stale => 0,
                    DerivedStatus::Flagged => 1,
                    DerivedStatus::Question => 2,
                    DerivedStatus::Unreviewed => 3,
                    DerivedStatus::Reviewed => 4,
                };
                shown.sort_by(|&a, &b| rank(a).cmp(&rank(b)).then_with(|| path(a).cmp(path(b))));
            }
            NavViewMode::DirectoryTree => unreachable!("the tree is built above"),
        }
        rows.extend(shown.into_iter().map(|entry| NavRow::Entry { entry }));
        rows
    }

    /// Whether `other` has the rows this has, counted, in any order.
    fn same_rows_in_any_order(&self, other: &Self) -> bool {
        let sorted = |rows: &Self| {
            let mut all: Vec<String> = rows.rows().map(|row| format!("{row:?}")).collect();
            all.sort_unstable();
            all
        };
        self.len() == other.len() && sorted(self) == sorted(other)
    }

    pub fn len(&self) -> usize {
        self.listed.len() + self.symbols.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, row: usize) -> Option<&NavRow> {
        match row.checked_sub(self.symbols_at) {
            None => self.listed.get(row),
            Some(below) => self
                .symbols
                .get(below)
                .or_else(|| self.listed.get(row - self.symbols.len())),
        }
    }

    pub fn rows(&self) -> impl Iterator<Item = &NavRow> {
        (0..self.len()).filter_map(|row| self.get(row))
    }

    fn symbol_rows(&self) -> Range<usize> {
        self.symbols_at..self.symbols_at + self.symbols.len()
    }

    /// Which of the rows that are no symbols `row` is; a symbol counts as its file. Symbols come
    /// and go with the file in the pane, so this is what a place in the list is kept as.
    pub fn place_of(&self, row: usize) -> usize {
        let symbols = self.symbol_rows();
        if row < symbols.start || symbols.is_empty() {
            row
        } else if row < symbols.end {
            symbols.start - 1
        } else {
            row - symbols.len()
        }
    }

    /// The row of `place` ([`Self::place_of`]), or the last one when the list is shorter now.
    pub fn row_of_place(&self, place: usize) -> Option<usize> {
        if place >= self.listed.len() {
            return self.len().checked_sub(1);
        }
        let below = place >= self.symbols_at;
        Some(place + if below { self.symbols.len() } else { 0 })
    }

    /// The row `delta` rows from `at` that is not a symbol: symbols are stepped over, unless
    /// the step starts on one. With a `delta` of 0, `at` or the file it is a symbol of.
    pub fn step_over_symbols(&self, at: usize, delta: isize) -> usize {
        if delta != 0 && self.symbol_rows().contains(&at) {
            let last = self.len().saturating_sub(1);
            return at.saturating_add_signed(delta).min(last);
        }
        let last = self.listed.len().saturating_sub(1);
        let place = self.place_of(at).saturating_add_signed(delta).min(last);
        self.row_of_place(place).unwrap_or(at)
    }

    /// The changed file a row stands for, as an index into `AppState::entries`.
    pub fn entry(&self, row: usize) -> Option<usize> {
        match self.get(row)? {
            NavRow::Entry { entry } => Some(*entry),
            NavRow::Tree { entry, .. } => *entry,
            _ => None,
        }
    }

    /// The path of the file a row stands for; `None` for a heading or a folder.
    pub fn file_path<'a>(
        &'a self,
        row: usize,
        entries: &'a [ReviewedFileEntry],
    ) -> Option<&'a str> {
        match self.get(row)? {
            NavRow::Entry { entry } => entries.get(*entry).map(|e| e.stat.path.as_str()),
            NavRow::Tree {
                row: FlatTreeRow::File { path, .. },
                ..
            } => Some(path.as_str()),
            _ => None,
        }
    }

    /// The key of a row. It follows the file, folder or group, not the row's position.
    pub fn key(&self, row: usize, entries: &[ReviewedFileEntry]) -> String {
        match self.get(row) {
            Some(NavRow::Bucket { bucket, .. }) => format!("bucket-{}", bucket.label()),
            Some(NavRow::Entry { entry }) => match entries.get(*entry) {
                Some(e) => format!("file-row-{}", e.stat.path),
                None => format!("file-row-at-{row}"),
            },
            Some(NavRow::Tree { row: tree, .. }) => match tree {
                FlatTreeRow::Dir { dir_path, .. } => format!("tree-dir-{dir_path}"),
                FlatTreeRow::File { path, .. } => format!("tree-file-{path}"),
            },
            Some(NavRow::Symbol { item }) => format!("nav-symbol-{item}"),
            None => String::new(),
        }
    }
}

// ----- The command palette ----------------------------------------------------------------

/// One row of the command palette's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteRow {
    /// The heading above the first entry of a group.
    Heading(PaletteGroup),
    /// An entry: its index among the entries, which is what `AppState::palette_index` counts.
    Entry(usize),
}

/// The entries the palette's query matches, and the rows that show them.
#[derive(Debug, Default)]
pub struct PaletteRows {
    entries: Vec<PaletteEntry>,
    rows: Vec<PaletteRow>,
}

impl PaletteRows {
    pub fn build(entries: Vec<PaletteEntry>) -> Self {
        let mut rows = Vec::with_capacity(entries.len() + 3);
        let mut last = None;
        for (index, entry) in entries.iter().enumerate() {
            if last != Some(entry.group) {
                last = Some(entry.group);
                rows.push(PaletteRow::Heading(entry.group));
            }
            rows.push(PaletteRow::Entry(index));
        }
        Self { entries, rows }
    }

    pub fn entries(&self) -> &[PaletteEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, row: usize) -> Option<PaletteRow> {
        self.rows.get(row).copied()
    }
}

impl PartialEq for PaletteRows {
    /// The same entries in the same order. What an entry does is not compared (an action is
    /// not comparable); its group, label and hint say which entry it is.
    fn eq(&self, other: &Self) -> bool {
        let shown = |e: &PaletteEntry| (e.group, e.label.clone(), e.hint.clone());
        self.rows == other.rows
            && self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .zip(&other.entries)
                .all(|(a, b)| shown(a) == shown(b))
    }
}

// ----- The Branches navigator -------------------------------------------------------------

/// One row of History's list on the left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchRow {
    /// The review that is open.
    Item,
    /// The heading of a section that has rows.
    Section(String),
    /// A worktree, by its index in `AppState::worktrees`.
    Worktree(usize),
    /// A fetched pull request, by its index in `AppState::branches.refs.pull_requests`.
    PullRequest(usize),
    /// A branch or tag, by its index in `AppState::branches.refs.rows`.
    Ref(usize),
    /// A sentence in place of rows: the list was cut, or there is nothing to show.
    Note(String),
}

/// The rows of History's list on the left, in the order they are shown.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BranchRows {
    rows: Vec<BranchRow>,
}

impl BranchRows {
    /// The rows `filter` leaves. `item` is what the review that is open is called.
    pub fn build(
        item: &str,
        refs: &glintdiff_core::refs::RefList,
        worktrees: &[glintdiff_core::refs::WorktreeInfo],
        filter: &str,
    ) -> Self {
        use glintdiff_core::refs::RefKind;
        let needle = filter.trim().to_lowercase();
        let matches = |text: &str| needle.is_empty() || text.to_lowercase().contains(&needle);
        let mut rows = Vec::new();
        if matches(item) {
            rows.push(BranchRow::Item);
        }
        let mut section = |heading: &str, of: Vec<BranchRow>| {
            if !of.is_empty() {
                rows.push(BranchRow::Section(heading.to_string()));
                rows.extend(of);
            }
        };

        let shown = worktrees.iter().enumerate().filter(|(_, worktree)| {
            matches(&worktree.name)
                || worktree.head_branch.as_deref().is_some_and(matches)
                || worktree.issue_keys.iter().any(|key| matches(key))
        });
        let shown = shown.map(|(index, _)| BranchRow::Worktree(index));
        section("Worktrees", shown.collect());

        let shown = refs
            .pull_requests
            .iter()
            .enumerate()
            .filter(|(_, pr)| matches(&pr.title) || matches(&format!("#{}", pr.key.number())));
        let shown = shown.map(|(index, _)| BranchRow::PullRequest(index));
        section("Pull requests fetched here", shown.collect());

        let of_kind = |kind: RefKind| {
            let of = move |(_, row): &(usize, &glintdiff_core::refs::RefEntry)| row.kind == kind;
            let shown = refs.rows.iter().enumerate().filter(of);
            shown.filter(|(_, row)| matches(&row.short_name) || matches(&row.tip_subject))
        };
        let row = |(index, _)| BranchRow::Ref(index);
        section("Branches", of_kind(RefKind::LocalBranch).map(row).collect());
        // They come by name, so the branches of one remote stand together.
        let mut remotes: Vec<(&str, Vec<BranchRow>)> = Vec::new();
        for (index, entry) in of_kind(RefKind::RemoteBranch) {
            let remote = entry.short_name.split('/').next().unwrap_or_default();
            match remotes.iter_mut().find(|(name, _)| *name == remote) {
                Some((_, of)) => of.push(BranchRow::Ref(index)),
                None => remotes.push((remote, vec![BranchRow::Ref(index)])),
            }
        }
        for (remote, of) in remotes {
            section(&format!("On {remote}"), of);
        }
        section("Tags", of_kind(RefKind::Tag).map(row).collect());

        if refs.truncated {
            rows.push(BranchRow::Note(
                "More refs exist than are listed.".to_string(),
            ));
        }
        if rows.is_empty() {
            rows.push(BranchRow::Note(
                "No branch or tag matches the filter.".to_string(),
            ));
        }
        Self { rows }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn rows(&self) -> &[BranchRow] {
        &self.rows
    }

    pub fn get(&self, index: usize) -> Option<&BranchRow> {
        self.rows.get(index)
    }

    pub fn is_actionable(&self, index: usize) -> bool {
        matches!(
            self.rows.get(index),
            Some(
                BranchRow::Item
                    | BranchRow::Worktree(_)
                    | BranchRow::PullRequest(_)
                    | BranchRow::Ref(_)
            )
        )
    }

    /// The row's identity for the list: a ref by its full name, a worktree by its key.
    pub fn key(&self, index: usize, s: &AppState) -> String {
        match self.rows.get(index) {
            Some(BranchRow::Item) => "branch-item".to_string(),
            Some(BranchRow::Section(label)) => format!("branch-section-{label}"),
            Some(BranchRow::PullRequest(index)) => s
                .branches
                .refs
                .pull_requests
                .get(*index)
                .map(|pr| format!("branch-pr-{}", pr.key.head_ref()))
                .unwrap_or_else(|| format!("branch-pr-{index}")),
            Some(BranchRow::Worktree(index)) => s
                .worktrees
                .get(*index)
                .map(|worktree| format!("branch-worktree-{}", worktree.key()))
                .unwrap_or_else(|| format!("branch-worktree-{index}")),
            Some(BranchRow::Ref(index)) => s
                .branches
                .refs
                .rows
                .get(*index)
                .map(|entry| format!("branch-ref-{}", entry.full_name))
                .unwrap_or_else(|| format!("branch-ref-{index}")),
            Some(BranchRow::Note(note)) => format!("branch-note-{note}"),
            None => format!("branch-row-{index}"),
        }
    }

    /// The cursor position of the first actionable row from `index` on, else the last.
    pub fn nearest_actionable(&self, index: usize) -> Option<usize> {
        (index..self.rows.len())
            .find(|row| self.is_actionable(*row))
            .or_else(|| {
                (0..index.min(self.rows.len()))
                    .rev()
                    .find(|row| self.is_actionable(*row))
            })
    }

    /// The position of the row whose key is `key`.
    pub fn position_of(&self, key: &str, s: &AppState) -> Option<usize> {
        (0..self.rows.len()).find(|index| self.key(*index, s) == key)
    }
}

// ----- The models in the application state ------------------------------------------------

/// A model with what it was built for, and a number that changes whenever it is built again.
struct Slot<K, T> {
    held: RefCell<Option<(K, u64, Rc<T>)>>,
}

impl<K, T> Default for Slot<K, T> {
    fn default() -> Self {
        Self {
            held: RefCell::new(None),
        }
    }
}

impl<K: PartialEq, T: std::fmt::Debug> Slot<K, T> {
    /// The model for `key`: the one held when it was built for the same key, else a new one.
    ///
    /// In a test, a model that is held is compared with one built now (`still_right`), so a
    /// model that outlived its data fails the test: somewhere a `*_rows_changed` call is
    /// missing.
    fn get(
        &self,
        key: K,
        builds: &Cell<u64>,
        build: impl Fn() -> T,
        still_right: impl Fn(&T, &T) -> bool,
    ) -> (Rc<T>, u64) {
        let mut held = self.held.borrow_mut();
        if let Some((held_key, version, model)) = held.as_ref()
            && *held_key == key
        {
            if cfg!(test) {
                let fresh = build();
                assert!(
                    still_right(model, &fresh),
                    "a row model is stale: its data changed without `main_rows_changed` or \
                     `nav_rows_changed`\nheld:  {model:?}\nfresh: {fresh:?}"
                );
            }
            return (model.clone(), *version);
        }
        builds.set(builds.get() + 1);
        let (version, model) = (builds.get(), Rc::new(build()));
        *held = Some((key, version, model.clone()));
        (model, version)
    }
}

type NavKey = (
    u64,
    WorkspaceView,
    NavScope,
    NavViewMode,
    NavFilter,
    Vec<TriageBucket>,
    usize,
);
/// What the next file depends on: the files and their order in the list, the selected one and
/// the place it had in the list before a mark took it out.
type NextKey = (u64, u64, Option<String>, Option<(u64, usize)>);
/// What the order of the files in the bar of the Changes tab depends on.
type BarOrderKey = (u64, WorkspaceView, NavScope, NavViewMode);
/// What that bar shows: the values of its files, the version of the file in the pane, and what
/// the next file depends on, which includes the list.
type BarKey = (u64, u64, NextKey);
/// What the Overview shows: the files with their values, in the order of the list, and the
/// pull request with its issues.
type OverviewKey = (u64, u64, u64);
type PaletteKey = (String, String, usize, u64, u64, u64, OfferedItems);
/// The open items and the one on screen, which the palette does not offer to switch to.
type OfferedItems = (u64, Option<u64>);
/// The run and the number of matches its list holds.
type SearchKey = (u64, usize);

/// The key of a search result's row: what the match is, never where it is in the list, so a
/// row keeps its key when a match arrives above it.
pub fn search_result_key(found: &SearchMatch) -> String {
    format!(
        "search-result-{}:{}:{}",
        found.path, found.line, found.column
    )
}

/// A row of the search in Code's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchRow {
    /// The heading above the places a symbol is defined.
    Heading(&'static str),
    /// A file with matches, and how many it has.
    File { path: String, places: usize },
    /// A match, by its index in [`SearchView::results`](glintdiff_core::search::SearchView).
    Match { result: usize, definition: bool },
}

/// The rows of the search and references list: where the symbol is defined first, then each
/// file with its matches, in the order they were found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchRows {
    rows: Vec<SearchRow>,
    keys: Vec<String>,
}

impl SearchRows {
    pub fn build(results: &[SearchMatch]) -> Self {
        let mut built = Self::default();
        let of = |definition: bool| {
            let all = results.iter().enumerate();
            all.filter(move |(_, found)| found.is_definition == definition)
        };
        for (result, found) in of(true) {
            if built.rows.is_empty() {
                built.push(
                    SearchRow::Heading("Defined in"),
                    "search-defined".to_string(),
                );
            }
            let row = SearchRow::Match {
                result,
                definition: true,
            };
            built.push(row, search_result_key(found));
        }
        // A scan reports its matches file by file.
        let mut file: Option<usize> = None;
        for (result, found) in of(false) {
            let open = file.filter(
                |at| matches!(&built.rows[*at], SearchRow::File { path, .. } if *path == found.path),
            );
            let at = open.unwrap_or_else(|| {
                let row = SearchRow::File {
                    path: found.path.clone(),
                    places: 0,
                };
                built.push(row, format!("search-file-{}", found.path));
                built.rows.len() - 1
            });
            file = Some(at);
            if let SearchRow::File { places, .. } = &mut built.rows[at] {
                *places += 1;
            }
            let row = SearchRow::Match {
                result,
                definition: false,
            };
            built.push(row, search_result_key(found));
        }
        built
    }

    fn push(&mut self, row: SearchRow, key: String) {
        self.rows.push(row);
        self.keys.push(key);
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, row: usize) -> Option<&SearchRow> {
        self.rows.get(row)
    }

    pub fn key(&self, row: usize) -> &str {
        self.keys.get(row).map_or("", String::as_str)
    }

    /// The match row `row` is.
    pub fn result(&self, row: usize) -> Option<usize> {
        match self.rows.get(row)? {
            SearchRow::Match { result, .. } => Some(*result),
            SearchRow::Heading(_) | SearchRow::File { .. } => None,
        }
    }

    /// The first row at or below `from` that is a match.
    pub fn match_from(&self, from: usize) -> Option<usize> {
        (from..self.len()).find(|&row| self.result(row).is_some())
    }

    pub fn last_match(&self) -> Option<usize> {
        (0..self.len()).rfind(|&row| self.result(row).is_some())
    }

    /// The match `delta` matches away from the one in row `at`, or the last one that way.
    pub fn step(&self, at: usize, delta: isize) -> usize {
        let is_match = |row: &usize| self.result(*row).is_some();
        let steps = delta.unsigned_abs();
        let to = if delta < 0 {
            (0..at).rev().filter(is_match).take(steps).last()
        } else {
            (at + 1..self.len()).filter(is_match).take(steps).last()
        };
        to.unwrap_or(at)
    }
}

/// The row models of the application state, each kept until its data changes.
#[derive(Default)]
pub struct RowCache {
    /// Counts [`AppState::main_rows_changed`].
    main_rev: u64,
    /// Counts [`AppState::nav_rows_changed`].
    nav_rev: u64,
    /// Counts [`AppState::nav_values_changed`].
    nav_values_rev: u64,
    /// Counts [`AppState::external_changed`].
    external_rev: u64,
    builds: Cell<u64>,
    diff: Slot<(u64, DiffLayoutMode), DiffRows>,
    source: Slot<u64, SourceLines>,
    /// The navigator's rows without the symbols of the file in the pane.
    nav_listed: Slot<NavKey, NavRows>,
    nav: Slot<(u64, Option<u64>), NavRows>,
    branches: Slot<(u64, String, &'static str), BranchRows>,
    next_file: Slot<NextKey, Option<NextFile>>,
    bar_order: Slot<BarOrderKey, Vec<BarPlace>>,
    bar: Slot<BarKey, ReviewBar>,
    overview: Slot<OverviewKey, OverviewPage>,
    palette: Slot<PaletteKey, PaletteRows>,
    search: Slot<SearchKey, SearchRows>,
    /// The navigator rows in view, as last reported by the list.
    nav_in_view: Range<usize>,
    /// The rows of the main pane in view, as last reported by its list.
    main_in_view: Range<usize>,
    /// The version of the main pane's rows that was built last. `None` until a row was built.
    drawn_rev: Cell<Option<u64>>,
    /// The version of the main pane's rows the last frame showed (see
    /// [`AppState::acts_on_drawn_rows`]). `None` until a frame was shown.
    shown_rev: Option<u64>,
    /// The view that is being built has put the list of the main pane's rows in the pane.
    list_mounted: Cell<bool>,
    /// Counts the files the main pane has shown (see [`AppState::main_row_key`]).
    file_epoch: u64,
    /// The average lines per row last worked out for the main pane, with the rows and the
    /// line width it was worked out for.
    average_lines: Cell<Option<(u64, usize, f32)>>,
}

impl RowCache {
    /// An empty cache for the rows of another repository, whose counters go on from this
    /// one's. A stamp a row handler took ([`AppState::main_rows_stamp`]) and the key of a
    /// row ([`AppState::main_row_key`]) are then never those of a row of the repository
    /// before: the handler of such a row is refused, and Rune keeps nothing it knew about
    /// that row for the new one.
    pub(crate) fn continued(&self) -> Self {
        Self {
            main_rev: self.main_rev + 1,
            nav_rev: self.nav_rev + 1,
            nav_values_rev: self.nav_values_rev + 1,
            external_rev: self.external_rev + 1,
            file_epoch: self.file_epoch + 1,
            // The versions of the lists count on as well: Rune keeps the rows of a list that is
            // off the screen, and shows them again for a version it knows.
            builds: self.builds.clone(),
            ..Self::default()
        }
    }
}

/// Rows the navigator is taken to show before it has been laid out.
const NAV_ROWS_BEFORE_LAYOUT: usize = 64;

impl AppState {
    /// The file in the main pane was replaced, or closed: `focused` or `source_view` is
    /// another value now. The rows of the diff and of the Source view are built again.
    ///
    /// The list keeps what it knows about a row by the row's key, so after another version
    /// of the same file the reader's row is where it was.
    pub fn main_rows_changed(&mut self) {
        self.rows.main_rev += 1;
        // The comments of the file are drawn from their prepared bodies.
        self.refresh_comment_bodies();
        self.overview_rail.invalidate();
    }

    /// The rows of History's list on the left changed: another listing, another filter or another
    /// worktree list.
    pub fn branch_rows_changed(&mut self) {
        self.branches.version += 1;
    }

    /// The rows of History's list on the left, built once per listing and filter.
    pub fn branch_rows_versioned(&self) -> (Rc<BranchRows>, u64) {
        let item = self.history_item_label();
        let key = (
            self.branches.version,
            self.branches.filter_applied.clone(),
            item,
        );
        let refs = &self.branches.refs;
        let worktrees = &self.worktrees;
        let filter = self.branches.filter_applied.clone();
        self.rows.branches.get(
            key,
            &self.rows.builds,
            || BranchRows::build(item, refs, worktrees, &filter),
            |held, fresh| held == fresh,
        )
    }

    /// [`Self::main_rows_changed`] for a file the pane did not show before (another file, or
    /// the other view of the same one). Its rows are other rows than the ones before (see
    /// [`Self::main_row_key`]), and the pane starts at the top.
    pub fn main_file_changed(&mut self) {
        self.rows.main_rev += 1;
        self.refresh_comment_bodies();
        self.overview_rail.on_file_changed();
        self.rows.file_epoch += 1;
        self.rows.main_in_view = 0..0;
        self.pending_scroll_top = true;
        self.pending_selection_clear = true;
    }

    /// The key of a row of the main pane's list for the list itself: `key`, which says what the
    /// row is within its file, marked with a counter of the files the pane has shown.
    ///
    /// Line 12 of one file is not line 12 of the next: without the mark the list would take
    /// them for the same row, with the height the other one was measured at and the place it
    /// had on screen. [`Self::diff_line_key`] and [`Self::source_line_key`] return such keys;
    /// they are what `Tx::scroll_into_view` takes.
    ///
    /// The list itself keeps one key for all files: a list with a new key each time leaves
    /// its bookkeeping behind in the runtime, and memory grows with every file opened.
    pub fn main_row_key(&self, key: &str) -> String {
        format!("f{}-{key}", self.rows.file_epoch)
    }

    /// The average number of lines a row of the main pane takes when a line of code holds
    /// `columns` characters, worked out once per file and width.
    pub fn average_lines_per_row(&self, columns: usize) -> f32 {
        let version = match self.main_view_mode {
            crate::MainViewMode::Diff => self.diff_rows_versioned().1,
            crate::MainViewMode::Source => self.source_lines_versioned().1,
        };
        if let Some((held_version, held_columns, average)) = self.rows.average_lines.get()
            && (held_version, held_columns) == (version, columns)
        {
            return average;
        }
        let average = match (self.main_view_mode, &self.focused) {
            (crate::MainViewMode::Diff, Some(focused)) => {
                self.diff_rows().average_lines(focused, columns)
            }
            (crate::MainViewMode::Diff, None) => 1.0,
            (crate::MainViewMode::Source, _) => self.source_lines().average_lines(columns),
        };
        self.rows
            .average_lines
            .set(Some((version, columns, average)));
        average
    }

    /// The files the navigator lists changed, or their order did: `entries` or `repo_files`
    /// was replaced, a folder was collapsed, or values a sort order is made from were
    /// updated. A row reads what it shows from `entries` when it is drawn, so a change that
    /// neither adds, removes nor moves a row needs no call.
    pub fn nav_rows_changed(&mut self) {
        // What the tree shows is worked out here, when the listing or a filter changes, and
        // not by every frame that draws its header.
        self.refresh_repo_files_shown();
        self.rows.nav_rev += 1;
    }

    /// What rows of the navigator show was updated in `entries` without a row being added,
    /// removed or moved: the line counts of some files arrived. The navigator's rows stay as
    /// they are and read the new values when they are drawn; the palette, whose entries hold
    /// those values as text, is built again.
    pub fn nav_values_changed(&mut self) {
        self.rows.nav_values_rev += 1;
    }

    /// Which version of the file in the main pane its rows are drawn for. A row's handler
    /// keeps it and asks [`Self::main_rows_are`] before it acts.
    pub fn main_rows_stamp(&self) -> u64 {
        self.rows.main_rev
    }

    /// Whether the main pane still shows the rows `stamp` was taken for. When it does not,
    /// the status bar says so and the caller does nothing: a hunk index or a line number
    /// from the rows that were replaced would name something else in the rows shown now.
    ///
    /// Rune runs the handlers of a frame's input against the rows of the frame before, and
    /// an answer of the worker is applied between the two, so a click can reach a row that
    /// was built for the previous version of the file.
    pub fn main_rows_are(&mut self, stamp: u64) -> bool {
        if self.rows.main_rev == stamp {
            return true;
        }
        self.status_message = Some("The file in the pane changed. Try again.".to_string());
        false
    }

    /// A row of the main pane was built, of the version the state has now.
    pub(crate) fn main_rows_drawn(&self) {
        self.rows.drawn_rev.set(Some(self.rows.main_rev));
    }

    /// A frame begins: what was built by now is what the frame before showed. Called before
    /// the answers of the worker are applied.
    pub(crate) fn frame_begins(&mut self) {
        self.rows.shown_rev = self.rows.drawn_rev.get();
    }

    /// The view starts to build the workspace.
    pub(crate) fn main_view_begins(&self) {
        self.rows.list_mounted.set(false);
    }

    /// The view puts the list of the main pane's rows in the pane.
    pub(crate) fn main_list_mounted(&self) {
        self.rows.list_mounted.set(true);
    }

    /// The view has built the workspace. A pane without a list of rows (no file, a rendered
    /// preview, a file without lines) builds none that could say what is on screen, and has
    /// no row of another version on screen either.
    pub(crate) fn main_view_ends(&self) {
        if !self.rows.list_mounted.get() {
            self.main_rows_drawn();
        }
    }

    /// [`Self::main_rows_are`] for a key that acts on the cursor row: whether the rows in the
    /// main pane are still the ones the reviewer was shown. A key carries no stamp of its
    /// own. It reaches its handler after the answers of the worker were applied, and Rune
    /// builds the view again before it routes a key, so the rows that are built by then can
    /// be ones no frame has shown: the cursor the key would act on is on a line of a version
    /// of the file that arrived a moment ago.
    pub(crate) fn acts_on_drawn_rows(&mut self) -> bool {
        match self.rows.shown_rev {
            Some(stamp) => self.main_rows_are(stamp),
            // No frame was shown yet (a headless state): there is nothing to disagree with.
            None => true,
        }
    }

    /// The list of the main pane reports which of its rows are in view.
    pub(crate) fn set_main_rows_in_view(&mut self, rows: Range<usize>) {
        self.rows.main_in_view = rows;
    }

    /// The rows of the main pane in view; empty before the list has been laid out.
    pub(crate) fn main_rows_in_view(&self) -> Range<usize> {
        self.rows.main_in_view.clone()
    }

    /// The navigator rows in view; empty before the list has been laid out.
    pub(crate) fn nav_rows_in_view(&self) -> Range<usize> {
        self.rows.nav_in_view.clone()
    }

    /// The rows of the diff in the main pane, with the number that changes when they do.
    pub fn diff_rows_versioned(&self) -> (Rc<DiffRows>, u64) {
        let layout = self.shown_layout();
        let key = (self.rows.main_rev, layout);
        self.rows.diff.get(
            key,
            &self.rows.builds,
            || self.diff_rows_in(layout).with_next_file(),
            |held, fresh| held == fresh,
        )
    }

    /// The rows of the diff in the main pane as they are in `layout`, without the row that
    /// names the next file.
    pub(crate) fn diff_rows_in(&self, layout: DiffLayoutMode) -> DiffRows {
        DiffRows::build_with(
            self.focused.as_ref(),
            layout,
            &self.threads_in_pane(),
            self.pr_threads(),
            &self.suggestions_in_diff(),
        )
    }

    /// The rows of the diff in the main pane.
    pub fn diff_rows(&self) -> Rc<DiffRows> {
        self.diff_rows_versioned().0
    }

    /// The lines of the file in the Source view, with the number that changes when they do.
    pub fn source_lines_versioned(&self) -> (Rc<SourceLines>, u64) {
        self.rows.source.get(
            self.rows.main_rev,
            &self.rows.builds,
            || match &self.source_view {
                Some(source) => SourceLines::of(&source.blob.text),
                None => SourceLines::default(),
            },
            |held, fresh| held == fresh,
        )
    }

    /// The lines of the file in the Source view.
    pub fn source_lines(&self) -> Rc<SourceLines> {
        self.source_lines_versioned().0
    }

    /// The rows of the navigator's list, without the symbols of the file in the pane: another
    /// file in the pane leaves them as they are.
    pub(crate) fn nav_listed_versioned(&self) -> (Rc<NavRows>, u64) {
        let mut buckets: Vec<TriageBucket> = self.collapsed_buckets.iter().copied().collect();
        buckets.sort_unstable();
        let key = (
            self.rows.nav_rev,
            self.view(),
            self.nav_scope,
            self.nav_mode,
            self.nav_filter,
            buckets,
            self.collapsed_dirs.len(),
        );
        self.rows.nav_listed.get(
            key,
            &self.rows.builds,
            || {
                // The tree shows the files Repo View's filters leave; Review View's All Files
                // list is the whole repository.
                let repo_files = if self.view() == WorkspaceView::Repo {
                    self.repo_files_shown.as_slice()
                } else {
                    self.repo_files.as_slice()
                };
                NavRows::build(&NavInputs {
                    entries: &self.entries,
                    repo_files,
                    view: self.view(),
                    scope: self.nav_scope,
                    mode: self.nav_mode,
                    filter: self.nav_filter,
                    collapsed_buckets: &self.collapsed_buckets,
                    collapsed_dirs: &self.collapsed_dirs,
                    counts_settled: self.counts_settled(),
                })
            },
            // The same rows, in whatever order: values a sort order is made from may be
            // updated in place, and the rows then stay where they are until
            // `nav_rows_changed` is called.
            NavRows::same_rows_in_any_order,
        )
    }

    /// The rows of the file navigator, with the number that changes when they do.
    pub fn nav_rows_versioned(&self) -> (Rc<NavRows>, u64) {
        let (listed, version) = self.nav_listed_versioned();
        let symbols = self.file_symbols();
        self.rows.nav.get(
            (version, symbols.map(|symbols| symbols.revision())),
            &self.rows.builds,
            || match symbols.and_then(|symbols| Some((symbols.path()?, symbols.items().len()))) {
                Some((path, count)) => listed.with_symbols(path, count, &self.entries),
                None => listed.with_symbols("", 0, &self.entries),
            },
            NavRows::same_rows_in_any_order,
        )
    }

    /// The rows of the file navigator.
    pub fn nav_rows(&self) -> Rc<NavRows> {
        self.nav_rows_versioned().0
    }

    /// The bar of the Changes tab, with the number that changes when it does.
    pub fn review_bar_versioned(&self) -> (Rc<ReviewBar>, u64) {
        // Like the rows of the list, the files stay where they are when a value they are
        // sorted by arrives, until `nav_rows_changed` is called.
        let order_key = (
            self.rows.nav_rev,
            self.view(),
            self.nav_scope,
            self.nav_mode,
        );
        let (order, _) = self.rows.bar_order.get(
            order_key,
            &self.rows.builds,
            || ReviewBar::order(self),
            |held, fresh| {
                let sorted = |order: &[BarPlace]| {
                    let mut order = order.to_vec();
                    order.sort_unstable();
                    order
                };
                sorted(held) == sorted(fresh)
            },
        );
        let key = (
            self.rows.nav_values_rev,
            self.rows.main_rev,
            self.next_file_key(),
        );
        self.rows.bar.get(
            key,
            &self.rows.builds,
            || ReviewBar::build(self, &order),
            |held, fresh| held == fresh,
        )
    }

    /// The review's pull request or its issues are other values now.
    pub(crate) fn external_changed(&mut self) {
        self.rows.external_rev += 1;
    }

    /// What the Overview shows, prepared once per change of the review or its pull request.
    pub fn overview_page(&self) -> Rc<OverviewPage> {
        self.overview_page_versioned().0
    }

    pub(crate) fn overview_page_versioned(&self) -> (Rc<OverviewPage>, u64) {
        let key = (
            self.review_bar_versioned().1,
            self.rows.nav_values_rev,
            self.rows.external_rev,
        );
        self.rows.overview.get(
            key,
            &self.rows.builds,
            || OverviewPage::build(self),
            |held, fresh| held == fresh,
        )
    }

    fn next_file_key(&self) -> NextKey {
        (
            self.rows.nav_rev,
            self.nav_listed_versioned().1,
            self.selected_path.clone(),
            self.frame.list_place_key(),
        )
    }

    /// The file after the selected one: the next one of the list that is not reviewed, going
    /// round to the ones above when the list ends. When none is left, the next one there is.
    /// `None` at the end of a list with nothing left to review.
    pub fn next_file(&self) -> Option<NextFile> {
        let (next, _) = self.rows.next_file.get(
            self.next_file_key(),
            &self.rows.builds,
            || self.find_next_file(),
            |held, fresh| held == fresh,
        );
        (*next).clone()
    }

    /// The entries the palette's query matches and their rows, with the number that changes
    /// when they do.
    pub fn palette_rows_versioned(&self) -> (Rc<PaletteRows>, u64) {
        let key = (
            self.palette_query.text.clone(),
            self.theme_spec.clone(),
            self.theme_registry.list().len(),
            self.rows.main_rev,
            self.rows.nav_rev,
            self.rows.nav_values_rev,
            (self.open_items.version(), self.item_on_screen()),
        );
        self.rows.palette.get(
            key,
            &self.rows.builds,
            || PaletteRows::build(self.filtered_palette_entries()),
            |held, fresh| held == fresh,
        )
    }

    /// The entries the palette's query matches and their rows.
    pub fn palette_rows(&self) -> Rc<PaletteRows> {
        self.palette_rows_versioned().0
    }

    /// The rows of the search or references list, with the number that changes when they do.
    pub fn search_rows_versioned(&self) -> Option<(Rc<SearchRows>, u64)> {
        let search = self.search.as_ref()?;
        let key = (search.seq, search.results.len());
        Some(self.rows.search.get(
            key,
            &self.rows.builds,
            || SearchRows::build(&search.results),
            |held, fresh| held == fresh,
        ))
    }

    /// The navigator list reports which of its rows are in view.
    pub(crate) fn set_nav_rows_in_view(&mut self, rows: Range<usize>) {
        self.rows.nav_in_view = rows;
    }

    /// The paths of the files whose navigator rows are in view, top to bottom. Before the
    /// list has been laid out, the files of its first rows.
    pub fn nav_paths_in_view(&self) -> Vec<&str> {
        let rows = self.nav_rows();
        let in_view = &self.rows.nav_in_view;
        let range = if in_view.is_empty() {
            0..NAV_ROWS_BEFORE_LAYOUT.min(rows.len())
        } else {
            in_view.start.min(rows.len())..in_view.end.min(rows.len())
        };
        let mut paths = Vec::with_capacity(range.len());
        for row in range {
            let path = match rows.get(row) {
                Some(NavRow::Entry { entry }) => {
                    self.entries.get(*entry).map(|e| e.stat.path.as_str())
                }
                Some(NavRow::Tree {
                    entry: Some(entry), ..
                }) => self.entries.get(*entry).map(|e| e.stat.path.as_str()),
                // A file of the tree the review does not change has no stats to ask for.
                _ => None,
            };
            paths.extend(path);
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use glintdiff_core::diff::{DiffOptions, compute_file_diff};
    use glintdiff_core::git::FileChangeStat;
    use glintdiff_core::store::CommentState;

    use super::*;
    use crate::PaletteAction;

    /// A file of `lines` numbered lines with the lines in `changed` rewritten.
    fn focused(lines: usize, changed: &[usize], opts: &DiffOptions) -> FocusedFileView {
        let text = |edit: bool| {
            (1..=lines)
                .map(|n| {
                    if edit && changed.contains(&n) {
                        format!("let changed_{n} = {n} + 1;\n")
                    } else {
                        format!("let line_{n} = {n};\n")
                    }
                })
                .collect::<String>()
        };
        let diff = compute_file_diff("src/a.rs", None, &text(false), &text(true), opts);
        FocusedFileView {
            stat: FileChangeStat {
                path: "src/a.rs".to_string(),
                ..FileChangeStat::default()
            },
            blobs: Default::default(),
            hunk_statuses: vec![DerivedStatus::Unreviewed; diff.hunks.len()],
            diff,
            hunk_progress: Default::default(),
            changed_symbols: Vec::new(),
            file_status: DerivedStatus::Unreviewed,
            shown_reviewed: false,
            comments: Vec::new(),
            preview: Default::default(),
        }
    }

    fn comment(
        id: i64,
        anchor_kind: AnchorKind,
        side: DiffSide,
        line: Option<u32>,
    ) -> ReviewComment {
        ReviewComment {
            id,
            session_id: 1,
            path: Some("src/a.rs".to_string()),
            anchor_kind,
            side,
            start_line: line,
            end_line: line,
            hunk_hash: None,
            label: "change".into(),
            blocking: false,
            state: CommentState::Open,
            body: format!("comment {id}"),
            snippet: None,
            github_comment_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            edited_at: None,
            fold: Default::default(),
            replies: Vec::new(),
        }
    }

    const LAYOUTS: [DiffLayoutMode; 2] = [DiffLayoutMode::Unified, DiffLayoutMode::SideBySide];

    #[test]
    fn diff_rows_follow_the_hunks_in_both_layouts() {
        let view = focused(60, &[10, 40], &DiffOptions::default());
        assert_eq!(view.diff.hunks.len(), 2);
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&view), layout);
            // A gap above each hunk and one after the last, a header per hunk, then lines.
            assert_eq!(rows.get(0), Some(DiffRow::Gap { gap: 0 }));
            assert_eq!(rows.get(1), Some(DiffRow::HunkHeader { hunk: 0 }));
            assert_eq!(rows.get(2), Some(DiffRow::Line { hunk: 0, line: 0 }));
            assert_eq!(rows.get(rows.len() - 1), Some(DiffRow::Gap { gap: 2 }));
            let lines_of = |hunk: usize| match layout {
                DiffLayoutMode::Unified => view.diff.hunks[hunk].lines.len(),
                DiffLayoutMode::SideBySide => view.diff.hunks[hunk].side_by_side.len(),
            };
            assert_eq!(rows.len(), 3 + 2 + lines_of(0) + lines_of(1), "{layout:?}");

            // The last line of a hunk closes its card; nothing else does.
            let closing: Vec<usize> = (0..rows.len()).filter(|&i| rows.ends_card(i)).collect();
            assert_eq!(closing.len(), 2, "{layout:?}");
            for &row in &closing {
                assert!(matches!(rows.get(row), Some(DiffRow::Line { .. })));
                assert!(!matches!(rows.get(row + 1), Some(DiffRow::Line { .. })));
            }
            // Blocks: the gaps and the headers.
            let blocks = rows.rows().iter().filter(|r| r.starts_block()).count();
            assert_eq!(blocks, 5, "{layout:?}");
        }
    }

    #[test]
    fn a_cursor_walks_the_lines_and_steps_over_every_other_row() {
        let mut view = focused(60, &[10, 40], &DiffOptions::default());
        view.comments = vec![
            comment(1, AnchorKind::File, DiffSide::New, None),
            comment(2, AnchorKind::Line, DiffSide::New, Some(10)),
        ];
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&view), layout);
            let is_line = |row: usize| matches!(rows.get(row), Some(DiffRow::Line { .. }));
            let lines: Vec<usize> = (0..rows.len()).filter(|&row| is_line(row)).collect();
            assert!(lines.len() < rows.len() - 4, "headers, gaps and comments");
            assert_eq!(rows.first_line_row(), lines.first().copied());
            assert_eq!(rows.last_line_row(), lines.last().copied());

            // One step at a time the walk visits every line and nothing else, both ways,
            // and stays on the last and the first line.
            let mut at = lines[0];
            for &want in &lines[1..] {
                at = rows.step_lines(at, 1);
                assert_eq!(at, want, "{layout:?}");
            }
            assert_eq!(rows.step_lines(at, 1), at);
            for &want in lines.iter().rev().skip(1) {
                at = rows.step_lines(at, -1);
                assert_eq!(at, want, "{layout:?}");
            }
            assert_eq!(rows.step_lines(at, -1), at);

            // Several steps count lines, not rows, and stop at the ends.
            assert_eq!(rows.step_lines(lines[0], 5), lines[5]);
            assert_eq!(rows.step_lines(lines[5], -3), lines[2]);
            assert_eq!(rows.step_lines(lines[2], 10_000), *lines.last().unwrap());
            assert_eq!(rows.step_lines(lines[2], -10_000), lines[0]);
            // From a row that is no line the walk goes to the nearest line that way.
            assert_eq!(rows.get(0), Some(DiffRow::FileComment { comment: 0 }));
            assert_eq!(rows.step_lines(0, 1), lines[0]);
            assert_eq!(rows.step_lines(0, -1), 0);

            // Every row of a hunk says which hunk it is in; a gap and a file comment are
            // in none.
            for hunk in 0..2 {
                let header = rows.hunk_header_row(hunk).unwrap();
                assert_eq!(rows.get(header), Some(DiffRow::HunkHeader { hunk }));
                assert_eq!(rows.hunk_at(header), Some(hunk));
                let first = rows.first_line_of_hunk(hunk).unwrap();
                assert_eq!(first, rows.step_lines(header, 1));
                assert_eq!(rows.hunk_at(first), Some(hunk));
            }
            assert_eq!(rows.hunk_header_row(2), None);
            assert_eq!(rows.first_line_of_hunk(2), None);
            let comment_row = (0..rows.len())
                .find(|&row| matches!(rows.get(row), Some(DiffRow::LineComment { .. })))
                .expect("the comment on line 10");
            assert_eq!(rows.hunk_at(comment_row), Some(0));
            assert_eq!(rows.hunk_at(0), None);
            assert_eq!(
                rows.hunk_at(rows.len() - 1),
                None,
                "the gap after the last hunk"
            );
            assert_eq!(rows.hunk_at(rows.len()), None);

            // A line the diff no longer shows gives the nearest one it does: the next one
            // below, or the last one when there is none below.
            assert_eq!(rows.nearest_line(DiffSide::New, 10), Some(10));
            let (_, first_shown) = rows.line_at(lines[0], &view).unwrap();
            assert_eq!(rows.nearest_line(DiffSide::New, 1), Some(first_shown));
            let (_, last_shown) = rows.line_at(*lines.last().unwrap(), &view).unwrap();
            assert_eq!(rows.nearest_line(DiffSide::New, 25), Some(37));
            assert_eq!(rows.nearest_line(DiffSide::New, 60), Some(last_shown));

            // The line of the file on disk a row stands for: its own on the new side, and
            // from a deleted line the next one below, which here is the line that replaced
            // it and has its number.
            let mut deleted = 0;
            for &row in &lines {
                let (side, line) = rows.line_at(row, &view).unwrap();
                deleted += usize::from(side == DiffSide::Old);
                assert_eq!(rows.new_line_near(row, &view), Some(line), "{layout:?}");
            }
            assert_eq!(deleted > 0, layout == DiffLayoutMode::Unified);
        }
        let empty = DiffRows::build(None, DiffLayoutMode::Unified);
        assert_eq!(empty.first_line_row(), None);
        assert_eq!(empty.last_line_row(), None);
        assert_eq!(empty.step_lines(0, 3), 0);
        assert_eq!(empty.nearest_line(DiffSide::New, 4), None);
    }

    #[test]
    fn a_line_is_found_by_its_number_on_either_side_and_names_itself_back() {
        let view = focused(60, &[10, 40], &DiffOptions::default());
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&view), layout);
            // Every line row is found again by the line it says it shows.
            let mut lines = 0;
            for row in 0..rows.len() {
                let Some((side, line)) = rows.line_at(row, &view) else {
                    assert!(!matches!(rows.get(row), Some(DiffRow::Line { .. })));
                    continue;
                };
                lines += 1;
                assert_eq!(
                    rows.row_of_line(side, line),
                    Some(row),
                    "{layout:?} row {row}"
                );
            }
            assert!(lines > 10);
            // The changed line exists on both sides; a context line is found from either.
            assert!(rows.row_of_line(DiffSide::Old, 10).is_some());
            assert!(rows.row_of_line(DiffSide::New, 10).is_some());
            assert_eq!(
                rows.row_of_line(DiffSide::Old, 8),
                rows.row_of_line(DiffSide::New, 8),
                "{layout:?}: a context line is one row"
            );
            // Lines outside the hunks have no row.
            assert_eq!(rows.row_of_line(DiffSide::New, 25), None);
            assert_eq!(rows.row_of_line(DiffSide::New, 600), None);
        }
    }

    #[test]
    fn row_keys_are_unique_and_survive_a_diff_with_more_context() {
        let narrow = focused(60, &[10, 40], &DiffOptions::default());
        let wide = focused(
            60,
            &[10, 40],
            &DiffOptions {
                expand_all_context: true,
                ..DiffOptions::default()
            },
        );
        for layout in LAYOUTS {
            let before = DiffRows::build(Some(&narrow), layout);
            let after = DiffRows::build(Some(&wide), layout);
            let keys = |rows: &DiffRows, view: &FocusedFileView| -> Vec<String> {
                (0..rows.len()).map(|i| rows.key(i, view)).collect()
            };
            let (before_keys, after_keys) = (keys(&before, &narrow), keys(&after, &wide));
            for all in [&before_keys, &after_keys] {
                let unique: HashSet<&String> = all.iter().collect();
                assert_eq!(unique.len(), all.len(), "{layout:?}: {all:?}");
            }
            // A line keeps its key when the diff around it grows: the row of new line 10 is
            // further down, under the same name.
            let row = before.row_of_line(DiffSide::New, 10).unwrap();
            let row_wide = after.row_of_line(DiffSide::New, 10).unwrap();
            assert!(row_wide > row);
            assert_eq!(before_keys[row], after_keys[row_wide]);
        }
    }

    #[test]
    fn comments_sit_above_the_hunks_or_under_their_line() {
        let mut view = focused(60, &[10, 40], &DiffOptions::default());
        view.comments = vec![
            comment(7, AnchorKind::Line, DiffSide::New, Some(40)),
            comment(8, AnchorKind::File, DiffSide::New, None),
            comment(9, AnchorKind::Line, DiffSide::Old, Some(10)),
            comment(10, AnchorKind::Range, DiffSide::New, Some(40)),
            // Not shown in the pane: no line, a line outside the hunks, a hunk comment
            // that names no hunk.
            comment(11, AnchorKind::Line, DiffSide::New, None),
            comment(12, AnchorKind::Line, DiffSide::New, Some(25)),
            comment(13, AnchorKind::Hunk, DiffSide::New, Some(10)),
        ];
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&view), layout);
            assert_eq!(rows.get(0), Some(DiffRow::FileComment { comment: 1 }));
            let shown: Vec<i64> = rows
                .rows()
                .iter()
                .filter_map(|&row| comment_of_row(row, &view))
                .map(|c| c.id)
                .collect();
            assert_eq!(shown, [8, 9, 7, 10], "{layout:?}");

            // Each comment is the row after its line (two on one line keep their order).
            let old_10 = rows.row_of_line(DiffSide::Old, 10).unwrap();
            assert_eq!(
                rows.get(old_10 + 1),
                Some(DiffRow::LineComment {
                    hunk: 0,
                    comment: 2
                })
            );
            let new_40 = rows.row_of_line(DiffSide::New, 40).unwrap();
            assert_eq!(
                rows.get(new_40 + 1),
                Some(DiffRow::LineComment {
                    hunk: 1,
                    comment: 0
                })
            );
            assert_eq!(
                rows.get(new_40 + 2),
                Some(DiffRow::LineComment {
                    hunk: 1,
                    comment: 3
                })
            );
            // A comment under a line is part of the card and can be its last row.
            assert!(rows.get(new_40 + 2).unwrap().in_card());
            assert_eq!(rows.key(new_40 + 1, &view), "diff-comment-7");
            // A hunk is known by where it starts, and the gap above it by where the hunk
            // before it ends.
            let header = rows
                .rows()
                .iter()
                .position(|r| *r == DiffRow::HunkHeader { hunk: 1 });
            let (first, second) = (&view.diff.hunks[0], &view.diff.hunks[1]);
            assert_eq!(
                rows.key(header.unwrap(), &view),
                format!("hunk-card-{}-{}", second.old_start, second.new_start)
            );
            assert_eq!(
                rows.key(header.unwrap() - 1, &view),
                format!(
                    "diff-gap-after-{}-{}",
                    first.old_start + first.old_count,
                    first.new_start + first.new_count
                )
            );
            assert_eq!(rows.key(1, &view), "diff-gap-top");
            assert_eq!(rows.key(rows.len() - 1, &view), "diff-gap-end");
        }
    }

    fn hunk_comment(id: i64, hunk_hash: &str) -> ReviewComment {
        ReviewComment {
            hunk_hash: Some(hunk_hash.to_string()),
            ..comment(id, AnchorKind::Hunk, DiffSide::New, None)
        }
    }

    /// The comments in the pane with the row each one is under: `(comment id, row above)`.
    fn comments_in_pane(rows: &DiffRows, view: &FocusedFileView) -> Vec<(i64, DiffRow)> {
        (1..rows.len())
            .filter_map(|at| {
                let comment = comment_of_row(rows.get(at)?, view)?;
                Some((comment.id, rows.get(at - 1)?))
            })
            .collect()
    }

    /// A comment on a hunk is a row between the header and the hunk's first line: the row
    /// after a header is not always a line.
    #[test]
    fn the_cursor_steps_over_the_comments_under_a_hunk_header() {
        let mut view = focused(60, &[10, 40], &DiffOptions::default());
        let hash = |hunk: usize| view.diff.hunks[hunk].hunk_hash.clone();
        view.comments = vec![
            hunk_comment(1, &hash(0)),
            hunk_comment(2, &hash(1)),
            hunk_comment(3, &hash(1)),
        ];
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&view), layout);
            let mut first_lines = Vec::new();
            for (hunk, comments) in [(0, 1), (1, 2)] {
                let header = rows.hunk_header_row(hunk).unwrap();
                let first = rows.first_line_of_hunk(hunk).unwrap();
                assert_eq!(first, header + comments + 1, "{layout:?}");
                assert_eq!(rows.get(first), Some(DiffRow::Line { hunk, line: 0 }));
                // From the header, and from each comment under it, the next line down is
                // the hunk's first; every one of these rows is of the hunk.
                for row in header..first {
                    assert_eq!(rows.step_lines(row, 1), first, "{layout:?} row {row}");
                    assert_eq!(rows.hunk_at(row), Some(hunk), "{layout:?} row {row}");
                }
                assert_eq!(rows.hunk_at(first), Some(hunk));
                first_lines.push(first);
            }
            assert_eq!(rows.first_line_row(), Some(first_lines[0]));
            // Up from the first line of a hunk: over its comments and its header to the
            // last line of the hunk before, or nowhere from the first line of the diff.
            assert_eq!(rows.step_lines(first_lines[0], -1), first_lines[0]);
            let above = rows.step_lines(first_lines[1], -1);
            assert!(matches!(
                rows.get(above),
                Some(DiffRow::Line { hunk: 0, .. })
            ));
            // The walk rests on lines only.
            let mut at = first_lines[0];
            loop {
                let next = rows.step_lines(at, 1);
                if next == at {
                    break;
                }
                assert!(matches!(rows.get(next), Some(DiffRow::Line { .. })));
                at = next;
            }
            assert_eq!(Some(at), rows.last_line_row());
        }
    }

    #[test]
    fn a_comment_on_a_hunk_sits_under_the_header_of_the_hunk_with_its_hash() {
        let mut view = focused(60, &[10, 40], &DiffOptions::default());
        let hash = |hunk: usize| view.diff.hunks[hunk].hunk_hash.clone();
        view.comments = vec![
            hunk_comment(21, &hash(1)),
            comment(22, AnchorKind::Line, DiffSide::New, Some(37)),
            hunk_comment(23, &hash(0)),
            hunk_comment(24, &hash(1)),
            // Not in the pane: a hash no hunk of the file has, and no hash at all.
            hunk_comment(25, "the hash of no hunk of this file"),
            comment(26, AnchorKind::Hunk, DiffSide::New, Some(10)),
        ];
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&view), layout);
            let header = |hunk: usize| {
                let row = DiffRow::HunkHeader { hunk };
                rows.rows().iter().position(|r| *r == row).unwrap()
            };
            // Directly under its header, before the first line of the hunk; two on one hunk
            // in the order they are stored.
            let comment_row = |hunk, comment| Some(DiffRow::LineComment { hunk, comment });
            assert_eq!(rows.get(header(0) + 1), comment_row(0, 2), "{layout:?}");
            assert_eq!(
                rows.get(header(0) + 2),
                Some(DiffRow::Line { hunk: 0, line: 0 })
            );
            assert_eq!(rows.get(header(1) + 1), comment_row(1, 0), "{layout:?}");
            assert_eq!(rows.get(header(1) + 2), comment_row(1, 3), "{layout:?}");
            assert_eq!(
                rows.get(header(1) + 3),
                Some(DiffRow::Line { hunk: 1, line: 0 })
            );
            let shown: Vec<i64> = comments_in_pane(&rows, &view)
                .iter()
                .map(|&(id, _)| id)
                .collect();
            assert_eq!(shown, [23, 21, 24, 22], "{layout:?}");

            // It is part of the card and never its last row or the start of a block, and it
            // is known by its comment.
            for row in [header(0) + 1, header(1) + 1, header(1) + 2] {
                assert!(rows.get(row).unwrap().in_card());
                assert!(!rows.get(row).unwrap().starts_block());
                assert!(!rows.ends_card(row), "{layout:?}");
            }
            assert!(!rows.ends_card(header(0)));
            assert_eq!(rows.key(header(0) + 1, &view), "diff-comment-23");
            assert_eq!(rows.key(header(1) + 2, &view), "diff-comment-24");
            // Lines are found where they are, under the comments.
            for row in 0..rows.len() {
                if let Some((side, line)) = rows.line_at(row, &view) {
                    assert_eq!(rows.row_of_line(side, line), Some(row), "{layout:?}");
                }
            }
            let keys: HashSet<String> = (0..rows.len()).map(|i| rows.key(i, &view)).collect();
            assert_eq!(keys.len(), rows.len(), "{layout:?}");
        }
    }

    #[test]
    fn a_comment_on_a_hunk_follows_its_hash_through_other_diff_options() {
        // Lines 10 and 40 are edited; line 25 changes in its whitespace only.
        let text = |edit: bool| {
            (1..=60)
                .map(|n| match (edit, n) {
                    (true, 10 | 40) => format!("let changed_{n} = {n} + 1;\n"),
                    (true, 25) => format!("    let line_{n}  =  {n};\n"),
                    _ => format!("let line_{n} = {n};\n"),
                })
                .collect::<String>()
        };
        let view_with = |opts: &DiffOptions| FocusedFileView {
            diff: compute_file_diff("src/a.rs", None, &text(false), &text(true), opts),
            ..focused(1, &[], opts)
        };
        let plain = view_with(&DiffOptions::default());
        assert_eq!(plain.diff.hunks.len(), 3);
        let comments = vec![
            hunk_comment(31, &plain.diff.hunks[0].hunk_hash),
            hunk_comment(32, &plain.diff.hunks[1].hunk_hash),
            hunk_comment(33, &plain.diff.hunks[2].hunk_hash),
        ];
        let header_above = |view: &FocusedFileView, layout| -> Vec<(i64, u32)> {
            let rows = DiffRows::build(Some(view), layout);
            comments_in_pane(&rows, view)
                .into_iter()
                .map(|(id, above)| match above {
                    DiffRow::HunkHeader { hunk } => (id, view.diff.hunks[hunk].new_start),
                    other => panic!("comment {id} is under {other:?}"),
                })
                .collect()
        };
        let options = [
            DiffOptions::default(),
            // More context around each hunk, and the gap above the last one opened.
            DiffOptions {
                context_lines: 6,
                expanded_gaps: [(2, 4)].into_iter().collect(),
                ..DiffOptions::default()
            },
            // The whole file is one hunk of all three changes: no hunk has the hash of one.
            DiffOptions {
                expand_all_context: true,
                ..DiffOptions::default()
            },
            // Without whitespace changes line 25 is no hunk: its comment has none to sit
            // under, and the others stay with theirs.
            DiffOptions {
                ignore_whitespace: true,
                ..DiffOptions::default()
            },
        ];
        for opts in &options {
            let mut view = view_with(opts);
            view.comments = comments.clone();
            // The hunk a comment is under is the one whose hash it carries, whatever the
            // hunk's number and place are with these options.
            let expected: Vec<(i64, u32)> = view
                .diff
                .hunks
                .iter()
                .flat_map(|h| {
                    comments
                        .iter()
                        .filter(|c| c.hunk_hash.as_deref() == Some(h.hunk_hash.as_str()))
                        .map(|c| (c.id, h.new_start))
                })
                .collect();
            for layout in LAYOUTS {
                assert_eq!(header_above(&view, layout), expected, "{opts:?} {layout:?}");
            }
        }
        // What that comes to: all three while each change is a hunk, none in the whole file,
        // and without whitespace changes the two on edited lines.
        let shown = |opts: &DiffOptions| -> Vec<i64> {
            let mut view = view_with(opts);
            view.comments = comments.clone();
            header_above(&view, DiffLayoutMode::Unified)
                .iter()
                .map(|&(id, _)| id)
                .collect()
        };
        assert_eq!(shown(&options[0]), [31, 32, 33]);
        assert_eq!(shown(&options[1]), [31, 32, 33]);
        assert_eq!(shown(&options[2]), [0i64; 0]);

        // A file with one change: the whole file is the same changed lines with more
        // context, one hunk with the hash it had, so its comment stays.
        let mut one = focused(60, &[10], &options[0]);
        let comment = hunk_comment(34, &one.diff.hunks[0].hunk_hash);
        one.comments = vec![comment.clone()];
        let mut whole = focused(60, &[10], &options[2]);
        whole.comments = vec![comment];
        for view in [&one, &whole] {
            let rows = DiffRows::build(Some(view), DiffLayoutMode::Unified);
            assert_eq!(
                comments_in_pane(&rows, view),
                [(34, DiffRow::HunkHeader { hunk: 0 })]
            );
        }
        assert_eq!(shown(&options[3]), [31, 33]);
    }

    #[test]
    fn a_comment_on_one_of_two_identical_hunks_is_under_both_with_a_key_each() {
        // The same line is added in two places: two hunks with one hash.
        let text = |edit: bool| {
            (1..=40)
                .map(|n| match (edit, n) {
                    (true, 10 | 30) => format!("let line_{n} = {n};\nlet added = 0;\n"),
                    _ => format!("let line_{n} = {n};\n"),
                })
                .collect::<String>()
        };
        let opts = DiffOptions::default();
        let mut view = FocusedFileView {
            diff: compute_file_diff("src/a.rs", None, &text(false), &text(true), &opts),
            ..focused(1, &[], &opts)
        };
        assert_eq!(view.diff.hunks.len(), 2);
        assert_eq!(view.diff.hunks[0].hunk_hash, view.diff.hunks[1].hunk_hash);
        view.comments = vec![
            hunk_comment(41, &view.diff.hunks[0].hunk_hash),
            comment(42, AnchorKind::Line, DiffSide::New, Some(11)),
        ];
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&view), layout);
            let found: Vec<(usize, String)> = (0..rows.len())
                .filter(|&row| {
                    comment_of_row(rows.get(row).unwrap(), &view).map(|c| c.id) == Some(41)
                })
                .map(|row| (row, rows.key(row, &view)))
                .collect();
            assert_eq!(found.len(), 2, "{layout:?}");
            for (at, (row, _)) in found.iter().enumerate() {
                assert_eq!(rows.get(row - 1), Some(DiffRow::HunkHeader { hunk: at }));
            }
            assert_eq!(found[0].1, "diff-comment-41");
            assert_eq!(found[1].1, "diff-comment-41-repeat-1");
            let keys: HashSet<String> = (0..rows.len()).map(|i| rows.key(i, &view)).collect();
            assert_eq!(keys.len(), rows.len(), "{layout:?}");
        }
    }

    #[test]
    fn a_file_without_lines_to_show_has_no_rows() {
        let mut view = focused(20, &[5], &DiffOptions::default());
        // Its comments are not rows either: the pane lists them under its notice.
        view.comments = vec![
            comment(7, AnchorKind::Line, DiffSide::New, Some(1)),
            comment(8, AnchorKind::File, DiffSide::New, None),
        ];
        assert!(!DiffRows::build(Some(&view), DiffLayoutMode::Unified).is_empty());
        assert!(DiffRows::build(None, DiffLayoutMode::Unified).is_empty());
        view.diff.truncated = true;
        assert!(DiffRows::build(Some(&view), DiffLayoutMode::Unified).is_empty());
        view.diff.truncated = false;
        view.diff.is_binary = true;
        assert!(DiffRows::build(Some(&view), DiffLayoutMode::SideBySide).is_empty());
    }

    #[test]
    fn rows_of_another_file_never_index_out_of_this_one() {
        // Rows built for a long diff, asked about a short one: every answer is `None` or a
        // key, never a panic.
        let long = focused(200, &[10, 100, 190], &DiffOptions::default());
        let short = focused(12, &[3], &DiffOptions::default());
        for layout in LAYOUTS {
            let rows = DiffRows::build(Some(&long), layout);
            for row in 0..rows.len() + 2 {
                let _ = rows.line_at(row, &short);
                let _ = rows.key(row, &short);
                if let Some(found) = rows.get(row) {
                    let _ = comment_of_row(found, &short);
                }
            }
        }
    }

    #[test]
    fn source_lines_are_the_lines_of_the_text() {
        for text in [
            "",
            "one",
            "one\n",
            "one\ntwo",
            "one\r\ntwo\r\n",
            "\n\nthree\n\n",
            "ends with a bare return\r",
            "mixed\r\nline\nendings\r\n\r\nlast",
            "ünïcödé ✓\nsecond — line\n",
        ] {
            let lines = SourceLines::of(text);
            let expected: Vec<&str> = text.lines().collect();
            let found: Vec<&str> = (0..lines.len())
                .map(|i| lines.line(text, i).expect("a line of the text"))
                .collect();
            assert_eq!(found, expected, "{text:?}");
            assert_eq!(lines.line(text, lines.len()), None);
        }
        // Lines found in one text are not read out of another.
        let lines = SourceLines::of("a long first line\nand a second one\n");
        assert_eq!(lines.line("short", 0), None);
        assert_eq!(lines.line("ü", 1), None);
    }

    fn entry(
        path: &str,
        bucket: TriageBucket,
        status: DerivedStatus,
        churn: usize,
    ) -> ReviewedFileEntry {
        ReviewedFileEntry {
            stat: FileChangeStat {
                path: path.to_string(),
                additions: churn,
                ..FileChangeStat::default()
            },
            base_bucket: bucket,
            effective_bucket: bucket,
            status,
            open_comments: 0,
            addressed_comments: 0,
            has_snapshot: false,
            marked_hunks: 0,
            shown_reviewed: false,
        }
    }

    fn sample_entries() -> Vec<ReviewedFileEntry> {
        vec![
            entry("src/b.rs", TriageBucket::Source, DerivedStatus::Reviewed, 5),
            entry(
                "docs/guide.md",
                TriageBucket::Docs,
                DerivedStatus::Unreviewed,
                50,
            ),
            entry(
                "src/a.rs",
                TriageBucket::Source,
                DerivedStatus::Unreviewed,
                20,
            ),
            entry(
                "gen/out.lock",
                TriageBucket::GeneratedOrBinary,
                DerivedStatus::Stale,
                900,
            ),
            entry(
                "tests/a_test.rs",
                TriageBucket::Tests,
                DerivedStatus::Unreviewed,
                1,
            ),
        ]
    }

    struct Nav {
        entries: Vec<ReviewedFileEntry>,
        repo_files: Vec<String>,
        scope: NavScope,
        mode: NavViewMode,
        filter: NavFilter,
        collapsed_buckets: HashSet<TriageBucket>,
        collapsed_dirs: HashSet<String>,
        counts_settled: bool,
    }

    impl Nav {
        fn new(mode: NavViewMode) -> Self {
            Self {
                entries: sample_entries(),
                repo_files: Vec::new(),
                scope: NavScope::Changed,
                mode,
                filter: NavFilter::All,
                collapsed_buckets: HashSet::new(),
                collapsed_dirs: HashSet::new(),
                counts_settled: true,
            }
        }

        fn rows(&self) -> NavRows {
            NavRows::build(&NavInputs {
                entries: &self.entries,
                repo_files: &self.repo_files,
                view: WorkspaceView::Review,
                scope: self.scope,
                mode: self.mode,
                filter: self.filter,
                collapsed_buckets: &self.collapsed_buckets,
                collapsed_dirs: &self.collapsed_dirs,
                counts_settled: self.counts_settled,
            })
        }

        fn paths(&self) -> Vec<String> {
            let rows = self.rows();
            (0..rows.len())
                .filter_map(|row| rows.file_path(row, &self.entries))
                .map(str::to_string)
                .collect()
        }
    }

    #[test]
    fn triage_groups_have_a_heading_and_their_files_by_path() {
        let mut nav = Nav::new(NavViewMode::TriageGroups);
        nav.collapsed_buckets
            .insert(TriageBucket::GeneratedOrBinary);
        let rows = nav.rows();
        let described: Vec<String> = (0..rows.len())
            .map(|i| match rows.get(i).unwrap() {
                NavRow::Bucket {
                    bucket,
                    count,
                    collapsed,
                } => format!(
                    "{} ({count}){}",
                    bucket.label(),
                    if *collapsed { " closed" } else { "" }
                ),
                _ => rows.file_path(i, &nav.entries).unwrap().to_string(),
            })
            .collect();
        let source = TriageBucket::Source.label();
        let tests = TriageBucket::Tests.label();
        let docs = TriageBucket::Docs.label();
        let generated = TriageBucket::GeneratedOrBinary.label();
        assert_eq!(
            described,
            [
                format!("{source} (2)"),
                "src/a.rs".to_string(),
                "src/b.rs".to_string(),
                format!("{tests} (1)"),
                "tests/a_test.rs".to_string(),
                format!("{docs} (1)"),
                "docs/guide.md".to_string(),
                // A collapsed group keeps its heading and its count, without its files.
                format!("{generated} (1) closed"),
            ]
        );
        assert_eq!(rows.key(0, &nav.entries), format!("bucket-{source}"));
        assert_eq!(rows.key(1, &nav.entries), "file-row-src/a.rs");
    }

    #[test]
    fn flat_lists_sort_by_churn_path_or_review_state_and_honour_the_filter() {
        let mut nav = Nav::new(NavViewMode::FlatChurn);
        assert_eq!(
            nav.paths(),
            [
                "gen/out.lock",
                "docs/guide.md",
                "src/a.rs",
                "src/b.rs",
                "tests/a_test.rs"
            ]
        );
        nav.mode = NavViewMode::FlatPath;
        assert_eq!(
            nav.paths(),
            [
                "docs/guide.md",
                "gen/out.lock",
                "src/a.rs",
                "src/b.rs",
                "tests/a_test.rs"
            ]
        );
        nav.mode = NavViewMode::FlatUnreviewed;
        assert_eq!(
            nav.paths(),
            [
                "gen/out.lock",
                "docs/guide.md",
                "src/a.rs",
                "tests/a_test.rs",
                "src/b.rs"
            ]
        );
        nav.filter = NavFilter::UnreviewedOnly;
        assert!(!nav.paths().contains(&"src/b.rs".to_string()));
        nav.filter = NavFilter::FlaggedOrStaleOnly;
        assert_eq!(nav.paths(), ["gen/out.lock"]);
    }

    #[test]
    fn the_order_by_size_of_change_is_path_order_until_the_counts_are_settled() {
        let mut nav = Nav::new(NavViewMode::FlatChurn);
        nav.counts_settled = false;
        let by_churn_unsettled = nav.paths();
        nav.mode = NavViewMode::FlatPath;
        assert_eq!(by_churn_unsettled, nav.paths());

        nav.mode = NavViewMode::FlatChurn;
        nav.counts_settled = true;
        assert_eq!(nav.paths()[0], "gen/out.lock");
    }

    #[test]
    fn the_tree_lists_folders_and_knows_which_files_are_changed() {
        let mut nav = Nav::new(NavViewMode::DirectoryTree);
        let rows = nav.rows();
        let changed: Vec<Option<usize>> = rows
            .rows()
            .filter_map(|row| match row {
                NavRow::Tree {
                    row: FlatTreeRow::File { .. },
                    entry,
                    ..
                } => Some(*entry),
                _ => None,
            })
            .collect();
        assert_eq!(changed.len(), 5);
        assert!(changed.iter().all(Option::is_some));
        assert_eq!(rows.key(0, &nav.entries), "tree-dir-docs");

        // All files: files that are not changed have no entry; a collapsed folder hides its.
        nav.scope = NavScope::AllFiles;
        nav.repo_files = ["README.md", "src/a.rs", "src/b.rs", "src/c.rs"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            nav.paths(),
            ["src/a.rs", "src/b.rs", "src/c.rs", "README.md"]
        );
        let rows = nav.rows();
        let entry_of = |path: &str| {
            rows.rows().find_map(|row| match row {
                NavRow::Tree {
                    row: FlatTreeRow::File { path: p, .. },
                    entry,
                    ..
                } if p == path => Some(*entry),
                _ => None,
            })
        };
        assert_eq!(entry_of("src/a.rs"), Some(Some(2)));
        assert_eq!(entry_of("src/c.rs"), Some(None));
        nav.collapsed_dirs.insert("src".to_string());
        assert_eq!(nav.paths(), ["README.md"]);
    }

    #[test]
    fn palette_rows_put_a_heading_above_the_first_entry_of_each_group() {
        let entry = |group, label: &str| PaletteEntry {
            group,
            label: label.to_string(),
            hint: None,
            action: PaletteAction::ToggleLayout,
        };
        let rows = PaletteRows::build(vec![
            entry(PaletteGroup::Files, "a.rs"),
            entry(PaletteGroup::Files, "b.rs"),
            entry(PaletteGroup::Commands, "Reload"),
        ]);
        let all: Vec<PaletteRow> = (0..rows.len()).filter_map(|i| rows.get(i)).collect();
        assert_eq!(
            all,
            [
                PaletteRow::Heading(PaletteGroup::Files),
                PaletteRow::Entry(0),
                PaletteRow::Entry(1),
                PaletteRow::Heading(PaletteGroup::Commands),
                PaletteRow::Entry(2),
            ]
        );
        assert!(PaletteRows::build(Vec::new()).is_empty());
    }
}
