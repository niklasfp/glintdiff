//! Frontend-neutral overview rail model shared by `glintdiff` (TUI) and `glintdiff-gui` (desktop).
//!
//! Computes hunk bands (added, deleted, changed, and reviewed state), reviewer comments, GitHub
//! review threads, and in-file find matches once per file or data change — never inside a frame —
//! and projects them into a bounded number of pixel or cell buckets (`<= MAX_BUCKETS`), so rail
//! rendering and hit testing stay bounded on 20,000+ line diffs.

use crate::diff::{DiffLineKind, FileDiff};
use crate::store::DerivedStatus;
use crate::workspace_view::{SourceDiffGutter, SourceGutterChange};

/// Upper bound on projected rail buckets so memory and paint cost stay strictly bounded.
pub const MAX_BUCKETS: usize = 4096;

/// Width of the desktop overview rail in logical points.
pub const DESKTOP_RAIL_WIDTH: f32 = 12.0;

/// Minimum height of the translucent viewport band on the desktop rail, in logical points.
pub const MIN_VIEWPORT_BAND_HEIGHT: f32 = 14.0;

/// Change classification of a hunk bar on the overview rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HunkMarkKind {
    /// Added lines only.
    Added,
    /// Deleted lines only.
    Deleted,
    /// Both added and deleted lines (split delete/add bar).
    Changed,
}

impl HunkMarkKind {
    /// Combines two hunk kinds that land in the same band or bucket.
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Added, Self::Added) => Self::Added,
            (Self::Deleted, Self::Deleted) => Self::Deleted,
            _ => Self::Changed,
        }
    }

    /// Title-cased label for single-mark tooltips and announcements.
    #[must_use]
    pub const fn label(self, reviewed: bool) -> &'static str {
        match (self, reviewed) {
            (Self::Added, false) => "Added hunk",
            (Self::Deleted, false) => "Deleted hunk",
            (Self::Changed, false) => "Changed hunk",
            (Self::Added, true) => "Reviewed added hunk",
            (Self::Deleted, true) => "Reviewed deleted hunk",
            (Self::Changed, true) => "Reviewed changed hunk",
        }
    }

    /// Lowercase phrase used inside multi-mark summaries.
    #[must_use]
    pub const fn lowercase_label(self, reviewed: bool) -> &'static str {
        match (self, reviewed) {
            (Self::Added, false) => "added hunk",
            (Self::Deleted, false) => "deleted hunk",
            (Self::Changed, false) => "changed hunk",
            (Self::Added, true) => "reviewed added hunk",
            (Self::Deleted, true) => "reviewed deleted hunk",
            (Self::Changed, true) => "reviewed changed hunk",
        }
    }
}

/// Foreground tick mark kinds, ordered ascending by display/cell priority:
/// `Comment > GitHubThread > FindMatch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TickKind {
    /// In-file find match (only present while the find bar is open).
    FindMatch,
    /// Pull request review thread from GitHub.
    GitHubThread,
    /// Reviewer's own comment.
    Comment,
}

impl TickKind {
    /// Numeric priority rank (always above hunk bands).
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::FindMatch => 3,
            Self::GitHubThread => 4,
            Self::Comment => 5,
        }
    }

    /// Title-cased label for single-mark tooltips and status text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Comment => "Comment",
            Self::GitHubThread => "GitHub thread",
            Self::FindMatch => "Find match",
        }
    }

    /// Lowercase singular/plural phrase for multi-mark summaries.
    #[must_use]
    pub fn phrase(self, count: u32) -> String {
        match (self, count) {
            (Self::Comment, 1) => "comment".to_string(),
            (Self::Comment, n) => format!("{n} comments"),
            (Self::GitHubThread, 1) => "GitHub thread".to_string(),
            (Self::GitHubThread, n) => format!("{n} GitHub threads"),
            (Self::FindMatch, 1) => "find match".to_string(),
            (Self::FindMatch, n) => format!("{n} find matches"),
        }
    }
}

/// One contiguous changed-line band in the file's row space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkBand {
    /// Inclusive start in row-height units.
    pub start: usize,
    /// Exclusive end in row-height units (always `> start`).
    pub end: usize,
    pub kind: HunkMarkKind,
    /// True when the hunk's status is `DerivedStatus::Reviewed` (drawn dimmed).
    pub reviewed: bool,
    /// First 1-based line number in the band (`None` only if unavailable).
    pub first_line: Option<u32>,
    /// Last 1-based line number in the band.
    pub last_line: Option<u32>,
    /// Row index to jump to when activated.
    pub target_row: usize,
}

/// One point tick mark (comment, GitHub thread, or find match) in the file's row space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverviewTick {
    /// Position in row-height units (start of the row).
    pub pos: usize,
    pub kind: TickKind,
    /// 1-based line number (`None` for file-level comments or threads).
    pub line: Option<u32>,
    /// Row index to jump to when activated.
    pub target_row: usize,
}

/// Precomputed overview rail marks for one file in one view (Diff or Source).
///
/// Built once whenever the file, layout, review status, comments, GitHub threads, find matches,
/// or wrap width changes — never inside a render frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverviewMarks {
    /// Total height in row-height units (`0` when empty).
    pub total_units: usize,
    /// Total number of rows in the pane.
    pub total_rows: usize,
    /// Hunk bands sorted by `start`.
    pub hunks: Vec<HunkBand>,
    /// Foreground ticks sorted by `pos`.
    pub ticks: Vec<OverviewTick>,
    /// Cumulative start unit per row (length `total_rows + 1`) when rows have variable/wrapped
    /// heights; `None` when every row has weight 1.
    row_units: Option<Vec<usize>>,
}

