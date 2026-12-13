//! Desktop overview rail drawn beside the Diff and Source views (`[diff] overview_rail`).
//!
//! Renders hunk bars (added, deleted, changed, and dimmed reviewed hunks), translucent viewport
//! band, and foreground ticks (our comments, GitHub threads, and find matches while the find bar
//! is open) using plain revision-stamped Rune vector shapes (`shape_with_live`), with zero
//! per-row elements and zero textures.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use glintdiff_core::diff::DiffLineKind;
use glintdiff_core::overview_rail::{
    BucketWinner, DESKTOP_RAIL_WIDTH, HunkMarkKind, OverviewBuckets, OverviewMarks,
    OverviewMarksBuilder, TickKind, scroll_offset_for_rail_y, source_line_changes, viewport_band,
};
use glintdiff_core::review_threads::{self, ThreadPlace};
use glintdiff_core::store::{CommentState, DerivedStatus, DiffSide};
use rune::{
    Color, Cursor, Drag, El, Key, KeyEvent, LiveRegion, LiveRev, Phase, PointerEvent, ScrollPos,
    Tx, el, row, text,
};
use rune_kit::Kit;

use crate::rows::{DiffRow, DiffRows, SourceLines, lines_at};
use crate::theme::GuiTheme;
use crate::{AppState, DiffLayoutMode, FocusPane, MainViewMode};

/// Key of the interactive overview rail element.
pub const OVERVIEW_RAIL_KEY: &str = "overview-rail";

/// Key of the floating hover tooltip anchored to the left of the overview rail.
pub const OVERVIEW_RAIL_TOOLTIP_KEY: &str = "overview-rail-tooltip";

/// Height of a foreground tick mark in logical points.
const TICK_HEIGHT: f32 = 3.0;

/// Minimum height of a drawn hunk bar in logical points so single-line hunks stay visible.
const MIN_HUNK_BAR_HEIGHT: f32 = 2.0;

/// Approximate height of the hover tooltip pill, used to clamp it inside the rail's height.
const TOOLTIP_ESTIMATED_HEIGHT: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverviewInputsKey {
    mode: MainViewMode,
    rows_version: u64,
    rail_rev: u64,
    columns: usize,
}

/// Active hover state on the desktop overview rail.
#[derive(Clone, Debug, PartialEq)]
pub struct RailHover {
    pub bucket: usize,
    pub y: f32,
    /// When set by a headless scene, resolves `y` as `fraction * rail_height` so the tooltip
    /// stays aligned to its mark at any window height.
    pub y_fraction: Option<f32>,
    pub tooltip: String,
}

/// Colours snapshotted into the rail's vector-shape closures when marks or theme change.
#[derive(Clone, Copy, Debug)]
struct RailColors {
    track_bg: Color,
    border: Color,
    add: Color,
    del: Color,
    add_reviewed: Color,
    del_reviewed: Color,
    comment: Color,
    thread: Color,
    find: Color,
    viewport_fill: Color,
    viewport_border: Color,
}

impl RailColors {
    fn from_theme(theme: &GuiTheme) -> Self {
        Self {
            track_bg: theme.panel,
            border: theme.border_subtle,
            add: theme.overview_add,
            del: theme.overview_del,
            add_reviewed: theme.overview_add_reviewed,
            del_reviewed: theme.overview_del_reviewed,
            comment: theme.overview_comment,
            thread: theme.overview_thread,
            find: theme.overview_find,
            viewport_fill: theme.overview_viewport_fill,
            viewport_border: theme.overview_viewport_border,
        }
    }
}

/// Per-window cached state of the desktop overview rail.
pub struct OverviewRailUi {
    marks: Rc<RefCell<OverviewMarks>>,
    marks_version: Rc<Cell<u64>>,
    buckets: Rc<RefCell<(u64, usize, OverviewBuckets)>>,
    /// Bumped whenever marks or theme change (layers 1 & 3).
    pub marks_rev: LiveRev,
    /// Bumped whenever the main pane's `ScrollPos` changes (layer 2).
    pub viewport_rev: LiveRev,
    /// Last measured height of the rail in points.
    height: Rc<Cell<f32>>,
    /// Inputs key of the last `OverviewMarks` build.
    inputs_key: Cell<Option<OverviewInputsKey>>,
    /// Bumped whenever find, gutter, review state, or threads change.
    rail_rev: u64,
    /// Currently hovered mark on the rail, if any.
    pub hover: Option<RailHover>,
    /// Current keyboard focus row on the rail (for Up/Down mark stepping).
    pub keyboard_row: Option<usize>,
    /// Saved scroll offset when a drag begins, restored on Escape cancel.
    drag_start_offset: f32,
    /// Last seen `(offset_y, max_y, viewport_h)` to avoid redundant `viewport_rev` bumps.
    last_scroll: Rc<Cell<(f32, f32, f32)>>,
    /// Last rendered theme identity `(id, dark)` so theme changes repaint the shapes.
    last_theme: RefCell<Option<(String, bool)>>,
}

