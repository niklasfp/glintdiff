//! The bar along the top of the side Changed: every file of the review in the order of the
//! list, each as wide as its change is large.
//!
//! [`ReviewBar`] is what the bar shows, made once per change of the list, the review or the
//! file in the pane. It has two forms ([`BarForm`]): while the files get blocks that can be told
//! apart, a block for each; with more files, one solid band for each group of the list, in which
//! neighbours in the same state are one piece of colour. [`ReviewBar::parts`] lays it out in the
//! width there is. The picture, a press and the text under the pointer all go by those parts,
//! so a press goes where the text says. It is one drawing, with no element per file. What is not
//! reviewed has the colour of its group ([`GuiTheme::group_color`]), which the group's name has
//! beside it in the list and on the Overview; reviewed and changed since win over it.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::preview::in_place_of_counts;
use glintdiff_core::store::DerivedStatus;
use rune::{
    Align, Color, Cursor, Drag, El, Key, KeyEvent, LiveRegion, LiveRev, Phase, PointerEvent, Shape,
    Side, Tx, col, el, row, text,
};
use rune_kit::Kit;

use crate::AppState;
use crate::frame_ui::WindowTab;
use crate::rows::{NavInputs, NavRow, NavRows};
use crate::theme::GuiTheme;
use crate::{NavFilter, NavScope, NavViewMode};

pub const REVIEW_BAR_KEY: &str = "review-bar";
pub const REVIEW_BAR_TOOLTIP_KEY: &str = "review-bar-tooltip";
const FRAME_KEY: &str = "review-bar-frame";
const TOOLTIP_ANCHOR_KEY: &str = "review-bar-tooltip-anchor";
pub(crate) const TOOLTIP_PATH_KEY: &str = "review-bar-tooltip-path";

/// The width a file has to have on average for the files to be drawn as blocks, and the one
/// at which bands become blocks again. They differ, so a window that is resized around either
/// does not go back and forth.
const BLOCK_ROOM: f32 = 12.0;
const BLOCK_ROOM_AGAIN: f32 = 14.0;
/// The least width of a block. Files that would be narrower are joined.
const MIN_PART: f32 = 4.0;
/// The least width of a band, and of a piece of colour in it that says something was done.
const MIN_BAND: f32 = 8.0;
const MIN_PIECE: f32 = 2.0;
/// The room between two parts, and between two groups of the list.
const PART_GAP: f32 = 1.0;
const GROUP_GAP: f32 = 5.0;
/// The bar keeps this width before the controls beside it go onto another line.
pub(crate) const MIN_WIDTH: f32 = 160.0;
/// The room above the parts for the dots of comments.
const DOT_ROOM: f32 = 7.0;
const PART_HEIGHT: f32 = 12.0;
/// The size a file counts with while its line counts are not in.
const PENDING_WEIGHT: f32 = 6.0;

/// What the colour of a file says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarState {
    NotReviewed,
    Reviewed,
    /// It has changed since it was reviewed.
    Changed,
}

/// One file of the bar.
#[derive(Clone, Debug, PartialEq)]
pub struct BarFile {
    /// Its index in `AppState::entries`.
    pub entry: usize,
    pub weight: f32,
    pub state: BarState,
    /// How much of it is reviewed. Of a file that is not in the pane it is all or nothing.
    pub reviewed: f32,
    /// It has comments, or threads of the pull request that are not resolved.
    pub commented: bool,
    /// The list shows it: neither its filter nor a closed group leaves it out.
    pub listed: bool,
    /// Which of the list's groups it is in.
    pub group: usize,
    /// What kind of file it is, whatever the list is sorted by: its colour while it is not
    /// reviewed.
    pub kind: TriageBucket,
}

/// How the files are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarForm {
    /// A block for each file, with a gap beside it.
    Blocks,
    /// A solid band for each group of the list.
    Bands,
}

/// Every file of the review in the order of the list.
#[derive(Debug, Default, PartialEq)]
pub struct ReviewBar {
    pub files: Vec<BarFile>,
    /// The names of the groups, by [`BarFile::group`]. A list without groups has none.
    pub groups: Vec<&'static str>,
    /// The selected file, and the one that comes after it ([`AppState::next_file`]), as
    /// indexes into `files`.
    pub current: Option<usize>,
    pub next: Option<usize>,
    /// The bar in words, for a screen reader.
    pub spoken: String,
}