impl OverviewMarks {
    /// Whether the pane has no rows to map onto a rail.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_units == 0 || self.total_rows == 0
    }

    /// Whether there is at least one hunk band or tick mark.
    #[must_use]
    pub fn has_marks(&self) -> bool {
        !self.hunks.is_empty() || !self.ticks.is_empty()
    }

    /// Maps a unit position `0..total_units` back to a row index `0..total_rows`.
    #[must_use]
    pub fn row_for_unit(&self, unit: usize) -> usize {
        if self.total_rows == 0 {
            return 0;
        }
        match &self.row_units {
            None => unit.min(self.total_rows - 1),
            Some(prefix) => {
                // `prefix` has length `total_rows + 1` with monotonic start units.
                let idx = prefix.partition_point(|&start| start <= unit);
                idx.saturating_sub(1).min(self.total_rows - 1)
            }
        }
    }

    /// Maps a normalised vertical fraction in `0.0..=1.0` to a row index.
    #[must_use]
    pub fn row_for_fraction(&self, fraction: f32) -> usize {
        if self.total_units == 0 || self.total_rows == 0 {
            return 0;
        }
        let f = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let unit = ((f * self.total_units as f32).floor() as usize)
            .min(self.total_units.saturating_sub(1));
        self.row_for_unit(unit)
    }

    /// Returns the unit start offset of `row`.
    #[must_use]
    pub fn unit_for_row(&self, row: usize) -> usize {
        if self.total_rows == 0 {
            return 0;
        }
        let row = row.min(self.total_rows - 1);
        match &self.row_units {
            None => row,
            Some(prefix) => prefix.get(row).copied().unwrap_or(self.total_units),
        }
    }

    /// Projects the marks into `bucket_count` merged pixel or cell buckets (clamped to
    /// `1..=MAX_BUCKETS`).
    #[must_use]
    pub fn project(&self, bucket_count: usize) -> OverviewBuckets {
        let count = bucket_count.min(MAX_BUCKETS);
        if count == 0 || self.is_empty() {
            return OverviewBuckets::default();
        }
        let total = self.total_units;
        let mut buckets = vec![OverviewBucket::default(); count];

        for band in &self.hunks {
            let b0 = ((band.start as u128 * count as u128) / total as u128) as usize;
            let end_num = (band.end as u128 * count as u128).saturating_sub(1);
            let b1 = (end_num / total as u128) as usize;
            let b0 = b0.min(count - 1);
            let b1 = b1.clamp(b0, count - 1);
            let rank = if band.reviewed { 1 } else { 2 };
            let single_bucket = b0 == b1;
            for bucket in &mut buckets[b0..=b1] {
                bucket.hunk = Some(match bucket.hunk {
                    None => BucketHunk {
                        kind: band.kind,
                        reviewed: band.reviewed,
                    },
                    Some(prev) => BucketHunk {
                        kind: prev.kind.merge(band.kind),
                        reviewed: prev.reviewed && band.reviewed,
                    },
                });
                bucket.hunk_count = bucket.hunk_count.saturating_add(1);
                bucket.record_line_opt(band.first_line);
                bucket.record_line_opt(band.last_line);
                if single_bucket {
                    bucket.consider_primary(rank, band.target_row);
                }
            }
        }

        for tick in &self.ticks {
            let b = (((tick.pos as u128 * count as u128) / total as u128) as usize).min(count - 1);
            let bucket = &mut buckets[b];
            match tick.kind {
                TickKind::Comment => bucket.comment_count = bucket.comment_count.saturating_add(1),
                TickKind::GitHubThread => {
                    bucket.thread_count = bucket.thread_count.saturating_add(1);
                }
                TickKind::FindMatch => bucket.find_count = bucket.find_count.saturating_add(1),
            }
            if let Some(line) = tick.line {
                bucket.record_line(line);
            } else {
                bucket.has_file_mark = true;
            }
            bucket.consider_primary(tick.kind.rank(), tick.target_row);
        }

        OverviewBuckets {
            buckets,
            total_rows: self.total_rows,
        }
    }

    /// Concise accessible summary of the marks on this rail (for ARIA description).
    #[must_use]
    pub fn accessible_summary(&self) -> String {
        let mut comments = 0u32;
        let mut threads = 0u32;
        let mut finds = 0u32;
        for tick in &self.ticks {
            match tick.kind {
                TickKind::Comment => comments += 1,
                TickKind::GitHubThread => threads += 1,
                TickKind::FindMatch => finds += 1,
            }
        }
        let hunks = self.hunks.len();
        let mut parts = Vec::new();
        if hunks > 0 {
            parts.push(if hunks == 1 {
                "1 change".to_string()
            } else {
                format!("{hunks} changes")
            });
        }
        if comments > 0 {
            parts.push(if comments == 1 {
                "1 comment".to_string()
            } else {
                format!("{comments} comments")
            });
        }
        if threads > 0 {
            parts.push(if threads == 1 {
                "1 GitHub thread".to_string()
            } else {
                format!("{threads} GitHub threads")
            });
        }
        if finds > 0 {
            parts.push(if finds == 1 {
                "1 find match".to_string()
            } else {
                format!("{finds} find matches")
            });
        }
        if parts.is_empty() {
            "No marks".to_string()
        } else {
            parts.join(", ")
        }
    }

    /// Steps to the next (`forward == true`) or previous (`forward == false`) mark from
    /// `current_row` (`None` picks the first mark when stepping forward or the last when
    /// stepping backward), returning `(target_row, announcement)` for keyboard accessibility.
    #[must_use]
    pub fn step_mark_from(
        &self,
        current_row: Option<usize>,
        forward: bool,
    ) -> Option<(usize, String)> {
        // Collect navigable targets in row order: ticks and hunk band starts.
        let mut stops: Vec<(usize, u8, String)> =
            Vec::with_capacity(self.ticks.len() + self.hunks.len());
        for tick in &self.ticks {
            let label = match tick.line {
                Some(line) => format!("{}, line {}", tick.kind.label(), format_line(line)),
                None => format!("{}, file", tick.kind.label()),
            };
            stops.push((tick.target_row, tick.kind.rank(), label));
        }
        for band in &self.hunks {
            let label =
                format_hunk_label(band.kind, band.reviewed, band.first_line, band.last_line);
            let rank = if band.reviewed { 1 } else { 2 };
            stops.push((band.target_row, rank, label));
        }
        if stops.is_empty() {
            return None;
        }
        // Sort by target_row ascending, highest priority first on ties, then dedup by row.
        stops.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        stops.dedup_by_key(|stop| stop.0);

        let chosen = match (current_row, forward) {
            (None, true) => stops.first(),
            (None, false) => stops.last(),
            (Some(row), true) => stops
                .iter()
                .find(|stop| stop.0 > row)
                .or_else(|| stops.first()),
            (Some(row), false) => stops
                .iter()
                .rev()
                .find(|stop| stop.0 < row)
                .or_else(|| stops.last()),
        }?;
        Some((chosen.0, chosen.2.clone()))
    }

    /// Steps to the next (`forward == true`) or previous (`forward == false`) mark from
    /// `current_row`, returning `(target_row, announcement)` for keyboard accessibility.
    #[must_use]
    pub fn step_mark(&self, current_row: usize, forward: bool) -> Option<(usize, String)> {
        self.step_mark_from(Some(current_row), forward)
    }
}

/// Incremental builder for [`OverviewMarks`].
pub struct OverviewMarksBuilder {
    total_units: usize,
    total_rows: usize,
    hunks: Vec<HunkBand>,
    ticks: Vec<OverviewTick>,
    row_units: Option<Vec<usize>>,
    open_band: Option<HunkBand>,
}

impl OverviewMarksBuilder {
    /// Creates a builder. Pass `weighted = true` when rows may have heights > 1 (e.g. wrapped
    /// lines in the desktop app) and `false` for uniform 1-unit rows.
    #[must_use]
    pub fn with_capacity(rows: usize, weighted: bool) -> Self {
        let row_units = if weighted {
            let mut v = Vec::with_capacity(rows.saturating_add(1));
            v.push(0);
            Some(v)
        } else {
            None
        };
        Self {
            total_units: 0,
            total_rows: 0,
            hunks: Vec::new(),
            ticks: Vec::new(),
            row_units,
            open_band: None,
        }
    }