impl Default for OverviewRailUi {
    fn default() -> Self {
        Self::new()
    }
}

impl OverviewRailUi {
    pub fn new() -> Self {
        Self {
            marks: Rc::new(RefCell::new(OverviewMarks::default())),
            marks_version: Rc::new(Cell::new(0)),
            buckets: Rc::new(RefCell::new((u64::MAX, 0, OverviewBuckets::default()))),
            marks_rev: LiveRev::new(),
            viewport_rev: LiveRev::new(),
            height: Rc::new(Cell::new(0.0)),
            inputs_key: Cell::new(None),
            rail_rev: 0,
            hover: None,
            keyboard_row: None,
            drag_start_offset: 0.0,
            last_scroll: Rc::new(Cell::new((-1.0, -1.0, -1.0))),
            last_theme: RefCell::new(None),
        }
    }

    /// Marks the rail's cached marks as needing recomputation on the next frame.
    pub fn invalidate(&mut self) {
        self.rail_rev = self.rail_rev.wrapping_add(1);
    }

    /// Resets transient hover and keyboard state when another file or view opens.
    pub fn on_file_changed(&mut self) {
        self.hover = None;
        self.keyboard_row = None;
        self.invalidate();
    }

    /// Notifies the viewport-band layer when `ScrollPos` changes, without rebuilding the view.
    pub fn scroll_notifier(&self) -> impl Fn(ScrollPos) + 'static {
        let last = self.last_scroll.clone();
        let rev = self.viewport_rev.clone();
        move |pos: ScrollPos| {
            let next = (pos.offset[1], pos.max[1], pos.viewport[1]);
            let prev = last.get();
            if (prev.0 - next.0).abs() > 0.05
                || (prev.1 - next.1).abs() > 0.05
                || (prev.2 - next.2).abs() > 0.05
            {
                last.set(next);
                rev.bump();
            }
        }
    }

    /// Updates the measured rail height in logical points.
    pub fn set_height(&self, height: f32) {
        if height.is_finite() && height > 0.0 {
            let prev = self.height.get();
            if (prev - height).abs() > 0.25 {
                self.height.set(height);
            }
        }
    }

    /// Returns the measured rail height in logical points.
    pub fn height(&self) -> f32 {
        self.height.get()
    }

    /// Returns the current `OverviewMarks` snapshot (used by tests and keyboard stepping).
    pub fn marks_snapshot(&self) -> OverviewMarks {
        self.marks.borrow().clone()
    }

    /// Concise accessible summary of the current marks (for ARIA `description`).
    pub fn accessible_summary(&self) -> String {
        self.marks.borrow().accessible_summary()
    }

    /// Projects (or reuses cached) buckets for `bucket_count`.
    fn with_buckets<R>(
        marks: &Rc<RefCell<OverviewMarks>>,
        marks_version: &Rc<Cell<u64>>,
        cache: &Rc<RefCell<(u64, usize, OverviewBuckets)>>,
        bucket_count: usize,
        f: impl FnOnce(&OverviewBuckets) -> R,
    ) -> R {
        let ver = marks_version.get();
        {
            let mut slot = cache.borrow_mut();
            if slot.0 != ver || slot.1 != bucket_count {
                slot.2 = marks.borrow().project(bucket_count);
                slot.0 = ver;
                slot.1 = bucket_count;
            }
        }
        let slot = cache.borrow();
        f(&slot.2)
    }

    /// Resolves the hovered mark at local `y` points and updates `self.hover`.
    /// Returns `true` if the visible tooltip changed and the view should rebuild.
    pub fn update_hover(&mut self, local_y: f32) -> bool {
        let height = self.height.get();
        if height <= 0.0 || !local_y.is_finite() {
            return self.clear_hover();
        }
        let bucket_count = height.round().max(1.0) as usize;
        let idx = (local_y.clamp(0.0, height - 1.0).floor() as usize).min(bucket_count - 1);
        let next = Self::with_buckets(
            &self.marks,
            &self.marks_version,
            &self.buckets,
            bucket_count,
            |buckets| {
                buckets.hover_bucket(idx).and_then(|(hit_idx, bucket)| {
                    bucket.tooltip().map(|tooltip| RailHover {
                        bucket: hit_idx,
                        y: hit_idx as f32 + 0.5,
                        y_fraction: None,
                        tooltip,
                    })
                })
            },
        );
        if self.hover == next {
            false
        } else {
            self.hover = next;
            true
        }
    }

    /// Clears the active hover tooltip. Returns `true` if one was showing.
    pub fn clear_hover(&mut self) -> bool {
        self.hover.take().is_some()
    }

    /// Returns the tooltip for local `y` points (for screen-reader announcements on press).
    pub fn tooltip_at(&self, local_y: f32, rail_height: f32) -> Option<String> {
        let height = if rail_height.is_finite() && rail_height > 0.0 {
            rail_height
        } else {
            self.height.get()
        };
        if height <= 0.0 || !local_y.is_finite() {
            return None;
        }
        let bucket_count = height.round().max(1.0) as usize;
        let idx = (local_y.clamp(0.0, height - 1.0).floor() as usize).min(bucket_count - 1);
        Self::with_buckets(
            &self.marks,
            &self.marks_version,
            &self.buckets,
            bucket_count,
            |buckets| buckets.hover_bucket(idx).and_then(|(_, b)| b.tooltip()),
        )
    }

    /// Returns the exact row index of a foreground tick (comment, GitHub thread, or find match)
    /// at or near local `y` points so pressing a tick always lands that mark in view.
    pub fn tick_jump_row_at(&self, local_y: f32, rail_height: f32) -> Option<usize> {
        let height = if rail_height.is_finite() && rail_height > 0.0 {
            rail_height
        } else {
            self.height.get()
        };
        if height <= 0.0 || !local_y.is_finite() {
            return None;
        }
        let bucket_count = height.round().max(1.0) as usize;
        let idx = (local_y.clamp(0.0, height - 1.0).floor() as usize).min(bucket_count - 1);
        Self::with_buckets(
            &self.marks,
            &self.marks_version,
            &self.buckets,
            bucket_count,
            |buckets| {
                let (_, bucket) = buckets.hover_bucket(idx)?;
                match bucket.winner()? {
                    BucketWinner::Comment
                    | BucketWinner::GitHubThread
                    | BucketWinner::FindMatch => bucket.primary_row,
                    BucketWinner::Hunk(_) => None,
                }
            },
        )
    }

    /// Seeds a deterministic hover tooltip at `fraction` (`0.0..=1.0`) of the rail's height for
    /// headless scenes and visual snapshots (`fallback_height` positions frame 1 before layout
    /// reports the measured height).
    pub fn set_hover_for_scene_fraction(
        &mut self,
        fraction: f32,
        fallback_height: f32,
        tooltip: impl Into<String>,
    ) {
        let frac = fraction.clamp(0.0, 1.0);
        self.hover = Some(RailHover {
            bucket: 0,
            y: frac * fallback_height.max(1.0),
            y_fraction: Some(frac),
            tooltip: tooltip.into(),
        });
    }
}