/// A piece of the bar: one file, or neighbours that are too small to draw apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub files: Range<usize>,
    pub x: f32,
    pub width: f32,
}

/// Neighbours of a band that are drawn as one piece.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub group: usize,
    pub x: f32,
    pub width: f32,
    pub state: BarState,
    pub kind: TriageBucket,
    /// The list shows its files.
    pub listed: bool,
}

/// Where a file is in the bar: its index in `AppState::entries` and the group it is in.
pub(crate) type BarPlace = (usize, usize);

/// The files in the order of the list, with the names of its groups.
#[derive(Debug, Default)]
pub(crate) struct BarOrder {
    pub(crate) places: Vec<BarPlace>,
    pub(crate) groups: Vec<&'static str>,
}

impl ReviewBar {
    /// The files in the order of the list, also those a filter or a closed group leaves out.
    pub(crate) fn order(s: &AppState) -> BarOrder {
        let nothing_closed = (HashSet::new(), HashSet::new());
        let rows = NavRows::build(&NavInputs {
            entries: &s.entries,
            repo_files: &[],
            view: s.view(),
            scope: NavScope::Changed,
            // The whole repository is always a tree.
            mode: match s.nav_scope {
                NavScope::AllFiles => NavViewMode::DirectoryTree,
                NavScope::Changed => s.nav_mode,
            },
            filter: NavFilter::All,
            needle: "",
            collapsed_buckets: &nothing_closed.0,
            collapsed_dirs: &nothing_closed.1,
            counts_settled: s.counts_settled(),
        });
        let mut order = BarOrder::default();
        order.places.reserve(s.entries.len());
        for (at, row) in rows.rows().enumerate() {
            if let NavRow::Bucket { bucket, .. } = row {
                order.groups.push(bucket.label());
            }
            let group = order.groups.len().saturating_sub(1);
            order
                .places
                .extend(rows.entry(at).map(|entry| (entry, group)));
        }
        order
    }

    pub(crate) fn build(s: &AppState, order: &BarOrder) -> Self {
        let list = s.nav_rows();
        let listed: HashSet<usize> = (0..list.len()).filter_map(|row| list.entry(row)).collect();
        let threads: HashSet<&str> = s
            .pr_threads()
            .iter()
            .filter(|thread| !thread.is_resolved)
            .map(|thread| thread.path.as_str())
            .collect();
        let selected = s.selected_path.as_deref();
        let next = s.next_file();

        let mut bar = Self {
            groups: order.groups.clone(),
            ..Self::default()
        };
        for &(entry, group) in &order.places {
            let Some(file) = s.entries.get(entry) else {
                continue;
            };
            let path = file.stat.path.as_str();
            let state = match file.status {
                // Not what never was on screen: it is drawn half done.
                _ if file.shown_reviewed => BarState::NotReviewed,
                DerivedStatus::Reviewed => BarState::Reviewed,
                DerivedStatus::Stale => BarState::Changed,
                _ => BarState::NotReviewed,
            };
            let in_pane = s.focused.as_ref().filter(|f| f.stat.path == path);
            let hunks = in_pane.map(|f| f.hunk_progress);
            let reviewed = match (state, hunks) {
                (BarState::Reviewed, _) => 1.0,
                _ if file.shown_reviewed => 0.5,
                (BarState::NotReviewed, Some(hunks)) if hunks.total_hunks > 0 => {
                    hunks.reviewed_hunks as f32 / hunks.total_hunks as f32
                }
                _ => 0.0,
            };
            if selected == Some(path) {
                bar.current = Some(bar.files.len());
            }
            if next.as_ref().is_some_and(|next| next.path == path) {
                bar.next = Some(bar.files.len());
            }
            bar.files.push(BarFile {
                entry,
                weight: if file.stat.stats_pending {
                    PENDING_WEIGHT
                } else {
                    ((file.stat.additions + file.stat.deletions + 4) as f32).sqrt()
                },
                state,
                reviewed,
                commented: file.open_comments + file.addressed_comments > 0
                    || threads.contains(path),
                listed: listed.contains(&entry),
                group,
                kind: file.base_bucket,
            });
        }
        bar.spoken = bar.in_words(s);
        bar
    }