    /// Appends one row with estimated height `weight` (clamped to `>= 1`), optional hunk change
    /// `(kind, reviewed)`, and optional 1-based line number. Returns the row index.
    pub fn push_row(
        &mut self,
        weight: usize,
        change: Option<(HunkMarkKind, bool)>,
        line: Option<u32>,
    ) -> usize {
        let row_index = self.total_rows;
        let w = if self.row_units.is_some() {
            weight.max(1)
        } else {
            1
        };
        let start = self.total_units;
        let end = start.saturating_add(w);
        self.total_units = end;
        self.total_rows += 1;
        if let Some(prefix) = &mut self.row_units {
            prefix.push(end);
        }

        match change {
            Some((kind, reviewed)) => match &mut self.open_band {
                Some(band) if band.reviewed == reviewed && band.end == start => {
                    let prev_kind = band.kind;
                    band.end = end;
                    band.kind = prev_kind.merge(kind);
                    // Keep line ranges on one side: prefer new-side lines whenever a changed
                    // band includes added/changed rows instead of mixing old and new numbers.
                    if let Some(l) = line {
                        if prev_kind == HunkMarkKind::Deleted && kind != HunkMarkKind::Deleted {
                            band.first_line = Some(l);
                            band.last_line = Some(l);
                        } else if !(prev_kind != HunkMarkKind::Deleted
                            && kind == HunkMarkKind::Deleted)
                        {
                            band.first_line = Some(band.first_line.map_or(l, |prev| prev.min(l)));
                            band.last_line = Some(band.last_line.map_or(l, |prev| prev.max(l)));
                        }
                    }
                }
                _ => {
                    self.flush_band();
                    self.open_band = Some(HunkBand {
                        start,
                        end,
                        kind,
                        reviewed,
                        first_line: line,
                        last_line: line,
                        target_row: row_index,
                    });
                }
            },
            None => self.flush_band(),
        }
        row_index
    }

    /// Records a foreground tick (comment, GitHub thread, or find match) on `row_index`.
    /// Must be called after `push_row` has added `row_index`.
    pub fn push_tick(&mut self, row_index: usize, kind: TickKind, line: Option<u32>) {
        if row_index >= self.total_rows {
            return;
        }
        let pos = match &self.row_units {
            None => row_index,
            Some(prefix) => prefix.get(row_index).copied().unwrap_or(self.total_units),
        };
        self.ticks.push(OverviewTick {
            pos,
            kind,
            line,
            target_row: row_index,
        });
    }

    fn flush_band(&mut self) {
        if let Some(band) = self.open_band.take() {
            self.hunks.push(band);
        }
    }

    /// Finishes building [`OverviewMarks`].
    #[must_use]
    pub fn finish(mut self) -> OverviewMarks {
        self.flush_band();
        self.ticks
            .sort_by_key(|t| (t.pos, std::cmp::Reverse(t.kind)));
        OverviewMarks {
            total_units: self.total_units,
            total_rows: self.total_rows,
            hunks: self.hunks,
            ticks: self.ticks,
            row_units: self.row_units,
        }
    }
}

/// Computes per-line change kinds and review states for a Source view of `line_count` lines.
///
/// Prefers `diff` + `hunk_statuses` when the source file belongs to the focused diff (so reviewed
/// hunks stay dimmed in Source view too), falling back to `gutter` (`SourceDiffGutter`) in Repo
/// View.
#[must_use]
pub fn source_line_changes(
    diff: Option<(&FileDiff, &[DerivedStatus])>,
    gutter: Option<&SourceDiffGutter>,
    line_count: usize,
) -> Vec<Option<(HunkMarkKind, bool)>> {
    let mut out = vec![None; line_count];
    if line_count == 0 {
        return out;
    }
    if let Some((file_diff, statuses)) = diff {
        for (hunk_idx, hunk) in file_diff.hunks.iter().enumerate() {
            let reviewed = statuses
                .get(hunk_idx)
                .is_some_and(|s| *s == DerivedStatus::Reviewed);
            let lines = &hunk.lines;
            let mut i = 0;
            let mut last_new: Option<u32> = None;
            while i < lines.len() {
                match lines[i].kind {
                    DiffLineKind::Context => {
                        last_new = lines[i].new_line.or(last_new);
                        i += 1;
                    }
                    DiffLineKind::Added => {
                        if let Some(n) = lines[i].new_line {
                            mark_source_line(&mut out, n, HunkMarkKind::Added, reviewed);
                            last_new = Some(n);
                        }
                        i += 1;
                    }
                    DiffLineKind::Deleted => {
                        let mut removed = 0usize;
                        while i < lines.len() && lines[i].kind == DiffLineKind::Deleted {
                            removed += 1;
                            i += 1;
                        }
                        let first_added = i;
                        let mut added = 0usize;
                        while i < lines.len() && lines[i].kind == DiffLineKind::Added {
                            added += 1;
                            i += 1;
                        }
                        let paired = removed.min(added);
                        for offset in 0..added {
                            if let Some(n) = lines[first_added + offset].new_line {
                                let kind = if offset < paired {
                                    HunkMarkKind::Changed
                                } else {
                                    HunkMarkKind::Added
                                };
                                mark_source_line(&mut out, n, kind, reviewed);
                                last_new = Some(n);
                            }
                        }
                        if removed > added {
                            // Pure deletion: anchor on the adjacent surviving new line.
                            let anchor = lines
                                .get(i)
                                .and_then(|l| l.new_line)
                                .or(last_new)
                                .unwrap_or(1);
                            mark_source_line(&mut out, anchor, HunkMarkKind::Deleted, reviewed);
                        }
                    }
                }
            }
        }
        return out;
    }

    if let Some(gutter) = gutter {
        for (idx, line) in gutter.lines.iter().take(line_count).enumerate() {
            let deleted = line.deleted_before || line.deleted_after;
            out[idx] = match (line.change, deleted) {
                (SourceGutterChange::Modified, _) => Some((HunkMarkKind::Changed, false)),
                (SourceGutterChange::Added, true) => Some((HunkMarkKind::Changed, false)),
                (SourceGutterChange::Added, false) => Some((HunkMarkKind::Added, false)),
                (SourceGutterChange::Unchanged, true) => Some((HunkMarkKind::Deleted, false)),
                (SourceGutterChange::Unchanged, false) => None,
            };
        }
    }
    out
}

fn mark_source_line(
    out: &mut [Option<(HunkMarkKind, bool)>],
    line_no: u32,
    kind: HunkMarkKind,
    reviewed: bool,
) {
    let idx = (line_no.saturating_sub(1) as usize).min(out.len().saturating_sub(1));
    out[idx] = Some(match out[idx] {
        None => (kind, reviewed),
        Some((prev_kind, prev_reviewed)) => (prev_kind.merge(kind), prev_reviewed && reviewed),
    });
}

/// Combined hunk bar state inside one projected bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BucketHunk {
    pub kind: HunkMarkKind,
    /// True only if every hunk contributing to this bucket is reviewed.
    pub reviewed: bool,
}

/// Winning visual mark for a single cell (used by the terminal rail).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BucketWinner {
    Comment,
    GitHubThread,
    FindMatch,
    Hunk(BucketHunk),
}

/// Merged marks landing in a single pixel (desktop) or character cell (terminal).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverviewBucket {
    pub hunk: Option<BucketHunk>,
    pub hunk_count: u32,
    pub comment_count: u32,
    pub thread_count: u32,
    pub find_count: u32,
    pub min_line: Option<u32>,
    pub max_line: Option<u32>,
    pub primary_row: Option<usize>,
    primary_rank: u8,
    pub has_file_mark: bool,
}

impl OverviewBucket {
    fn record_line(&mut self, line: u32) {
        self.min_line = Some(self.min_line.map_or(line, |m| m.min(line)));
        self.max_line = Some(self.max_line.map_or(line, |m| m.max(line)));
    }