impl AppState {
    /// Whether the overview rail is enabled (live-previews the Settings draft while open).
    pub fn overview_rail_enabled(&self) -> bool {
        if self.settings.open {
            self.settings.draft.diff.overview_rail
        } else {
            self.app_config.diff.overview_rail
        }
    }

    /// Ensures `self.overview_rail` holds up-to-date [`OverviewMarks`] for the current file,
    /// view mode, review statuses, comments, GitHub threads, find matches, and wrap width.
    ///
    /// Runs in $O(1)$ when nothing changed; never recomputes on scroll or hover frames.
    pub(crate) fn ensure_overview_rail(&self, columns: usize, theme: &GuiTheme) {
        let theme_key = (theme.id.clone(), theme.dark);
        let mut theme_slot = self.overview_rail.last_theme.borrow_mut();
        if theme_slot.as_ref() != Some(&theme_key) {
            *theme_slot = Some(theme_key);
            self.overview_rail.marks_rev.bump();
            self.overview_rail.viewport_rev.bump();
        }
        drop(theme_slot);

        let rows_version = match self.main_view_mode {
            MainViewMode::Diff => self.diff_rows_versioned().1,
            MainViewMode::Source => self.source_lines_versioned().1,
        };
        let key = OverviewInputsKey {
            mode: self.main_view_mode,
            rows_version,
            rail_rev: self.overview_rail.rail_rev,
            columns,
        };
        if self.overview_rail.inputs_key.get() == Some(key) {
            return;
        }
        let marks = match self.main_view_mode {
            MainViewMode::Diff => self.build_diff_overview_marks(columns),
            MainViewMode::Source => self.build_source_overview_marks(columns),
        };
        *self.overview_rail.marks.borrow_mut() = marks;
        let next_ver = self.overview_rail.marks_version.get().wrapping_add(1);
        self.overview_rail.marks_version.set(next_ver);
        self.overview_rail.inputs_key.set(Some(key));
        self.overview_rail.marks_rev.bump();
    }