    fn in_words(&self, s: &AppState) -> String {
        let count = |state| self.files.iter().filter(|f| f.state == state).count();
        let mut words = match self.files.len() {
            1 => "1 file".to_string(),
            n => format!("{n} files"),
        };
        words.push_str(&format!(
            ": {} reviewed, {} changed after you reviewed them, {} not reviewed.",
            count(BarState::Reviewed),
            count(BarState::Changed),
            count(BarState::NotReviewed)
        ));
        let half = |f: &&BarFile| s.entries.get(f.entry).is_some_and(|e| e.shown_reviewed);
        match self.files.iter().filter(half).count() {
            0 => {}
            1 => words.push_str(" 1 of those is reviewed as far as it is shown."),
            n => words.push_str(&format!(
                " {n} of those are reviewed as far as they are shown."
            )),
        }
        match self.files.iter().filter(|f| f.commented).count() {
            0 => {}
            1 => words.push_str(" 1 has comments."),
            n => words.push_str(&format!(" {n} have comments.")),
        }
        for (what, file) in [("This one", self.current), ("Next", self.next)] {
            if let Some(entry) = file.and_then(|at| s.entries.get(self.files[at].entry)) {
                words.push_str(&format!(" {what}: {}.", entry.stat.path));
            }
        }
        words
    }

    /// How the files are drawn in a bar `width` wide that was drawn as `was` until now.
    pub fn form(&self, width: f32, was: Option<BarForm>) -> BarForm {
        let least = match was {
            Some(BarForm::Bands) => BLOCK_ROOM_AGAIN,
            _ => BLOCK_ROOM,
        };
        if width >= least * self.files.len() as f32 {
            BarForm::Blocks
        } else {
            BarForm::Bands
        }
    }

    /// Where every file is in a bar `width` wide.
    pub fn parts(&self, width: f32, form: BarForm) -> Vec<Part> {
        match form {
            BarForm::Blocks => self.blocks(width),
            BarForm::Bands => self.places_in_bands(width),
        }
    }

    /// Every file at its own place in the band of its group, side by side without a gap.
    fn places_in_bands(&self, width: f32) -> Vec<Part> {
        let mut bands: Vec<(Range<usize>, f32)> = Vec::new();
        for (at, file) in self.files.iter().enumerate() {
            match bands.last_mut() {
                Some((files, weight)) if self.files[files.start].group == file.group => {
                    files.end = at + 1;
                    *weight += file.weight;
                }
                _ => bands.push((at..at + 1, file.weight)),
            }
        }
        let gaps = GROUP_GAP * bands.len().saturating_sub(1) as f32;
        let room = (width - gaps).max(0.0);
        // A small group has a band that can be seen; the others share what is left.
        let least = MIN_BAND.min(room / bands.len().max(1) as f32);
        let mut small = vec![false; bands.len()];
        let per_weight = loop {
            let few = small.iter().filter(|small| **small).count();
            let weight: f32 = bands
                .iter()
                .zip(&small)
                .filter(|(_, small)| !**small)
                .map(|((_, weight), _)| weight)
                .sum();
            let per_weight = (room - least * few as f32) / weight.max(f32::EPSILON);
            let narrow =
                (0..bands.len()).find(|&at| !small[at] && bands[at].1 * per_weight < least);
            match narrow {
                Some(at) => small[at] = true,
                None => break per_weight,
            }
        };
        let mut parts = Vec::with_capacity(self.files.len());
        let mut left = 0.0;
        for ((files, weight), small) in bands.into_iter().zip(small) {
            let band = if small { least } else { weight * per_weight };
            let mut before = 0.0;
            for at in files {
                let x = left + band * before / weight;
                before += self.files[at].weight;
                parts.push(Part {
                    files: at..at + 1,
                    x,
                    width: left + band * before / weight - x,
                });
            }
            left += band + GROUP_GAP;
        }
        parts
    }