    fn record_line_opt(&mut self, line: Option<u32>) {
        if let Some(line) = line {
            self.record_line(line);
        }
    }

    fn consider_primary(&mut self, rank: u8, row: usize) {
        if rank > self.primary_rank || self.primary_row.is_none() {
            self.primary_rank = rank;
            self.primary_row = Some(row);
        }
    }

    /// Total number of marks (hunk bands + comments + GitHub threads + find matches) in this
    /// bucket.
    #[must_use]
    pub const fn total_marks(&self) -> u32 {
        self.hunk_count
            .saturating_add(self.comment_count)
            .saturating_add(self.thread_count)
            .saturating_add(self.find_count)
    }

    /// Whether this bucket holds no marks at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.total_marks() == 0
    }

    /// Highest-priority foreground tick in this bucket, if any.
    #[must_use]
    pub const fn top_tick(&self) -> Option<TickKind> {
        if self.comment_count > 0 {
            Some(TickKind::Comment)
        } else if self.thread_count > 0 {
            Some(TickKind::GitHubThread)
        } else if self.find_count > 0 {
            Some(TickKind::FindMatch)
        } else {
            None
        }
    }

    /// Highest-priority mark in this bucket (ticks beat hunks).
    #[must_use]
    pub const fn winner(&self) -> Option<BucketWinner> {
        if self.comment_count > 0 {
            Some(BucketWinner::Comment)
        } else if self.thread_count > 0 {
            Some(BucketWinner::GitHubThread)
        } else if self.find_count > 0 {
            Some(BucketWinner::FindMatch)
        } else if let Some(hunk) = self.hunk {
            Some(BucketWinner::Hunk(hunk))
        } else {
            None
        }
    }

    /// Short tooltip text for hovering this bucket on the desktop rail.
    ///
    /// Single mark examples: `"Comment, line 8,012"`, `"GitHub thread, line 42"`,
    /// `"Find match, line 105"`, `"Changed hunk, lines 10–24"`.
    /// Multiple marks example: `"3 marks, lines 14,810–14,890 · comment, GitHub thread, changed hunk"`.
    #[must_use]
    pub fn tooltip(&self) -> Option<String> {
        let total = self.total_marks();
        if total == 0 {
            return None;
        }
        if total == 1 {
            if self.comment_count == 1 {
                return Some(format_tick_single(TickKind::Comment, self.min_line));
            }
            if self.thread_count == 1 {
                return Some(format_tick_single(TickKind::GitHubThread, self.min_line));
            }
            if self.find_count == 1 {
                return Some(format_tick_single(TickKind::FindMatch, self.min_line));
            }
            if let Some(hunk) = self.hunk {
                return Some(format_hunk_label(
                    hunk.kind,
                    hunk.reviewed,
                    self.min_line,
                    self.max_line,
                ));
            }
        }

        let lines = format_line_suffix(self.min_line, self.max_line, self.has_file_mark);
        let parts = self.mark_parts();
        if parts.is_empty() {
            Some(format!("{total} marks{lines}"))
        } else {
            Some(format!("{total} marks{lines} · {}", parts.join(", ")))
        }
    }

    /// Status-line description for the terminal rail: names the winning mark shown in the cell
    /// and lists any other marks sharing the cell.
    #[must_use]
    pub fn terminal_status(&self) -> Option<String> {
        let total = self.total_marks();
        if total == 0 {
            return None;
        }
        if total == 1 {
            return self.tooltip();
        }
        let winner = self.winner()?;
        let winner_label = match winner {
            BucketWinner::Comment => TickKind::Comment.label(),
            BucketWinner::GitHubThread => TickKind::GitHubThread.label(),
            BucketWinner::FindMatch => TickKind::FindMatch.label(),
            BucketWinner::Hunk(h) => h.kind.label(h.reviewed),
        };
        let rest_count = total - 1;
        let rest_parts = self.other_mark_parts(winner);
        let lines = format_line_suffix(self.min_line, self.max_line, self.has_file_mark);
        if rest_parts.is_empty() {
            Some(format!("{winner_label} (+ {rest_count} more){lines}"))
        } else {
            Some(format!(
                "{winner_label} (+ {rest_count} more: {}){lines}",
                rest_parts.join(", ")
            ))
        }
    }

    fn mark_parts(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if self.comment_count > 0 {
            parts.push(TickKind::Comment.phrase(self.comment_count));
        }
        if self.thread_count > 0 {
            parts.push(TickKind::GitHubThread.phrase(self.thread_count));
        }
        if self.find_count > 0 {
            parts.push(TickKind::FindMatch.phrase(self.find_count));
        }
        if self.hunk_count > 0 {
            parts.push(hunk_phrase(self.hunk_count, self.hunk));
        }
        parts
    }

    fn other_mark_parts(&self, winner: BucketWinner) -> Vec<String> {
        let comments = self
            .comment_count
            .saturating_sub(u32::from(matches!(winner, BucketWinner::Comment)));
        let threads = self
            .thread_count
            .saturating_sub(u32::from(matches!(winner, BucketWinner::GitHubThread)));
        let finds = self
            .find_count
            .saturating_sub(u32::from(matches!(winner, BucketWinner::FindMatch)));
        let hunks = self
            .hunk_count
            .saturating_sub(u32::from(matches!(winner, BucketWinner::Hunk(_))));
        let mut parts = Vec::new();
        if comments > 0 {
            parts.push(TickKind::Comment.phrase(comments));
        }
        if threads > 0 {
            parts.push(TickKind::GitHubThread.phrase(threads));
        }
        if finds > 0 {
            parts.push(TickKind::FindMatch.phrase(finds));
        }
        if hunks > 0 {
            parts.push(hunk_phrase(hunks, self.hunk));
        }
        parts
    }
}

/// One merged vertical hunk bar run in bucket coordinates (`start..end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkRun {
    pub start: usize,
    pub end: usize,
    pub hunk: BucketHunk,
}

/// One merged vertical tick run in bucket coordinates (`start..end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickRun {
    pub start: usize,
    pub end: usize,
    pub kind: TickKind,
}

/// Projected pixel or cell buckets for a specific rail height.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverviewBuckets {
    buckets: Vec<OverviewBucket>,
    total_rows: usize,
}

impl OverviewBuckets {
    #[must_use]
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&OverviewBucket> {
        self.buckets.get(index)
    }

    #[must_use]
    pub fn as_slice(&self) -> &[OverviewBucket] {
        &self.buckets
    }

    /// Resolves the hovered bucket at pixel index `index`. Checks `index` first, then checks
    /// immediate neighbors `index ± 1` for a foreground tick so hovering the edge of a 3px tick
    /// still shows its tooltip.
    #[must_use]
    pub fn hover_bucket(&self, index: usize) -> Option<(usize, &OverviewBucket)> {
        if self.buckets.is_empty() {
            return None;
        }
        let idx = index.min(self.buckets.len() - 1);
        let exact = &self.buckets[idx];
        if exact.top_tick().is_some() {
            return Some((idx, exact));
        }
        // Check adjacent pixels for a foreground tick before falling back to an exact hunk bar.
        if let Some(prev) = idx.checked_sub(1)
            && self.buckets[prev].top_tick().is_some()
        {
            return Some((prev, &self.buckets[prev]));
        }
        if idx + 1 < self.buckets.len() && self.buckets[idx + 1].top_tick().is_some() {
            return Some((idx + 1, &self.buckets[idx + 1]));
        }
        if !exact.is_empty() {
            return Some((idx, exact));
        }
        None
    }