    pub(crate) fn build_diff_overview_marks(&self, columns: usize) -> OverviewMarks {
        let Some(focused) = &self.focused else {
            return OverviewMarks::default();
        };
        if focused.has_no_lines() {
            return OverviewMarks::default();
        }
        let rows: Rc<DiffRows> = self.diff_rows();
        if rows.is_empty() {
            return OverviewMarks::default();
        }
        let weighted = columns > 0;
        let card_cols = columns.max(40);
        let threads = self.pr_threads();

        let comment_weight = |comment_idx: usize| -> usize {
            if !weighted {
                return 1;
            }
            let Some(c) = focused.comments.get(comment_idx) else {
                return 3;
            };
            let folded = c.fold.collapsed == Some(true)
                || (c.state != CommentState::Open && c.fold.collapsed != Some(false));
            if folded {
                2
            } else {
                3 + lines_at(c.body.len(), card_cols).min(8)
                    + c.replies.len().min(4).saturating_mul(2)
            }
        };
        let thread_weight = |thread_idx: usize| -> usize {
            if !weighted {
                return 1;
            }
            let Some(t) = threads.get(thread_idx) else {
                return 3;
            };
            if t.is_resolved {
                2
            } else {
                3 + t.comments.len().min(6).saturating_mul(2)
            }
        };

        let mut builder = OverviewMarksBuilder::with_capacity(rows.len(), weighted);
        for row in rows.rows() {
            match *row {
                DiffRow::FileComment { comment, .. } => {
                    let idx = builder.push_row(comment_weight(comment), None, None);
                    builder.push_tick(idx, TickKind::Comment, None);
                }
                DiffRow::FileThread { thread, .. } => {
                    let idx = builder.push_row(thread_weight(thread), None, None);
                    builder.push_tick(idx, TickKind::GitHubThread, None);
                }
                DiffRow::LineComment { comment, .. } => {
                    let line = focused.comments.get(comment).and_then(|c| c.start_line);
                    let idx = builder.push_row(comment_weight(comment), None, line);
                    builder.push_tick(idx, TickKind::Comment, line);
                }
                DiffRow::LineThread { thread, .. } => {
                    let line = rows
                        .thread_of_row(*row)
                        .and_then(|placed| match placed.place {
                            ThreadPlace::Line { line, .. } => Some(line),
                            _ => threads
                                .get(placed.index)
                                .and_then(|t| t.line.or(t.original_line)),
                        })
                        .or_else(|| threads.get(thread).and_then(|t| t.line.or(t.original_line)));
                    let idx = builder.push_row(thread_weight(thread), None, line);
                    builder.push_tick(idx, TickKind::GitHubThread, line);
                }
                DiffRow::Line { hunk, line } => {
                    let reviewed = focused
                        .hunk_statuses
                        .get(hunk)
                        .is_some_and(|s| *s == DerivedStatus::Reviewed);
                    let hunk_data = focused.diff.hunks.get(hunk);
                    let (weight, change, line_no) = match rows.layout() {
                        DiffLayoutMode::Unified => {
                            let dl = hunk_data.and_then(|h| h.lines.get(line));
                            let w = if weighted {
                                dl.map_or(1, |l| lines_at(l.content.len(), columns))
                            } else {
                                1
                            };
                            let change = dl.and_then(|l| match l.kind {
                                DiffLineKind::Added => Some((HunkMarkKind::Added, reviewed)),
                                DiffLineKind::Deleted => Some((HunkMarkKind::Deleted, reviewed)),
                                DiffLineKind::Context => None,
                            });
                            let line_no = dl.and_then(|l| l.new_line.or(l.old_line));
                            (w, change, line_no)
                        }
                        DiffLayoutMode::SideBySide => {
                            let pair = hunk_data.and_then(|h| h.side_by_side.get(line));
                            let w = if weighted {
                                let lw = pair
                                    .and_then(|p| p.left.as_ref())
                                    .map_or(1, |l| lines_at(l.content.len(), columns));
                                let rw = pair
                                    .and_then(|p| p.right.as_ref())
                                    .map_or(1, |l| lines_at(l.content.len(), columns));
                                lw.max(rw)
                            } else {
                                1
                            };
                            let left_del = pair
                                .and_then(|p| p.left.as_ref())
                                .is_some_and(|l| l.kind == DiffLineKind::Deleted);
                            let right_add = pair
                                .and_then(|p| p.right.as_ref())
                                .is_some_and(|l| l.kind == DiffLineKind::Added);
                            let change = match (left_del, right_add) {
                                (true, true) => Some((HunkMarkKind::Changed, reviewed)),
                                (true, false) => Some((HunkMarkKind::Deleted, reviewed)),
                                (false, true) => Some((HunkMarkKind::Added, reviewed)),
                                (false, false) => None,
                            };
                            let line_no = pair
                                .and_then(|p| p.right.as_ref().and_then(|l| l.new_line))
                                .or_else(|| {
                                    pair.and_then(|p| p.left.as_ref().and_then(|l| l.old_line))
                                });
                            (w, change, line_no)
                        }
                    };
                    builder.push_row(weight, change, line_no);
                }
                DiffRow::HunkHeader { .. } => {
                    builder.push_row(if weighted { 2 } else { 1 }, None, None);
                }
                DiffRow::Gap { .. } => {
                    builder.push_row(1, None, None);
                }
            }
        }
        builder.finish()
    }