    /// The bands as they are drawn, with neighbours in the same state as one piece. A piece
    /// that says something was done to a file is wide enough to be seen, and comes after what
    /// it lies on.
    pub fn pieces(&self, width: f32) -> Vec<Piece> {
        let mut pieces: Vec<Piece> = Vec::new();
        let mut add = |piece: Piece| match pieces.last_mut() {
            Some(last)
                if (last.group, last.state, last.listed)
                    == (piece.group, piece.state, piece.listed)
                    && (last.kind == piece.kind || last.state != BarState::NotReviewed) =>
            {
                last.width = piece.x + piece.width - last.x;
            }
            _ if piece.width > 0.0 => pieces.push(piece),
            _ => {}
        };
        for part in self.places_in_bands(width) {
            let file = &self.files[part.files.start];
            let done = part.width * file.reviewed;
            let piece = |x: f32, width: f32, state| Piece {
                group: file.group,
                x,
                width,
                state,
                kind: file.kind,
                listed: file.listed,
            };
            if done > 0.0 {
                add(piece(part.x, done, BarState::Reviewed));
            }
            let rest = match file.state {
                BarState::Changed => BarState::Changed,
                _ => BarState::NotReviewed,
            };
            add(piece(part.x + done, part.width - done, rest));
        }
        for piece in &mut pieces {
            if piece.state != BarState::NotReviewed && piece.width < MIN_PIECE {
                piece.x = (piece.x + (piece.width - MIN_PIECE) / 2.0)
                    .clamp(0.0, (width - MIN_PIECE).max(0.0));
                piece.width = MIN_PIECE;
            }
        }
        pieces.sort_by_key(|piece| piece.state as u8);
        pieces
    }

    /// The blocks the files are drawn as when the bar is `width` wide.
    fn blocks(&self, width: f32) -> Vec<Part> {
        let total: f32 = self.files.iter().map(|file| file.weight).sum();
        if total <= 0.0 || width <= 0.0 {
            return Vec::new();
        }
        let enough = MIN_PART * total / width;
        let weight = |files: &Range<usize>| -> f32 {
            self.files[files.clone()].iter().map(|f| f.weight).sum()
        };
        let group = |file: usize| self.files[file].group;
        // The pieces with what they weigh.
        let mut pieces: Vec<(Range<usize>, f32)> = Vec::new();
        let (mut start, mut gathered) = (0, 0.0);
        for at in 0..self.files.len() {
            gathered += self.files[at].weight;
            let group_ends = self.files.get(at + 1).is_none_or(|f| f.group != group(at));
            if gathered >= enough {
                pieces.push((start..at + 1, gathered));
                (start, gathered) = (at + 1, 0.0);
            } else if group_ends
                && let Some((last, weight)) = pieces.last_mut()
                && (group(last.start) == group(at) || at + 1 == self.files.len())
            {
                // What is left over at the end of a group goes with the piece before it.
                last.end = at + 1;
                *weight += gathered;
                (start, gathered) = (at + 1, 0.0);
            }
        }
        if start < self.files.len() {
            let rest = start..self.files.len();
            let gathered = weight(&rest);
            pieces.push((rest, gathered));
        }
        let gap_after = |piece: usize| match (pieces.get(piece), pieces.get(piece + 1)) {
            (Some((a, _)), Some((b, _))) if group(a.end - 1) != group(b.start) => GROUP_GAP,
            (_, Some(_)) => PART_GAP,
            _ => 0.0,
        };
        let gaps: f32 = (0..pieces.len()).map(gap_after).sum();
        let per_weight = (width - gaps).max(0.0) / total;
        let mut x = 0.0;
        pieces
            .iter()
            .enumerate()
            .map(|(at, (files, weight))| {
                let part = Part {
                    files: files.clone(),
                    x,
                    width: weight * per_weight,
                };
                x += part.width + gap_after(at);
                part
            })
            .collect()
    }

    /// The part at `x`, or the nearest one.
    fn part_at(&self, x: f32, width: f32, form: BarForm) -> Option<Part> {
        let mut parts = self.parts(width, form).into_iter().peekable();
        while let Some(part) = parts.next() {
            let end = part.x + part.width;
            match parts.peek() {
                Some(after) if x >= (end + after.x) / 2.0 => {}
                _ => return Some(part),
            }
        }
        None
    }