    /// Coalesces consecutive buckets with identical hunk bars into vertical runs, keeping shape
    /// primitives strictly bounded.
    #[must_use]
    pub fn hunk_runs(&self) -> Vec<HunkRun> {
        let mut runs: Vec<HunkRun> = Vec::new();
        for (i, bucket) in self.buckets.iter().enumerate() {
            let Some(hunk) = bucket.hunk else {
                continue;
            };
            if let Some(last) = runs.last_mut()
                && last.end == i
                && last.hunk == hunk
            {
                last.end = i + 1;
            } else {
                runs.push(HunkRun {
                    start: i,
                    end: i + 1,
                    hunk,
                });
            }
        }
        runs
    }

    /// Returns tick runs ordered back-to-front by priority (`FindMatch`, then `GitHubThread`,
    /// then `Comment`) so higher-priority ticks always paint in front.
    #[must_use]
    pub fn tick_runs(&self) -> Vec<TickRun> {
        let mut runs: Vec<TickRun> = Vec::new();
        for kind in [
            TickKind::FindMatch,
            TickKind::GitHubThread,
            TickKind::Comment,
        ] {
            let mut active: Option<TickRun> = None;
            for (i, bucket) in self.buckets.iter().enumerate() {
                let present = match kind {
                    TickKind::Comment => bucket.comment_count > 0,
                    TickKind::GitHubThread => bucket.thread_count > 0,
                    TickKind::FindMatch => bucket.find_count > 0,
                };
                if present {
                    match &mut active {
                        Some(run) if run.end == i => run.end = i + 1,
                        _ => {
                            if let Some(prev) = active.take() {
                                runs.push(prev);
                            }
                            active = Some(TickRun {
                                start: i,
                                end: i + 1,
                                kind,
                            });
                        }
                    }
                } else if let Some(prev) = active.take() {
                    runs.push(prev);
                }
            }
            if let Some(prev) = active.take() {
                runs.push(prev);
            }
        }
        runs
    }

    /// Target row for clicking bucket `index` (snapping to its highest-priority mark if present,
    /// or mapping proportionally to `marks`).
    #[must_use]
    pub fn jump_row(&self, index: usize, marks: &OverviewMarks) -> usize {
        if self.buckets.is_empty() || self.total_rows == 0 {
            return 0;
        }
        let idx = index.min(self.buckets.len() - 1);
        if let Some(row) = self.buckets[idx].primary_row {
            return row.min(self.total_rows - 1);
        }
        let fraction = (idx as f32 + 0.5) / self.buckets.len() as f32;
        marks.row_for_fraction(fraction)
    }
}

/// Vertical position and height of the translucent viewport band on the desktop rail, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportBand {
    pub y: f32,
    pub height: f32,
}

/// Computes the translucent viewport band on a rail of `rail_height` points from a scroll
/// viewport's `offset_y`, `max_scroll_y`, and `viewport_height`.
#[must_use]
pub fn viewport_band(
    rail_height: f32,
    offset_y: f32,
    max_scroll_y: f32,
    viewport_height: f32,
) -> Option<ViewportBand> {
    if !rail_height.is_finite()
        || !viewport_height.is_finite()
        || rail_height <= 0.0
        || viewport_height <= 0.0
    {
        return None;
    }
    let max_scroll = if max_scroll_y.is_finite() {
        max_scroll_y.max(0.0)
    } else {
        0.0
    };
    if max_scroll <= 0.5 {
        return Some(ViewportBand {
            y: 0.0,
            height: rail_height,
        });
    }
    let total = max_scroll + viewport_height;
    let min_h = MIN_VIEWPORT_BAND_HEIGHT.min(rail_height);
    let height = ((viewport_height / total) * rail_height).clamp(min_h, rail_height);
    let offset = if offset_y.is_finite() {
        offset_y.clamp(0.0, max_scroll)
    } else {
        0.0
    };
    let travel = (rail_height - height).max(0.0);
    let y = (offset / max_scroll) * travel;
    Some(ViewportBand { y, height })
}

/// Maps a local pointer `y` on a rail of `rail_height` points to a target scroll offset in
/// `0.0..=max_scroll_y`, centering the viewport band on `y`.
#[must_use]
pub fn scroll_offset_for_rail_y(
    y: f32,
    rail_height: f32,
    max_scroll_y: f32,
    viewport_height: f32,
) -> f32 {
    if !y.is_finite()
        || !rail_height.is_finite()
        || !max_scroll_y.is_finite()
        || !viewport_height.is_finite()
        || rail_height <= 0.0
        || max_scroll_y <= 0.0
        || viewport_height <= 0.0
    {
        return 0.0;
    }
    let total = max_scroll_y + viewport_height;
    let min_h = MIN_VIEWPORT_BAND_HEIGHT.min(rail_height);
    let band_h = ((viewport_height / total) * rail_height).clamp(min_h, rail_height);
    let travel = rail_height - band_h;
    if travel <= 0.0 {
        return 0.0;
    }
    let frac = ((y - band_h * 0.5) / travel).clamp(0.0, 1.0);
    frac * max_scroll_y
}