    pub(crate) fn build_source_overview_marks(&self, columns: usize) -> OverviewMarks {
        let Some(source) = &self.source_view else {
            return OverviewMarks::default();
        };
        if source.blob.is_binary || source.blob.truncated {
            return OverviewMarks::default();
        }
        let lines: Rc<SourceLines> = self.source_lines();
        if lines.is_empty() {
            return OverviewMarks::default();
        }
        let line_count = lines.len();
        let weighted = columns > 0;
        // Only overlay the review's diff, comments, and PR threads when Source view shows the
        // review's head revision — never when peeled back to an older commit or browsing a ref.
        let matches_review_head = self.source_rev.is_none() && !self.is_read_only_browse();
        let focused_match = if matches_review_head {
            self.focused.as_ref().filter(|f| f.stat.path == source.path)
        } else {
            None
        };
        let changes = if matches_review_head {
            source_line_changes(
                focused_match.map(|f| (&f.diff, f.hunk_statuses.as_slice())),
                self.source_gutter.as_ref(),
                line_count,
            )
        } else {
            Vec::new()
        };

        let mut comment_lines: HashSet<u32> = HashSet::new();
        if matches_review_head {
            for c in &source.comments {
                if c.side == DiffSide::New
                    && let Some(n) = c.start_line
                {
                    comment_lines.insert(n);
                }
            }
            if let Some(gutter) = &self.source_gutter {
                for (i, line) in gutter.lines.iter().enumerate() {
                    if line.comments > 0 {
                        comment_lines.insert((i + 1) as u32);
                    }
                }
            }
        }

        let mut thread_lines: HashSet<u32> = HashSet::new();
        if let Some(focused) = focused_match {
            let placed = review_threads::placed_in_file(
                self.pr_threads(),
                &focused.comments,
                &self.comment_labels,
                &focused.stat.path,
                &focused.diff,
            );
            for p in placed {
                if let ThreadPlace::Line {
                    side: DiffSide::New,
                    line,
                } = p.place
                {
                    thread_lines.insert(line);
                }
            }
        }

        let find_lines: HashSet<u32> = self
            .find
            .as_ref()
            .map(|f| f.matches.iter().map(|m| m.line).collect())
            .unwrap_or_default();

        let mut builder = OverviewMarksBuilder::with_capacity(line_count, weighted);
        for row_idx in 0..line_count {
            let line_no = (row_idx + 1) as u32;
            let w = if weighted {
                lines_at(
                    lines.line(&source.blob.text, row_idx).map_or(0, str::len),
                    columns,
                )
            } else {
                1
            };
            let change = changes.get(row_idx).copied().flatten();
            let idx = builder.push_row(w, change, Some(line_no));
            if comment_lines.contains(&line_no) {
                builder.push_tick(idx, TickKind::Comment, Some(line_no));
            }
            if thread_lines.contains(&line_no) {
                builder.push_tick(idx, TickKind::GitHubThread, Some(line_no));
            }
            if find_lines.contains(&line_no) {
                builder.push_tick(idx, TickKind::FindMatch, Some(line_no));
            }
        }
        builder.finish()
    }

