//! The bar along the top of the Changes tab: every file of the review in the order of the
//! list, each as wide as its change is large.
//!
//! [`ReviewBar`] is what the bar shows, made once per change of the list, the review or the
//! file in the pane. [`ReviewBar::parts`] lays it out in the width there is and joins files
//! that would be too small to see. The picture, a press and the text under the pointer all go
//! by those parts, so a press goes where the text says. It is one drawing, with no element
//! per file.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use glintdiff_core::store::DerivedStatus;
use rune::{
    Align, Color, Cursor, Drag, El, Key, KeyEvent, LiveRegion, LiveRev, Phase, PointerEvent, Side,
    Tx, col, el, row, text,
};
use rune_kit::Kit;

use crate::AppState;
use crate::rows::{NavInputs, NavRow, NavRows};
use crate::theme::GuiTheme;
use crate::{NavFilter, NavScope, NavViewMode};

pub const REVIEW_BAR_KEY: &str = "review-bar";
pub const REVIEW_BAR_TOOLTIP_KEY: &str = "review-bar-tooltip";
const FRAME_KEY: &str = "review-bar-frame";
const TOOLTIP_ANCHOR_KEY: &str = "review-bar-tooltip-anchor";

/// The least width of a part. Files that would be narrower are joined.
const MIN_PART: f32 = 4.0;
/// The room between two parts, and between two groups of the list.
const PART_GAP: f32 = 1.0;
const GROUP_GAP: f32 = 5.0;
/// The bar keeps this width before the controls beside it go onto another line.
const MIN_WIDTH: f32 = 160.0;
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
    group: usize,
}

/// Every file of the review in the order of the list.
#[derive(Debug, Default, PartialEq)]
pub struct ReviewBar {
    pub files: Vec<BarFile>,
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

/// Where a file is in the bar: its index in `AppState::entries` and the group it is in.
pub(crate) type BarPlace = (usize, usize);

impl ReviewBar {
    /// The files in the order of the list, also those a filter or a closed group leaves out.
    pub(crate) fn order(s: &AppState) -> Vec<BarPlace> {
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
            collapsed_buckets: &nothing_closed.0,
            collapsed_dirs: &nothing_closed.1,
            counts_settled: s.counts_settled(),
            symbols: None,
        });
        let mut group = 0;
        let mut order = Vec::with_capacity(s.entries.len());
        for (at, row) in rows.rows().iter().enumerate() {
            if matches!(row, NavRow::Bucket { .. }) {
                group += 1;
            }
            order.extend(rows.entry(at).map(|entry| (entry, group)));
        }
        order
    }

    pub(crate) fn build(s: &AppState, order: &[BarPlace]) -> Self {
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

        let mut bar = Self::default();
        for &(entry, group) in order {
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

    /// The pieces the bar is drawn in when it is `width` wide.
    pub fn parts(&self, width: f32) -> Vec<Part> {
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
    fn part_at(&self, x: f32, width: f32) -> Option<Part> {
        let mut parts = self.parts(width).into_iter().peekable();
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
    pub fn file_at(&self, x: f32, width: f32) -> Option<usize> {
        self.part_at(x, width).map(|part| self.file_of(&part))
    }
}

/// The text under the pointer, with where on the bar its part is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarHover {
    centre: f32,
    text: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BarColors {
    reviewed: Color,
    changed: Color,
    not_reviewed: Color,
    ring: Color,
    dot: Color,
}

impl BarColors {
    fn of(theme: &GuiTheme) -> Self {
        Self {
            reviewed: theme.good,
            changed: theme.warn,
            not_reviewed: theme.muted.alpha(0.5),
            ring: theme.ink,
            dot: theme.overview_comment,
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
}

impl BarUi {
    fn show(&self, bar: &Rc<ReviewBar>, version: u64, colors: BarColors) {
        let same = self.drawn_version.get() == version
            && matches!(&*self.drawn.borrow(), Some((_, drawn)) if *drawn == colors);
        if !same {
            *self.drawn.borrow_mut() = Some((bar.clone(), colors));
            self.drawn_version.set(version);
            self.rev.bump();
        }
    }
}

impl AppState {
    /// What the bar says of the file a press at `x` goes to, and the middle of its part.
    fn bar_text_at(&self, x: f32) -> Option<BarHover> {
        let width = self.changes.bar.width.get();
        let bar = self.review_bar_versioned().0;
        let part = bar.part_at(x, width)?;
        let at = bar.file_of(&part);
        let file = &bar.files[at];
        let entry = self.entries.get(file.entry)?;
        let stat = &entry.stat;
        let mut text = stat.path.clone();
        if !stat.stats_pending && !stat.is_binary {
            text.push_str(&format!("  +{} −{}", stat.additions, stat.deletions));
        }
        let hunks = self
            .focused
            .as_ref()
            .filter(|f| f.stat.path == stat.path && file.state == BarState::NotReviewed)
            .map(|f| f.hunk_progress)
            .filter(|hunks| hunks.reviewed_hunks > 0);
        text.push_str(&match (file.state, hunks) {
            (_, Some(hunks)) => format!(
                " · {} of {} hunks reviewed",
                hunks.reviewed_hunks, hunks.total_hunks
            ),
            (BarState::Reviewed, _) => " · reviewed".to_string(),
            (BarState::Changed, _) => " · changed after you reviewed it".to_string(),
            (BarState::NotReviewed, _) => " · not reviewed".to_string(),
        });
        match entry.open_comments + entry.addressed_comments {
            0 => {}
            1 => text.push_str(" · 1 comment"),
            n => text.push_str(&format!(" · {n} comments")),
        }
        if bar.next == Some(at) {
            text.push_str(" · next");
        }
        if !file.listed {
            text.push_str(" · not in the list as it is filtered");
        }
        match part.files.len() - 1 {
            0 => {}
            1 => text.push_str(" · 1 more file here"),
            n => text.push_str(&format!(" · {n} more files here")),
        }
        Some(BarHover {
            centre: ((part.x + part.width / 2.0) / width).clamp(0.0, 1.0),
            text,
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

/// The bar, for the bar of the Changes page.
pub(crate) fn render(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let (bar, version) = s.review_bar_versioned();
    let ui = &s.changes.bar;
    ui.show(&bar, version, BarColors::of(theme));
    let drawn = ui.drawn.clone();
    let canvas = el()
        .shape_with_live(&ui.rev, move |size, _scale, mut shape| {
            shape.clear();
            let drawn = drawn.borrow();
            let Some((bar, colors)) = drawn.as_ref() else {
                return shape;
            };
            for part in bar.parts(size[0]) {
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
                    colors.not_reviewed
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
                .then(|| st.review_bar_versioned().0.file_at(d.x, d.w))
                .flatten();
            match pressed {
                Some(at) => {
                    st.open_bar_file(at, tx);
                    st.changes.bar.hover = st.bar_text_at(d.x);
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
                .pin(None, Some(0.0), None, None)
                .left_frac(hover.centre)
                .w(0.0)
                .a11y_hidden()
        }));
    let mut frame = row().key(FRAME_KEY).grow(1.0).min_w(MIN_WIDTH).child(track);
    if let Some(hover) = &ui.hover {
        frame = frame.child(
            col()
                .key(REVIEW_BAR_TOOLTIP_KEY)
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.bar)
                .border(1.0, theme.border)
                .role("tooltip")
                .label(hover.text.clone())
                .child(
                    text(hover.text.clone())
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.ink),
                )
                .anchored_fit(TOOLTIP_ANCHOR_KEY, Side::Bottom, Align::Center, 6.0)
                .anchored_margin(4.0),
        );
    }
    frame
}