/// Formats a 1-based line number with thousands separators (e.g. `8,012`, `14,810`).
#[must_use]
pub fn format_line(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_tick_single(kind: TickKind, line: Option<u32>) -> String {
    match line {
        Some(l) => format!("{}, line {}", kind.label(), format_line(l)),
        None => format!("{}, file", kind.label()),
    }
}

fn format_hunk_label(
    kind: HunkMarkKind,
    reviewed: bool,
    first: Option<u32>,
    last: Option<u32>,
) -> String {
    let label = kind.label(reviewed);
    match (first, last) {
        (Some(a), Some(b)) if a == b => format!("{label}, line {}", format_line(a)),
        (Some(a), Some(b)) => format!("{label}, lines {}–{}", format_line(a), format_line(b)),
        (Some(a), None) | (None, Some(a)) => format!("{label}, line {}", format_line(a)),
        (None, None) => label.to_string(),
    }
}

fn format_line_suffix(min: Option<u32>, max: Option<u32>, has_file_mark: bool) -> String {
    match (min, max) {
        (Some(a), Some(b)) if a == b => format!(", line {}", format_line(a)),
        (Some(a), Some(b)) => format!(", lines {}–{}", format_line(a), format_line(b)),
        (Some(a), None) | (None, Some(a)) => format!(", line {}", format_line(a)),
        (None, None) if has_file_mark => ", file".to_string(),
        (None, None) => String::new(),
    }
}

fn hunk_phrase(count: u32, hunk: Option<BucketHunk>) -> String {
    if count == 1 {
        hunk.map_or_else(
            || "hunk".to_string(),
            |h| h.kind.lowercase_label(h.reviewed).to_string(),
        )
    } else {
        format!("{count} hunks")
    }
}

/// Deterministic multi-hunk sample diff shared by both apps' `overview-rail` headless scenes.
#[doc(hidden)]
pub mod sample {
    use crate::FocusedFileView;
    use crate::comment_labels::SystemLabel;
    use crate::diff::{DiffOptions, compute_file_diff};
    use crate::git::{FileBlobs, FileChangeKind, FileChangeStat};
    use crate::preview::DiffPreview;
    use crate::providers::{
        ExternalReviewContext, PrReviewThread, PrThreadComment, PullRequestInfo,
    };
    use crate::search::{InFileFind, SearchQuery};
    use crate::store::{
        AnchorKind, CommentState, DerivedStatus, DiffSide, FileHunkProgress, ReviewComment,
    };

    /// Complete deterministic review fixture for the `overview-rail` visual scenes.
    pub struct SampleOverviewScene {
        pub focused: FocusedFileView,
        pub external: ExternalReviewContext,
        pub find: InFileFind,
        pub comment_line: u32,
        pub focus_hunk: usize,
    }

    /// Builds a realistic multi-hunk diff of `src/proration.rs` showing every overview rail mark
    /// kind: added, deleted, changed, reviewed (dimmed), reviewer comment, GitHub thread, and
    /// find matches.
    #[must_use]
    pub fn overview_rail_scene() -> SampleOverviewScene {
        let mut old_lines: Vec<String> = Vec::new();
        let mut new_lines: Vec<String> = Vec::new();

        let push_same = |old: &mut Vec<String>, new: &mut Vec<String>, lines: &[&str]| {
            for &line in lines {
                old.push(line.to_string());
                new.push(line.to_string());
            }
        };

        // Top context
        push_same(
            &mut old_lines,
            &mut new_lines,
            &[
                "//! Proration and invoice line-item arithmetic for acme/platform.",
                "",
                "use std::ops::Range;",
                "",
            ],
        );

        // Hunk 0: Added only (unreviewed -> bright green)
        for line in [
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
            "pub struct Cents(pub i64);",
            "",
            "impl Cents {",
            "    pub const ZERO: Self = Self(0);",
            "    pub fn from_millis(millis: i64) -> Self {",
            "        Self(millis / 1_000)",
            "    }",
            "}",
            "",
        ] {
            new_lines.push(line.to_string());
        }

        // Unchanged spacer so each hunk stays distinct.
        for i in 0..16 {
            let line = format!("const TIER_LIMIT_{i}: i64 = {};", (i + 1) * 100);
            old_lines.push(line.clone());
            new_lines.push(line);
        }

        // Hunk 1: Deleted only (reviewed -> dimmed red)
        for line in [
            "/// Legacy flat-rate helper removed after day-based proration.",
            "#[allow(dead_code)]",
            "fn legacy_flat_rate(months: i64, rate: i64) -> i64 {",
            "    months * rate",
            "}",
            "",
        ] {
            old_lines.push(line.to_string());
        }

        for i in 0..16 {
            let line = format!("const REGION_CODE_{i}: &str = \"r{i:02}\";");
            old_lines.push(line.clone());
            new_lines.push(line);
        }

        // Hunk 2: Changed hunk (reviewed -> dimmed red|green split)
        for line in [
            "pub fn clamp_discount(pct: i64) -> i64 {",
            "    if pct < 0 { 0 } else if pct > 100 { 100 } else { pct }",
            "}",
            "pub fn round_half_up(v: i64) -> i64 {",
            "    (v + 5) / 10",
            "}",
        ] {
            old_lines.push(line.to_string());
        }
        for line in [
            "pub fn clamp_discount(pct: i64) -> i64 {",
            "    pct.clamp(0, 100)",
            "}",
            "pub fn round_half_up(v: i64) -> i64 {",
            "    v.saturating_add(5) / 10",
            "}",
            "pub fn apply_discount(subtotal: i64, pct: i64) -> i64 {",
            "    let clamped = clamp_discount(pct);",
            "    subtotal.saturating_sub(subtotal.saturating_mul(clamped) / 100)",
            "}",
        ] {
            new_lines.push(line.to_string());
        }

        for i in 0..16 {
            let line = format!("const AUDIT_TAG_{i}: u32 = {i};");
            old_lines.push(line.clone());
            new_lines.push(line);
        }

        // Hunk 3: Changed hunk (unreviewed -> bright red|green) with Comment + GitHub thread!
        let comment_line = (new_lines.len() + 2) as u32;
        let thread_line = (new_lines.len() + 5) as u32;
        for line in [
            "pub fn prorate(total: i64, months: i64, elapsed: i64) -> i64 {",
            "    let share = total * elapsed;",
            "    share / months.max(1)",
            "}",
        ] {
            old_lines.push(line.to_string());
        }
        for line in [
            "pub fn prorate(total: i64, period_days: i64, elapsed_days: i64) -> Cents {",
            "    if elapsed_days <= 0 || period_days <= 0 {",
            "        return Cents::ZERO;",
            "    }",
            "    let share = total.saturating_mul(elapsed_days);",
            "    Cents::from_millis(share.saturating_mul(1_000) / period_days)",
            "}",
        ] {
            new_lines.push(line.to_string());
        }

        for i in 0..16 {
            let line = format!("const LEDGER_SLOT_{i}: usize = {i};");
            old_lines.push(line.clone());
            new_lines.push(line);
        }

        // Hunk 4: Added hunk (unreviewed -> bright green) with find matches!
        for line in [
            "pub fn prorate_batch(totals: &[i64], days: i64, elapsed: i64) -> Vec<Cents> {",
            "    totals.iter().map(|&total| {",
            "        let scaled = total.saturating_mul(elapsed);",
            "        Cents::from_millis(scaled / days.max(1))",
            "    }).collect()",
            "}",
            "pub fn weighted_share(base: i64, weight: i64) -> i64 {",
            "    base.saturating_mul(weight) / 100",
            "}",
        ] {
            new_lines.push(line.to_string());
        }

        for i in 0..16 {
            let line = format!("const RETRY_STEP_{i}: u64 = {};", i * 50);
            old_lines.push(line.clone());
            new_lines.push(line);
        }

        // Hunk 5: Changed hunk near bottom (unreviewed -> bright red|green)
        for line in [
            "pub fn format_cents(cents: i64) -> String {",
            "    format!(\"{}.{:02}\", cents / 100, (cents % 100).abs())",
            "}",
        ] {
            old_lines.push(line.to_string());
        }
        for line in [
            "pub fn format_cents(cents: Cents) -> String {",
            "    let sign = if cents.0 < 0 { \"-\" } else { \"\" };",
            "    let abs = cents.0.unsigned_abs();",
            "    format!(\"{sign}{}.{:02}\", abs / 100, abs % 100)",
            "}",
        ] {
            new_lines.push(line.to_string());
        }

        let old_text = format!("{}\n", old_lines.join("\n"));
        let new_text = format!("{}\n", new_lines.join("\n"));
        let path = "src/proration.rs".to_string();
        let diff = compute_file_diff(&path, None, &old_text, &new_text, &DiffOptions::default());

        let total_hunks = diff.hunks.len();
        let mut hunk_statuses = vec![DerivedStatus::Unreviewed; total_hunks];
        if total_hunks > 1 {
            hunk_statuses[1] = DerivedStatus::Reviewed;
        }
        if total_hunks > 2 {
            hunk_statuses[2] = DerivedStatus::Reviewed;
        }
        let reviewed_hunks = hunk_statuses
            .iter()
            .filter(|&&s| s == DerivedStatus::Reviewed)
            .count();

        let at = crate::comment_time::sample_written_at();
        let comment_hunk_hash = diff.hunks.get(3).map(|h| h.hunk_hash.clone());
        let comments = vec![ReviewComment {
            id: -901,
            session_id: 0,
            path: Some(path.clone()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(comment_line),
            end_line: Some(comment_line),
            hunk_hash: comment_hunk_hash,
            label: SystemLabel::Change.as_str().to_string(),
            blocking: false,
            state: CommentState::Open,
            body: "Prorate on elapsed days, not the calendar month.".to_string(),
            snippet: None,
            github_comment_id: None,
            edited_at: None,
            fold: Default::default(),
            created_at: at,
            updated_at: at,
            replies: Vec::new(),
        }];

        let stat = FileChangeStat {
            path: path.clone(),
            old_path: None,
            kind: FileChangeKind::Modified,
            old_oid: None,
            new_oid: None,
            additions: diff.additions,
            deletions: diff.deletions,
            old_size: old_text.len() as u64,
            new_size: new_text.len() as u64,
            is_binary: false,
            truncated: false,
            is_untracked: false,
            net_diff_hash: "sample-overview-rail".to_string(),
            submodule: None,
            stats_pending: false,
            whole: None,
            before_part: Default::default(),
            old_mode: 0,
            new_mode: 0,
            clean_merges: Vec::new(),
        };

        let find = InFileFind::new(&new_text, SearchQuery::new("saturating_mul"));

        let blobs = FileBlobs {
            old_text: old_text.clone(),
            new_text: new_text.clone(),
            old_bytes: Some(old_text.into_bytes()),
            new_bytes: Some(new_text.into_bytes()),
            is_binary: false,
            truncated: false,
            old_size: stat.old_size,
            new_size: stat.new_size,
        };

        let focused = FocusedFileView {
            stat,
            blobs: blobs.into(),
            diff,
            hunk_statuses,
            hunk_progress: FileHunkProgress {
                total_hunks,
                reviewed_hunks,
                stale_hunks: 0,
                flagged_hunks: 0,
                question_hunks: 0,
            },
            symbols: Vec::new(),
            changed_symbols: Vec::new(),
            file_status: DerivedStatus::Unreviewed,
            shown_reviewed: false,
            comments,
            preview: DiffPreview::default(),
        };

        let external = ExternalReviewContext {
            pull_request: Some(PullRequestInfo {
                provider: "github".to_string(),
                number: 1284,
                title: "PROJ-1234: Day-based invoice proration".to_string(),
                body: String::new(),
                url: "https://github.com/acme/platform/pull/1284".to_string(),
                state: "open".to_string(),
                base_ref: "main".to_string(),
                head_ref: "feat/proration".to_string(),
                fetched_at: at,
                threads: vec![PrReviewThread {
                    id: "PRRT_sample_overview_1".to_string(),
                    path: path.clone(),
                    line: Some(thread_line),
                    original_line: Some(thread_line),
                    side: DiffSide::New,
                    is_resolved: false,
                    comments: vec![PrThreadComment {
                        id: "PRRC_sample_overview_1".to_string(),
                        author: "casey".to_string(),
                        body: "Leap day billed twice?".to_string(),
                        created_at: at,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };

        SampleOverviewScene {
            focused,
            external,
            find,
            comment_line,
            focus_hunk: 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_line_numbers_with_thousands_separators() {
        assert_eq!(format_line(1), "1");
        assert_eq!(format_line(120), "120");
        assert_eq!(format_line(8012), "8,012");
        assert_eq!(format_line(14810), "14,810");
        assert_eq!(format_line(1_234_567), "1,234,567");
    }

    #[test]
    fn merges_contiguous_deleted_and_added_rows_into_changed_band() {
        let mut b = OverviewMarksBuilder::with_capacity(6, false);
        b.push_row(1, None, Some(1));
        b.push_row(1, Some((HunkMarkKind::Deleted, false)), Some(2));
        b.push_row(1, Some((HunkMarkKind::Added, false)), Some(2));
        b.push_row(1, Some((HunkMarkKind::Added, false)), Some(3));
        b.push_row(1, None, Some(4));
        b.push_row(1, Some((HunkMarkKind::Added, true)), Some(5));
        let marks = b.finish();

        assert_eq!(marks.total_rows, 6);
        assert_eq!(marks.total_units, 6);
        assert_eq!(marks.hunks.len(), 2);
        assert_eq!(marks.hunks[0].kind, HunkMarkKind::Changed);
        assert!(!marks.hunks[0].reviewed);
        assert_eq!(marks.hunks[0].start, 1);
        assert_eq!(marks.hunks[0].end, 4);
        assert_eq!(marks.hunks[1].kind, HunkMarkKind::Added);
        assert!(marks.hunks[1].reviewed);
    }

    #[test]
    fn single_mark_tooltips_match_expected_phrasing() {
        let mut b = OverviewMarksBuilder::with_capacity(10, false);
        for i in 0..10 {
            b.push_row(1, None, Some(8008 + i as u32));
        }
        b.push_tick(4, TickKind::Comment, Some(8012));
        b.push_tick(6, TickKind::GitHubThread, Some(8014));
        b.push_tick(8, TickKind::FindMatch, Some(8016));
        let marks = b.finish();
        let buckets = marks.project(10);

        assert_eq!(
            buckets.get(4).and_then(OverviewBucket::tooltip).as_deref(),
            Some("Comment, line 8,012")
        );
        assert_eq!(
            buckets.get(6).and_then(OverviewBucket::tooltip).as_deref(),
            Some("GitHub thread, line 8,014")
        );
        assert_eq!(
            buckets.get(8).and_then(OverviewBucket::tooltip).as_deref(),
            Some("Find match, line 8,016")
        );
    }

    #[test]
    fn priority_and_multi_mark_tooltip_and_terminal_status() {
        let mut b = OverviewMarksBuilder::with_capacity(100, false);
        for i in 0..100 {
            let change = if i == 50 {
                Some((HunkMarkKind::Changed, false))
            } else {
                None
            };
            b.push_row(1, change, Some(14800 + i as u32));
        }
        b.push_tick(10, TickKind::FindMatch, Some(14810));
        b.push_tick(50, TickKind::GitHubThread, Some(14850));
        b.push_tick(90, TickKind::Comment, Some(14890));
        let marks = b.finish();

        // Project all 100 rows into 1 bucket to test merging & priority.
        let buckets = marks.project(1);
        let bucket = buckets.get(0).expect("one bucket");
        assert_eq!(bucket.total_marks(), 4);
        assert_eq!(bucket.winner(), Some(BucketWinner::Comment));
        assert_eq!(bucket.top_tick(), Some(TickKind::Comment));
        assert_eq!(bucket.primary_row, Some(90));

        let tip = bucket.tooltip().expect("tooltip");
        assert!(
            tip.starts_with("4 marks, lines 14,810–14,890"),
            "unexpected tooltip: {tip}"
        );
        assert!(tip.contains("comment"));
        assert!(tip.contains("GitHub thread"));
        assert!(tip.contains("find match"));
        assert!(tip.contains("changed hunk"));

        let status = bucket.terminal_status().expect("status");
        assert!(
            status.starts_with("Comment (+ 3 more:"),
            "unexpected terminal status: {status}"
        );
        assert!(status.contains("GitHub thread"));
        assert!(status.contains("find match"));
        assert!(status.contains("changed hunk"));
        assert!(status.contains("lines 14,810–14,890"));
    }

    #[test]
    fn unreviewed_hunk_wins_over_reviewed_when_merged() {
        let mut b = OverviewMarksBuilder::with_capacity(4, false);
        b.push_row(1, Some((HunkMarkKind::Added, true)), Some(1));
        b.push_row(1, None, Some(2));
        b.push_row(1, Some((HunkMarkKind::Deleted, false)), Some(3));
        b.push_row(1, None, Some(4));
        let marks = b.finish();

        let buckets = marks.project(1);
        let hunk = buckets.get(0).unwrap().hunk.unwrap();
        assert_eq!(hunk.kind, HunkMarkKind::Changed);
        assert!(
            !hunk.reviewed,
            "an unreviewed hunk in the same bucket must stay unreviewed"
        );
    }

    #[test]
    fn twenty_thousand_line_diff_stays_bounded_when_projected() {
        let mut b = OverviewMarksBuilder::with_capacity(20_000, false);
        for i in 0..20_000usize {
            let change = match i % 20 {
                0..=2 => Some((HunkMarkKind::Deleted, i % 40 == 0)),
                3..=5 => Some((HunkMarkKind::Added, i % 40 == 0)),
                _ => None,
            };
            b.push_row(1, change, Some((i + 1) as u32));
            if i % 250 == 0 {
                b.push_tick(i, TickKind::Comment, Some((i + 1) as u32));
            }
            if i % 300 == 0 {
                b.push_tick(i, TickKind::GitHubThread, Some((i + 1) as u32));
            }
            if i % 100 == 0 {
                b.push_tick(i, TickKind::FindMatch, Some((i + 1) as u32));
            }
        }
        let marks = b.finish();
        let buckets = marks.project(600);
        assert_eq!(buckets.len(), 600);
        assert!(buckets.hunk_runs().len() <= 600);
        assert!(buckets.tick_runs().len() <= 1800);
        // Oversized height requests are clamped to MAX_BUCKETS.
        assert_eq!(marks.project(50_000).len(), MAX_BUCKETS);
    }

    #[test]
    fn weighted_rows_scale_positions_for_wrapped_lines() {
        let mut b = OverviewMarksBuilder::with_capacity(3, true);
        // Row 0 wraps to 8 visual lines, row 1 is 1 line, row 2 is 1 line -> total 10 units.
        b.push_row(8, None, Some(1));
        b.push_row(1, Some((HunkMarkKind::Added, false)), Some(2));
        b.push_row(1, None, Some(3));
        let marks = b.finish();

        assert_eq!(marks.total_units, 10);
        assert_eq!(marks.row_for_unit(0), 0);
        assert_eq!(marks.row_for_unit(7), 0);
        assert_eq!(marks.row_for_unit(8), 1);
        assert_eq!(marks.row_for_unit(9), 2);

        let buckets = marks.project(10);
        // The hunk on row 1 lands at bucket 8, not bucket 3!
        assert!(buckets.get(3).unwrap().hunk.is_none());
        assert_eq!(
            buckets.get(8).unwrap().hunk,
            Some(BucketHunk {
                kind: HunkMarkKind::Added,
                reviewed: false
            })
        );
    }

    #[test]
    fn viewport_band_and_scroll_mapping_cover_top_middle_and_bottom() {
        let rail_h = 600.0;
        let viewport_h = 600.0;
        let max_scroll = 5400.0; // total content = 6000 -> band_h = 60

        let top = viewport_band(rail_h, 0.0, max_scroll, viewport_h).unwrap();
        assert!((top.y - 0.0).abs() < 0.01);
        assert!((top.height - 60.0).abs() < 0.01);

        let mid = viewport_band(rail_h, max_scroll * 0.5, max_scroll, viewport_h).unwrap();
        assert!((mid.y - 270.0).abs() < 0.01);

        let bot = viewport_band(rail_h, max_scroll, max_scroll, viewport_h).unwrap();
        assert!((bot.y + bot.height - rail_h).abs() < 0.01);

        // Inverse mapping: top, middle, bottom.
        assert_eq!(
            scroll_offset_for_rail_y(0.0, rail_h, max_scroll, viewport_h),
            0.0
        );
        let mid_off = scroll_offset_for_rail_y(300.0, rail_h, max_scroll, viewport_h);
        assert!((mid_off - max_scroll * 0.5).abs() < 1.0);
        assert_eq!(
            scroll_offset_for_rail_y(rail_h, rail_h, max_scroll, viewport_h),
            max_scroll
        );
    }

    #[test]
    fn step_mark_walks_forward_and_backward() {
        let mut b = OverviewMarksBuilder::with_capacity(20, false);
        for i in 0..20 {
            let change = if i == 5 {
                Some((HunkMarkKind::Added, false))
            } else {
                None
            };
            b.push_row(1, change, Some((i + 1) as u32));
        }
        b.push_tick(12, TickKind::Comment, Some(13));
        let marks = b.finish();

        let (row, msg) = marks.step_mark(0, true).unwrap();
        assert_eq!(row, 5);
        assert!(msg.contains("Added hunk"));

        let (row, msg) = marks.step_mark(5, true).unwrap();
        assert_eq!(row, 12);
        assert_eq!(msg, "Comment, line 13");

        let (row, msg) = marks.step_mark(12, false).unwrap();
        assert_eq!(row, 5);
        assert!(msg.contains("Added hunk"));
    }

    #[test]
    fn jumping_inside_a_long_hunk_band_lands_at_clicked_bucket_not_band_start() {
        let mut b = OverviewMarksBuilder::with_capacity(120, false);
        for i in 0..120 {
            b.push_row(1, Some((HunkMarkKind::Added, false)), Some((i + 1) as u32));
        }
        let marks = b.finish();
        let buckets = marks.project(30);
        let top = buckets.jump_row(0, &marks);
        let mid = buckets.jump_row(15, &marks);
        let bot = buckets.jump_row(29, &marks);
        assert!(top < mid && mid < bot, "top={top} mid={mid} bot={bot}");
        assert!(bot > 100, "expected bottom click near end, got {bot}");
    }

    #[test]
    fn changed_hunk_band_keeps_new_side_lines_without_mixing_old_lines() {
        let mut b = OverviewMarksBuilder::with_capacity(6, false);
        b.push_row(1, Some((HunkMarkKind::Deleted, false)), Some(10));
        b.push_row(1, Some((HunkMarkKind::Deleted, false)), Some(11));
        b.push_row(1, Some((HunkMarkKind::Added, false)), Some(50));
        b.push_row(1, Some((HunkMarkKind::Added, false)), Some(51));
        let marks = b.finish();
        assert_eq!(marks.hunks.len(), 1);
        assert_eq!(marks.hunks[0].kind, HunkMarkKind::Changed);
        assert_eq!(marks.hunks[0].first_line, Some(50));
        assert_eq!(marks.hunks[0].last_line, Some(51));
    }
}