    /// Scrolls the main pane to `row_index`. When `move_cursor` is `true` (keyboard stepping),
    /// moves `active_diff_cursor` to the target line so hunk keys act on it; otherwise marks
    /// the scroll as reader-driven so the off-screen cursor guard stays armed.
    fn scroll_to_overview_row(
        &mut self,
        row_index: usize,
        scroll_key: &'static str,
        move_cursor: bool,
        tx: &mut Tx,
    ) {
        match self.main_view_mode {
            MainViewMode::Diff => {
                let rows = self.diff_rows();
                if let Some(focused) = &self.focused
                    && row_index < rows.len()
                {
                    if move_cursor {
                        if let Some((side, line)) = rows.line_at(row_index, focused) {
                            self.active_diff_cursor = Some((side, line, None));
                            self.preview.clear_manual_scroll();
                        } else {
                            self.preview.mark_manual_scroll();
                        }
                    } else {
                        self.preview.mark_manual_scroll();
                    }
                    let key = self.main_row_key(&rows.key(row_index, focused));
                    tx.scroll_into_view_in(scroll_key, key);
                }
            }
            MainViewMode::Source => {
                let count = self.source_lines().len();
                if row_index < count {
                    let line = (row_index + 1) as u32;
                    if move_cursor {
                        self.active_diff_cursor = Some((DiffSide::New, line, None));
                        self.preview.clear_manual_scroll();
                    } else {
                        self.preview.mark_manual_scroll();
                    }
                    let key = self.source_line_key(line);
                    tx.scroll_into_view_in(scroll_key, key);
                }
            }
        }
    }
}