    /// The file a press on `part` goes to. Of joined files it is the one the review goes on
    /// with, then the first that is not reviewed, and never the one that is open already
    /// while there is another.
    pub fn file_of(&self, part: &Part) -> usize {
        let others = || part.files.clone().filter(|&at| Some(at) != self.current);
        self.next
            .filter(|next| part.files.contains(next))
            .or_else(|| others().find(|&at| self.files[at].state != BarState::Reviewed))
            .or_else(|| others().next())
            .unwrap_or(part.files.start)
    }

    /// The file a press at `x` of a bar `width` wide goes to.
    pub fn file_at(&self, x: f32, width: f32, form: BarForm) -> Option<usize> {
        self.part_at(x, width, form).map(|part| self.file_of(&part))
    }
}

/// The text under the pointer, with where on the bar its part is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarHover {
    centre: f32,
    group: Option<&'static str>,
    path: String,
    /// What there is to know of the file: its lines, how far it is, comments.
    facts: String,
}

impl BarHover {
    fn text(&self) -> String {
        let group = self.group.map(|group| format!("{group} · "));
        format!(
            "{}{} · {}",
            group.unwrap_or_default(),
            self.path,
            self.facts
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BarColors {
    reviewed: Color,
    changed: Color,
    /// Of what is not reviewed, by [`TriageBucket`].
    groups: [Color; 6],
    ring: Color,
    dot: Color,
    /// What the bar is drawn on.
    ground: Color,
}

impl BarColors {
    pub(crate) fn of_theme(theme: &GuiTheme) -> Self {
        Self {
            reviewed: theme.good,
            changed: theme.warn,
            groups: TriageBucket::ALL.map(|group| theme.group_color(group)),
            ring: theme.ink,
            dot: theme.overview_comment,
            ground: theme.bar,
        }
    }

    pub(crate) fn of(&self, state: BarState, kind: TriageBucket) -> Color {
        match state {
            BarState::Reviewed => self.reviewed,
            BarState::Changed => self.changed,
            BarState::NotReviewed => self.groups[kind as usize],
        }
    }
}

/// The bar as it was last drawn, with its colours.
type Drawn = Option<(Rc<ReviewBar>, BarColors)>;

/// The bar as the window holds it.
#[derive(Default)]
pub struct BarUi {
    pub(crate) hover: Option<BarHover>,
    /// What the drawing reads, and the count that says it is something else now.
    drawn: Rc<RefCell<Drawn>>,
    drawn_version: Cell<u64>,
    rev: LiveRev,
    width: Cell<f32>,
    /// The form it has on screen.
    form: Rc<Cell<Option<BarForm>>>,
}

impl BarUi {
    fn show(&self, bar: &Rc<ReviewBar>, version: u64, colors: BarColors) {
        let same = self.drawn_version.get() == version
            && matches!(&*self.drawn.borrow(), Some((_, drawn)) if *drawn == colors);
        if !same {
            // Another review starts with the form its own files ask for.
            let files = |bar: &ReviewBar| bar.files.len();
            if self.drawn.borrow().as_ref().map(|(was, _)| files(was)) != Some(files(bar)) {
                self.form.set(None);
            }
            *self.drawn.borrow_mut() = Some((bar.clone(), colors));
            self.drawn_version.set(version);
            self.rev.bump();
        }
    }

    /// The text under the pointer goes, as a tooltip does, until the pointer moves again.
    pub(crate) fn quiet(&mut self) {
        self.hover = None;
    }

    /// The form of `bar` in the width it has on screen.
    pub(crate) fn form(&self, bar: &ReviewBar) -> BarForm {
        bar.form(self.width.get(), self.form.get())
    }
}

impl AppState {
    /// The bar has other files or other states than the ones its text was made from.
    pub(crate) fn quiet_changed_bar(&mut self) -> bool {
        let bar = &self.changes.bar;
        let old = bar.hover.is_some()
            && bar.drawn.borrow().is_some()
            && bar.drawn_version.get() != self.review_bar_versioned().1;
        if old {
            self.changes.bar.quiet();
        }
        old
    }

    /// The pointer on the last file of the bar, for a scene.
    pub(crate) fn point_at_end_of_bar(&mut self) {
        // Where a part is as a share of the bar is much the same at every width.
        self.changes.bar.width.set(600.0);
        self.changes.bar.hover = self.bar_text_at(599.0);
    }

    /// What the bar says of the file a press at `x` goes to, and the middle of its part.
    fn bar_text_at(&self, x: f32) -> Option<BarHover> {
        let width = self.changes.bar.width.get();
        let bar = self.review_bar_versioned().0;
        let part = bar.part_at(x, width, self.changes.bar.form(&bar))?;
        let at = bar.file_of(&part);
        let file = &bar.files[at];
        let entry = self.entries.get(file.entry)?;
        let stat = &entry.stat;
        let mut facts = Vec::new();
        if let Some(said) = in_place_of_counts(stat) {
            facts.push(said);
        } else if !stat.stats_pending && !stat.is_submodule() {
            facts.push(format!("+{} −{}", stat.additions, stat.deletions));
        }
        facts.extend(stat.submodule.as_ref().map(|pointer| pointer.compact()));
        let hunks = self
            .focused
            .as_ref()
            .filter(|f| f.stat.path == stat.path && file.state == BarState::NotReviewed)
            .map(|f| f.hunk_progress)
            .filter(|hunks| hunks.reviewed_hunks > 0);
        facts.push(match (file.state, hunks) {
            (_, Some(hunks)) => format!(
                "{} of {} hunks reviewed",
                hunks.reviewed_hunks, hunks.total_hunks
            ),
            (BarState::Reviewed, _) => "reviewed".to_string(),
            (BarState::Changed, _) => "changed after you reviewed it".to_string(),
            (BarState::NotReviewed, _) => "not reviewed".to_string(),
        });
        match entry.open_comments + entry.addressed_comments {
            0 => {}
            1 => facts.push("1 comment".to_string()),
            n => facts.push(format!("{n} comments")),
        }
        if bar.next == Some(at) {
            facts.push("next".to_string());
        }
        if !file.listed {
            facts.push("not in the list as it is filtered".to_string());
        }
        match part.files.len() - 1 {
            0 => {}
            1 => facts.push("1 more file here".to_string()),
            n => facts.push(format!("{n} more files here")),
        }
        Some(BarHover {
            centre: ((part.x + part.width / 2.0) / width).clamp(0.0, 1.0),
            group: bar.groups.get(file.group).copied(),
            path: stat.path.clone(),
            facts: facts.join(" · "),
        })
    }

    fn open_bar_file(&mut self, at: usize, tx: &mut Tx) {
        let bar = self.review_bar_versioned().0;
        let path = bar
            .files
            .get(at)
            .and_then(|file| self.entries.get(file.entry))
            .map(|entry| entry.stat.path.clone());
        if let Some(path) = path {
            self.open_changed_file(&path, tx);
        }
    }
}

fn bar_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if e.mods.ctrl || e.mods.cmd || e.mods.alt {
        return false;
    }
    let bar = s.review_bar_versioned().0;
    let last = bar.files.len().saturating_sub(1);
    let to = match (&e.key, bar.current) {
        (Key::Right, Some(at)) => (at + 1).min(last),
        (Key::Left, Some(at)) => at.saturating_sub(1),
        (Key::Right | Key::Left | Key::Home, _) => 0,
        (Key::End, _) => last,
        _ => return false,
    };
    s.open_bar_file(to, tx);
    if let Some(path) = &s.selected_path {
        tx.announce(path.clone(), LiveRegion::Polite);
    }
    true
}

/// The kind whose colour a block of `files` has: of joined ones that of the largest file that
/// is not reviewed.
pub(crate) fn kind_of(files: &[BarFile]) -> TriageBucket {
    let left = files.iter().filter(|f| f.state == BarState::NotReviewed);
    let largest = left.max_by(|a, b| a.weight.total_cmp(&b.weight));
    largest
        .or(files.first())
        .map_or(TriageBucket::Source, |file| file.kind)
}

/// The bands of `bar`, the mark of the file in the pane and the dots of comments.
fn draw_bands(
    bar: &ReviewBar,
    colors: &BarColors,
    width: f32,
    scale: f32,
    mut shape: Shape,
) -> Shape {
    const ROUND: f32 = 3.0;
    let fade = |color: Color, listed: bool| match listed {
        true => color,
        false => color.alpha(color.a * 0.35),
    };
    // On whole pixels: two pieces that meet inside one would leave a line between them.
    let snap = |x: f32| (x * scale).round() / scale;
    let parts = bar.parts(width, BarForm::Bands);
    let mut ends: Vec<[f32; 2]> = Vec::new();
    let mut group = None;
    for (part, file) in parts.iter().zip(&bar.files) {
        let end = part.x + part.width;
        match ends.last_mut() {
            Some(band) if group == Some(file.group) => band[1] = end,
            _ => ends.push([part.x, end]),
        }
        group = Some(file.group);
    }
    for piece in bar.pieces(width) {
        let (left, right) = (snap(piece.x), snap(piece.x + piece.width));
        // Round where a band starts and ends.
        let at_end = |side: usize, x: f32| ends.iter().any(|band| (band[side] - x).abs() < 0.5);
        let l = if at_end(0, piece.x) { ROUND } else { 0.0 };
        let r = if at_end(1, piece.x + piece.width) {
            ROUND
        } else {
            0.0
        };
        shape = shape.rounded_rect_corners(
            [left, DOT_ROOM, right - left, PART_HEIGHT],
            [l, r, r, l],
            fade(colors.of(piece.state, piece.kind), piece.listed),
        );
    }
    let mut last_dot = f32::NEG_INFINITY;
    for (part, file) in parts.iter().zip(&bar.files) {
        let left = (part.x + part.width / 2.0 - 2.0).clamp(0.0, (width - 4.0).max(0.0));
        if file.commented && left >= last_dot + 5.0 {
            shape = shape.rounded_rect([left, 1.0, 4.0, 4.0], 2.0, fade(colors.dot, file.listed));
            last_dot = left;
        }
    }
    // The file in the pane: a mark across the band, as wide as the file and never too thin to
    // find, with the ground around it so that it stands out on every colour.
    if let Some(part) = bar.current.and_then(|at| parts.get(at)) {
        let mark = part.width.max(4.0);
        let left = (part.x + (part.width - mark) / 2.0).clamp(1.5, (width - mark - 1.5).max(1.5));
        let (left, top, tall) = (snap(left), DOT_ROOM - 1.0, PART_HEIGHT + 4.0);
        shape = shape
            .rounded_rect(
                [left - 1.5, top - 1.5, mark + 3.0, tall + 3.0],
                3.0,
                colors.ground,
            )
            .rounded_rect([left, top, mark, tall], 2.0, colors.ring);
    }
    shape
}

/// The bar, for the bar of the side Changed.
pub(crate) fn render(s: &AppState, theme: &GuiTheme) -> El {
    let (bar, version) = s.review_bar_versioned();
    let ui = &s.changes.bar;
    ui.show(&bar, version, BarColors::of_theme(theme));
    let drawn = ui.drawn.clone();
    let shown_as = ui.form.clone();
    let canvas = el()
        .shape_with_live(&ui.rev, move |size, scale, mut shape| {
            shape.clear();
            let drawn = drawn.borrow();
            let Some((bar, colors)) = drawn.as_ref() else {
                return shape;
            };
            let form = bar.form(size[0], shown_as.get());
            shown_as.set(Some(form));
            if form == BarForm::Bands {
                return draw_bands(bar, colors, size[0], scale, shape);
            }
            for part in bar.parts(size[0], form) {
                let files = &bar.files[part.files.clone()];
                let fade = |color: Color| {
                    if files.iter().any(|f| f.listed) {
                        color
                    } else {
                        color.alpha(0.35)
                    }
                };
                let (x, w) = (part.x, part.width);
                let changed = files.iter().any(|f| f.state == BarState::Changed);
                let whole: f32 = files.iter().map(|f| f.weight).sum();
                let reviewed: f32 = files.iter().map(|f| f.weight * f.reviewed).sum();
                let radius = (w / 3.0).min(2.0);
                let ground = if changed {
                    colors.changed
                } else {
                    colors.of(BarState::NotReviewed, kind_of(files))
                };
                let share = reviewed / whole.max(f32::EPSILON);
                if share < 1.0 {
                    shape = shape.rounded_rect([x, DOT_ROOM, w, PART_HEIGHT], radius, fade(ground));
                }
                if share > 0.0 {
                    shape = shape.rounded_rect(
                        [x, DOT_ROOM, w * share, PART_HEIGHT],
                        radius,
                        fade(colors.reviewed),
                    );
                }
                if bar.current.is_some_and(|at| part.files.contains(&at)) {
                    // A line under the part, as wide as the part and never thinner than 6.
                    let line = w.max(6.0);
                    let left = (x + (w - line) / 2.0).clamp(0.0, (size[0] - line).max(0.0));
                    shape = shape.rounded_rect(
                        [left, DOT_ROOM + PART_HEIGHT + 2.0, line, 2.0],
                        1.0,
                        colors.ring,
                    );
                }
                if files.iter().any(|f| f.commented) {
                    let left = (x + w / 2.0 - 2.0).clamp(0.0, (size[0] - 4.0).max(0.0));
                    shape = shape.rounded_rect([left, 1.0, 4.0, 4.0], 2.0, fade(colors.dot));
                }
            }
            shape
        })
        .key("review-bar-canvas")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden();

    let track = el()
        .key(REVIEW_BAR_KEY)
        .w_full()
        .h(DOT_ROOM + PART_HEIGHT + 4.0)
        .cursor(Cursor::Pointer)
        .role("slider")
        .label("Files of the review")
        .description(bar.spoken.clone())
        .focusable(true)
        .keyboard_focus_only()
        .on_layout_tx(|st: &mut AppState, rect, tx: &mut Tx| {
            st.changes.bar.width.set(rect[2]);
            tx.live_only();
        })
        .on_drag(|st: &mut AppState, d: &mut Drag, tx: &mut Tx| {
            st.changes.bar.width.set(d.w);
            let pressed = matches!(d.phase, Phase::Down)
                .then(|| {
                    let bar = st.review_bar_versioned().0;
                    bar.file_at(d.x, d.w, st.changes.bar.form(&bar))
                })
                .flatten();
            match pressed {
                Some(at) => {
                    st.open_bar_file(at, tx);
                    st.changes.bar.quiet();
                }
                None => tx.live_only(),
            }
        })
        .on_pointer_move_local(|st: &mut AppState, p: PointerEvent, tx: &mut Tx| {
            let hover = st.bar_text_at(p.x);
            if st.changes.bar.hover == hover {
                tx.live_only();
            } else {
                st.changes.bar.hover = hover;
            }
        })
        .on_hover_change(|st: &mut AppState, inside: bool, tx: &mut Tx| {
            if inside || st.changes.bar.hover.take().is_none() {
                tx.live_only();
            }
        })
        .on_key(bar_key)
        .child(canvas)
        .children(ui.hover.as_ref().map(|hover| {
            el().key(TOOLTIP_ANCHOR_KEY)
                .pin(None, Some(0.0), None, Some(0.0))
                .left_frac(hover.centre)
                .w(0.0)
                .a11y_hidden()
        }));
    row().key(FRAME_KEY).grow(1.0).min_w(MIN_WIDTH).child(track)
}

/// The text of the part under the pointer, just below the bar. It is a layer of the window and
/// not of the bar, so that nothing beside or below the bar is drawn over it or cuts it off, and
/// it takes no pointer. Where a path is too long for the window its first folders give way.
pub(crate) fn mount_tooltip(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if s.tab() != WindowTab::Changes || s.covers_review() || s.dialog_open() {
        return;
    }
    let Some(hover) = &s.changes.bar.hover else {
        return;
    };
    let name = |name: String| text(name).font(theme.small(kit)).color(theme.ink);
    overlays.push(
        col()
            .key(REVIEW_BAR_TOOLTIP_KEY)
            .px(8.0)
            .py(5.0)
            .gap(2.0)
            .radius(5.0)
            .fill(theme.bar)
            .border(1.0, theme.border)
            .shadow(2.0, 8.0, theme.scrim)
            .role("tooltip")
            .label(hover.text())
            .child(
                row()
                    .min_w(0.0)
                    .children(hover.group.map(|group| name(format!("{group} · "))))
                    .child(
                        name(hover.path.clone())
                            .key(TOOLTIP_PATH_KEY)
                            .truncate_head()
                            .shrink()
                            .min_w(0.0),
                    ),
            )
            .child(
                text(hover.facts.clone())
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            )
            .anchored_fit(TOOLTIP_ANCHOR_KEY, Side::Bottom, Align::Center, 6.0),
    );
}