/// Wraps a Diff or Source scroll `viewport` with the 12px overview rail on its right edge and
/// the edge-safe hover tooltip anchored cleanly to the rail's left.
pub(crate) fn with_overview_rail(
    viewport: El,
    scroll_key: &'static str,
    columns: usize,
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    s.ensure_overview_rail(columns, theme);

    let colors = RailColors::from_theme(theme);
    let marks_for_hunks = s.overview_rail.marks.clone();
    let ver_for_hunks = s.overview_rail.marks_version.clone();
    let buckets_for_hunks = s.overview_rail.buckets.clone();

    let hunk_canvas = el()
        .shape_with_live(
            &s.overview_rail.marks_rev,
            move |size, _scale, mut shape| {
                shape.clear();
                let w = size[0];
                let h = size[1];
                if w <= 0.0 || h <= 0.0 {
                    return shape;
                }
                // Subtle track background + 1px left divider.
                shape = shape.rect([0.0, 0.0, w, h], colors.track_bg);
                shape = shape.rect([0.0, 0.0, 1.0, h], colors.border);

                let bucket_count = h.round().max(1.0) as usize;
                let bar_x = 3.0_f32.min((w - 2.0).max(1.0));
                let bar_w = (w - bar_x - 3.0).max(2.0);
                let half_w = bar_w * 0.5;

                OverviewRailUi::with_buckets(
                    &marks_for_hunks,
                    &ver_for_hunks,
                    &buckets_for_hunks,
                    bucket_count,
                    |buckets| {
                        for run in buckets.hunk_runs() {
                            let y = run.start as f32;
                            let rh = ((run.end - run.start) as f32)
                                .max(MIN_HUNK_BAR_HEIGHT)
                                .min((h - y).max(0.0));
                            if rh <= 0.0 {
                                continue;
                            }
                            let add = if run.hunk.reviewed {
                                colors.add_reviewed
                            } else {
                                colors.add
                            };
                            let del = if run.hunk.reviewed {
                                colors.del_reviewed
                            } else {
                                colors.del
                            };
                            shape = match run.hunk.kind {
                                HunkMarkKind::Added => {
                                    shape.rounded_rect([bar_x, y, bar_w, rh], 1.0, add)
                                }
                                HunkMarkKind::Deleted => {
                                    shape.rounded_rect([bar_x, y, bar_w, rh], 1.0, del)
                                }
                                HunkMarkKind::Changed => shape
                                    .rounded_rect_corners(
                                        [bar_x, y, half_w, rh],
                                        [1.0, 0.0, 0.0, 1.0],
                                        del,
                                    )
                                    .rounded_rect_corners(
                                        [bar_x + half_w, y, bar_w - half_w, rh],
                                        [0.0, 1.0, 1.0, 0.0],
                                        add,
                                    ),
                            };
                        }
                        shape
                    },
                )
            },
        )
        .key("overview-rail-hunks")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden();

    let scroll_for_band = s.preview.text_scroll_handle();
    let viewport_canvas = el()
        .shape_with_live(
            &s.overview_rail.viewport_rev,
            move |size, _scale, mut shape| {
                shape.clear();
                let w = size[0];
                let h = size[1];
                if w <= 1.0 || h <= 0.0 {
                    return shape;
                }
                let pos = scroll_for_band.get();
                let Some(band) = viewport_band(h, pos.offset[1], pos.max[1], pos.viewport[1])
                else {
                    return shape;
                };
                let x = 1.0;
                let bw = (w - 1.0).max(1.0);
                shape = shape.rounded_rect([x, band.y, bw, band.height], 1.5, colors.viewport_fill);
                // Crisp 1px border around the translucent viewport band.
                shape = shape
                    .rect([x, band.y, bw, 1.0], colors.viewport_border)
                    .rect(
                        [x, (band.y + band.height - 1.0).max(band.y), bw, 1.0],
                        colors.viewport_border,
                    )
                    .rect([x, band.y, 1.0, band.height], colors.viewport_border)
                    .rect(
                        [(x + bw - 1.0).max(x), band.y, 1.0, band.height],
                        colors.viewport_border,
                    );
                shape
            },
        )
        .key("overview-rail-viewport")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden();

    let marks_for_ticks = s.overview_rail.marks.clone();
    let ver_for_ticks = s.overview_rail.marks_version.clone();
    let buckets_for_ticks = s.overview_rail.buckets.clone();
    let ticks_canvas = el()
        .shape_with_live(
            &s.overview_rail.marks_rev,
            move |size, _scale, mut shape| {
                shape.clear();
                let w = size[0];
                let h = size[1];
                if w <= 0.0 || h <= 0.0 {
                    return shape;
                }
                let bucket_count = h.round().max(1.0) as usize;
                let tick_x = 2.0_f32.min((w - 2.0).max(1.0));
                let tick_w = (w - tick_x - 2.0).max(2.0);

                OverviewRailUi::with_buckets(
                    &marks_for_ticks,
                    &ver_for_ticks,
                    &buckets_for_ticks,
                    bucket_count,
                    |buckets| {
                        for run in buckets.tick_runs() {
                            let color = match run.kind {
                                TickKind::Comment => colors.comment,
                                TickKind::GitHubThread => colors.thread,
                                TickKind::FindMatch => colors.find,
                            };
                            let center = (run.start as f32 + run.end as f32) * 0.5;
                            let rh = ((run.end - run.start) as f32).max(TICK_HEIGHT);
                            let y = (center - rh * 0.5).clamp(0.0, (h - rh).max(0.0));
                            shape = shape.rounded_rect([tick_x, y, tick_w, rh], 1.0, color);
                        }
                        shape
                    },
                )
            },
        )
        .key("overview-rail-ticks")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden();

    let accessible_name = match s.main_view_mode {
        MainViewMode::Diff => "Diff overview rail",
        MainViewMode::Source => "Source overview rail",
    };
    let description = s.overview_rail.accessible_summary();

    let rail = el()
        .key(OVERVIEW_RAIL_KEY)
        .w(DESKTOP_RAIL_WIDTH)
        .h_full()
        .cursor(Cursor::Pointer)
        .role("group")
        .label(accessible_name)
        .description(description)
        .focusable(true)
        .keyboard_focus_only()
        .wheel_scrolls(scroll_key)
        .on_layout_tx(|st: &mut AppState, rect, tx: &mut Tx| {
            let prev = st.overview_rail.height();
            st.overview_rail.set_height(rect[3]);
            let needs_tooltip_reposition = st
                .overview_rail
                .hover
                .as_ref()
                .is_some_and(|h| h.y_fraction.is_some())
                && (st.overview_rail.height() - prev).abs() > 0.25;
            if !needs_tooltip_reposition {
                tx.live_only();
            }
        })
        .on_drag(move |st: &mut AppState, d: &mut Drag, tx: &mut Tx| {
            st.overview_rail.set_height(d.h);
            let pos = st.preview.text_scroll_pos();
            match d.phase {
                Phase::Down => {
                    st.overview_rail.drag_start_offset = pos.offset[1];
                    if let Some(row) = st.overview_rail.tick_jump_row_at(d.y, d.h) {
                        st.scroll_to_overview_row(row, scroll_key, false, tx);
                    } else {
                        let target_y =
                            scroll_offset_for_rail_y(d.y, d.h, pos.max[1], pos.viewport[1]);
                        if (target_y - pos.offset[1]).abs() > 0.5 {
                            st.preview.mark_manual_scroll();
                            tx.scroll_to_y(scroll_key, target_y);
                        }
                    }
                    if let Some(tip) = st.overview_rail.tooltip_at(d.y, d.h) {
                        tx.announce(tip, LiveRegion::Polite);
                    }
                    tx.live_only();
                }
                Phase::Move => {
                    let target_y = scroll_offset_for_rail_y(d.y, d.h, pos.max[1], pos.viewport[1]);
                    if (target_y - pos.offset[1]).abs() > 0.5 {
                        st.preview.mark_manual_scroll();
                        tx.scroll_to_y(scroll_key, target_y);
                    }
                    tx.live_only();
                }
                Phase::Up => {
                    if d.cancelled()
                        && (st.overview_rail.drag_start_offset - pos.offset[1]).abs() > 0.5
                    {
                        st.preview.mark_manual_scroll();
                        tx.scroll_to_y(scroll_key, st.overview_rail.drag_start_offset);
                    }
                    tx.live_only();
                }
            }
        })
        .on_pointer_move_local(|st: &mut AppState, p: PointerEvent, tx: &mut Tx| {
            if !st.overview_rail.update_hover(p.y) {
                tx.live_only();
            }
        })
        .on_hover_change(|st: &mut AppState, inside: bool, tx: &mut Tx| {
            if inside || !st.overview_rail.clear_hover() {
                tx.live_only();
            }
        })
        .on_key(
            move |st: &mut AppState, e: &KeyEvent, tx: &mut Tx| -> bool {
                if e.mods.ctrl || e.mods.cmd || e.mods.alt {
                    return false;
                }
                let forward = match &e.key {
                    Key::Escape => {
                        st.focus_pane(FocusPane::Diff, tx);
                        return true;
                    }
                    Key::Down => Some(true),
                    Key::Up => Some(false),
                    Key::Text(t) if t == "j" || t == "n" => Some(true),
                    Key::Text(t) if t == "k" || t == "p" => Some(false),
                    Key::Home => {
                        st.overview_rail.keyboard_row = Some(0);
                        st.preview.mark_manual_scroll();
                        tx.scroll_to_y(scroll_key, 0.0);
                        tx.announce("Top of file", LiveRegion::Polite);
                        return true;
                    }
                    Key::End => {
                        let last = st.overview_rail.marks.borrow().total_rows.saturating_sub(1);
                        st.overview_rail.keyboard_row = Some(last);
                        st.preview.mark_manual_scroll();
                        tx.scroll_to_bottom_instant(scroll_key);
                        tx.announce("Bottom of file", LiveRegion::Polite);
                        return true;
                    }
                    _ => None,
                };
                let Some(forward) = forward else {
                    return false;
                };
                let current = st.overview_rail.keyboard_row;
                let step = st
                    .overview_rail
                    .marks
                    .borrow()
                    .step_mark_from(current, forward);
                if let Some((target_row, announcement)) = step {
                    st.overview_rail.keyboard_row = Some(target_row);
                    st.scroll_to_overview_row(target_row, scroll_key, true, tx);
                    tx.announce(announcement, LiveRegion::Polite);
                } else {
                    tx.announce("No marks", LiveRegion::Polite);
                }
                true
            },
        )
        .child(hunk_canvas)
        .child(viewport_canvas)
        .child(ticks_canvas);

    let mut wrapper = row()
        .key("overview-rail-wrapper")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(viewport)
        .child(rail);

    if let Some(hover) = &s.overview_rail.hover {
        wrapper = wrapper.child(render_rail_tooltip(
            hover,
            s.overview_rail.height(),
            theme,
            kit,
        ));
    }
    wrapper
}

/// Edge-safe hover tooltip anchored cleanly to the left of the right-edge overview rail.
/// Kept isolated so adopting `HoverCard::boundary(...)` / `PointerEdgePolicy::Flip` in a future
/// Rune bump is a one-line swap here.
fn render_rail_tooltip(hover: &RailHover, rail_height: f32, theme: &GuiTheme, kit: &Kit) -> El {
    let resolved_y = match hover.y_fraction {
        Some(fraction) if rail_height > 0.0 => fraction * rail_height,
        _ => hover.y,
    };
    let top = if rail_height > 0.0 {
        let max_y = (rail_height - TOOLTIP_ESTIMATED_HEIGHT - 4.0).max(4.0);
        (resolved_y - TOOLTIP_ESTIMATED_HEIGHT * 0.5).clamp(4.0, max_y)
    } else {
        (resolved_y - TOOLTIP_ESTIMATED_HEIGHT * 0.5).max(4.0)
    };
    el().key(OVERVIEW_RAIL_TOOLTIP_KEY)
        .pin(None, Some(top), Some(DESKTOP_RAIL_WIDTH + 6.0), None)
        .px(8.0)
        .py(4.0)
        .radius(5.0)
        .fill(theme.bar)
        .border(1.0, theme.border)
        .role("tooltip")
        .label(hover.tooltip.clone())
        .child(
            text(hover.tooltip.clone())
                .font(theme.small(kit))
                .color(theme.ink),
        )
}
