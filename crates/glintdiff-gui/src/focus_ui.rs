//! Keyboard focus of the three panes (file navigator, main pane, side panel) and the keys
//! that go to the pane that has it.
//!
//! Which pane has the keyboard is state (`AppState::focus`, the pane model of
//! `glintdiff_core::focus` shared with the TUI), so keys are routed by it also while Rune
//! has nothing focused: at startup, or after a dialog closed. Rune's own focus follows it:
//! each pane is a focus region ([`pane_region`]), so a click anywhere in a pane gives it the
//! keyboard, the focused pane has an accessible name, and `Tab` reaches [`crate::handle_key`]
//! before Rune would move between controls with it.
//!
//! The cursor of the main pane is a line, never a row: `AppState::active_diff_cursor` holds
//! the side and the number of the line, and the row that shows it is looked up in the row
//! model each time. It rests on lines only. Whatever else the rows hold (hunk headers, gaps,
//! comments) is stepped over, so a kind of row added later needs nothing here.

use std::cell::Cell;
use std::rc::Rc;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::FlatTreeRow;
use glintdiff_core::store::{DerivedStatus, DiffSide, ReviewStatus};
use rune::{El, Key, KeyEvent, ScrollPos, Tx};

use crate::assistant_panel_ui::conversation_key;
use crate::frame_ui::WindowTab;
use crate::rows::{NavRow, NavRows};
use crate::symbols_ui::SYMBOL_LIST_KEY;
use crate::theme::GuiTheme;
use crate::{AppState, InspectorTab, MainViewMode};

/// The file navigator's element.
pub const NAV_PANE_KEY: &str = "file-navigator";
/// The main pane's element while it shows a file.
pub const MAIN_PANE_KEY: &str = "diff-pane";
/// The main pane's element while it shows no file.
pub const MAIN_PANE_EMPTY_KEY: &str = "diff-pane-empty";
/// The Overview, which is the main pane of its tab, and its scroll view.
pub const OVERVIEW_PANE_KEY: &str = "overview-pane";
pub const OVERVIEW_SCROLL_KEY: &str = "overview-scroll";
/// The side panel's element.
pub const SIDE_PANEL_KEY: &str = "inspector-drawer";
/// The scroll viewport of the file navigator.
pub const NAV_SCROLL_KEY: &str = "nav-scroll";
/// The scroll viewport of the side panel's tabs.
pub const SIDE_PANEL_SCROLL_KEY: &str = "inspector-scroll";

/// What a key or button for a hunk says while the pane shows none.
pub(crate) const HUNKS_IN_DIFF_VIEW: &str = "Hunks are marked in the Diff view.";
/// Width of the ring around the pane that has the keyboard.
const FOCUS_RING_WIDTH: f32 = 2.0;
/// What a line of text is taken to be tall where a panel is scrolled by lines.
const SCROLL_LINE: f32 = 40.0;
/// Rows a page is taken to hold before a list has reported what is in view.
const PAGE_BEFORE_LAYOUT: usize = 20;
/// How far below the top of the pane `n` / `p` put the header of the hunk they go to.
const HUNK_TOP_OFFSET: f32 = 36.0;
/// Lines of a hunk that have to be in view for `n` / `p` to leave the pane where it is.
const HUNK_LINES_IN_VIEW: usize = 4;

/// A row of the file navigator that is not a file, for the navigator's cursor to rest on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavHeading {
    /// The heading of a triage group.
    Bucket(TriageBucket),
    /// A folder of the directory tree, by its path.
    Dir(String),
    /// A changed symbol under the selected file.
    Symbol(usize),
}

/// A step of the cursor of the pane that has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Down,
    Up,
    Left,
    Right,
    Top,
    Bottom,
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
    Activate,
}

impl Move {
    /// The step a key asks for, as in the TUI's key map: `j` / `k` and the arrows, `h` / `l`,
    /// `G`, `Home` / `End`, `Ctrl-d` / `Ctrl-u`, the page keys, `Enter` and `Space`. (`gg` is
    /// a chord and is read where chords are.)
    pub fn from_event(e: &KeyEvent) -> Option<Self> {
        if e.mods.alt || e.mods.cmd {
            return None;
        }
        if e.mods.ctrl {
            let letter = match &e.key {
                Key::Command(c) => Some(c.to_ascii_lowercase()),
                Key::Text(t) => t.chars().next().map(|c| c.to_ascii_lowercase()),
                _ => None,
            };
            return match letter {
                Some('d') => Some(Self::HalfPageDown),
                Some('u') => Some(Self::HalfPageUp),
                _ => None,
            };
        }
        Some(match &e.key {
            Key::Down => Self::Down,
            Key::Up => Self::Up,
            Key::Left => Self::Left,
            Key::Right => Self::Right,
            Key::Home => Self::Top,
            Key::End => Self::Bottom,
            Key::PageDown => Self::PageDown,
            Key::PageUp => Self::PageUp,
            Key::Enter => Self::Activate,
            Key::Text(t) => match t.as_str() {
                "j" => Self::Down,
                "k" => Self::Up,
                "h" => Self::Left,
                "l" => Self::Right,
                "G" => Self::Bottom,
                " " => Self::Activate,
                _ => return None,
            },
            _ => return None,
        })
    }

    /// How many rows the step moves a cursor, down for a positive number, when a page holds
    /// `page` rows. `None` for a step that is not a number of rows.
    pub(crate) fn rows(self, page: usize) -> Option<isize> {
        let page = page.max(1) as isize;
        let half = (page / 2).max(1);
        Some(match self {
            Self::Down => 1,
            Self::Up => -1,
            Self::HalfPageDown => half,
            Self::HalfPageUp => -half,
            Self::PageDown => page,
            Self::PageUp => -page,
            _ => return None,
        })
    }

    /// Where the step puts a cursor that is at `at` of `count` rows, for a list on Home. `None`
    /// for a step that moves to no row, or when there are none.
    pub(crate) fn within(self, at: usize, count: usize) -> Option<usize> {
        const PAGE: usize = 10;
        let last = count.checked_sub(1)?;
        Some(match self {
            Self::Top => 0,
            Self::Bottom => last,
            step => at
                .min(last)
                .saturating_add_signed(step.rows(PAGE)?)
                .min(last),
        })
    }
}

/// Whether the pane that has the keyboard is marked. Every way the mark could be shown less
/// often (only after a key was used, not at all) is a change to this function.
fn focus_mark_shows(s: &AppState, pane: FocusPane) -> bool {
    s.focused_pane() == pane
}

/// Makes `el`, the root of a pane, the focus region of `pane`: a click anywhere in it gives
/// it the keyboard, assistive technology hears `label` for it, and its keys are the window's
/// ([`crate::handle_key`]) before Rune moves the focus with them. The pane that has the
/// keyboard is drawn with a ring in the theme's focus colour, which takes no room.
pub fn pane_region(
    el: El,
    pane: FocusPane,
    label: &'static str,
    s: &AppState,
    theme: &GuiTheme,
) -> El {
    let el = el
        .role("group")
        .label(label)
        .focusable(true)
        // The ring below is drawn from the state, also while Rune has nothing focused.
        .no_focus_ring()
        .on_key(crate::handle_key)
        .on_focus_within_change(move |st: &mut AppState, within, _tx: &mut Tx| {
            if within {
                st.focus = pane;
            }
        });
    if focus_mark_shows(s, pane) {
        // The ring is a child laid over the pane, last, so it is drawn above what the pane
        // holds: as the pane's own border it would be drawn under its children, and a header
        // or a row with a fill of its own would hide an edge of it.
        el.child(
            rune::el()
                .key(PANE_RING_KEY)
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .border(FOCUS_RING_WIDTH, theme.border_focus),
        )
    } else {
        el
    }
}

/// The key of the ring drawn over the pane that has the keyboard.
pub const PANE_RING_KEY: &str = "pane-focus-ring";

/// A scroll viewport of the side panel that reports where it is scrolled to, so the keyboard
/// can scroll it by lines.
pub fn track_side_panel_scroll(viewport: El, s: &AppState) -> El {
    let into = s.side_panel_scroll.clone();
    viewport.on_scroll_offset(move |pos| into.set(pos))
}

/// Scrolls the viewport keyed `key`, which was last reported at `pos`, as `step` asks.
pub(crate) fn scroll_viewport(tx: &mut Tx, key: &'static str, pos: ScrollPos, step: Move) {
    let by = |delta: f32| (pos.offset[1] + delta).clamp(0.0, pos.max[1].max(0.0));
    let half = (pos.viewport[1] * 0.5).max(SCROLL_LINE);
    match step {
        Move::Down => tx.scroll_to_y(key, by(SCROLL_LINE)),
        Move::Up => tx.scroll_to_y(key, by(-SCROLL_LINE)),
        Move::HalfPageDown => tx.scroll_to_y(key, by(half)),
        Move::HalfPageUp => tx.scroll_to_y(key, by(-half)),
        Move::PageDown => tx.scroll_page(key, 1),
        Move::PageUp => tx.scroll_page(key, -1),
        Move::Top => tx.scroll_to_y(key, 0.0),
        Move::Bottom => tx.scroll_to_bottom_instant(key),
        Move::Left | Move::Right | Move::Activate => {}
    }
}

/// Where the scroll viewport of the side panel was last reported.
pub(crate) type TrackedScroll = Rc<Cell<ScrollPos>>;

impl AppState {
    // ----- Which pane has the keyboard ----------------------------------------------------

    /// The pane that has the keyboard. A pane that is hidden cannot have it: the main pane
    /// has it then.
    pub fn focused_pane(&self) -> FocusPane {
        let shown = self.panes();
        self.focus
            .or_shown(shown.list.is_some(), shown.panel.is_some())
    }

    /// Takes the keyboard away from a pane that was hidden, for good: it does not get it
    /// back by being shown again.
    pub(crate) fn settle_focus(&mut self) {
        self.focus = self.focused_pane();
    }

    /// The key of the element that is `pane` now.
    pub(crate) fn pane_element_key(&self, pane: FocusPane) -> &'static str {
        match pane {
            FocusPane::Files => NAV_PANE_KEY,
            FocusPane::Diff => match self.tab() {
                WindowTab::Overview => OVERVIEW_PANE_KEY,
                WindowTab::History if self.history.inspector.is_none() => MAIN_PANE_EMPTY_KEY,
                WindowTab::Changes | WindowTab::Code if self.main_pane_is_empty() => {
                    MAIN_PANE_EMPTY_KEY
                }
                _ => MAIN_PANE_KEY,
            },
            // The list of the AST Symbols tab owns its keyboard.
            FocusPane::Inspector if self.panel_tab() == Some(InspectorTab::AstSymbols) => {
                SYMBOL_LIST_KEY
            }
            FocusPane::Inspector => SIDE_PANEL_KEY,
        }
    }

    /// The pane that has the keyboard and the element it is now, for
    /// [`Self::keep_pane_focus`].
    pub(crate) fn pane_focus_held(&self) -> (FocusPane, &'static str) {
        let pane = self.focused_pane();
        (pane, self.pane_element_key(pane))
    }

    /// Keeps the keyboard in its pane when the pane became another element since `held` was
    /// taken: the main pane is one element while it shows no file and another once it shows
    /// one. Rune hands the focus of an element that leaves the window to a neighbour, which
    /// is another pane here, unless it is asked to put it somewhere.
    pub(crate) fn keep_pane_focus(&mut self, held: (FocusPane, &'static str), tx: &mut Tx) {
        let (pane, was) = held;
        let now = self.pane_element_key(pane);
        if self.focused_pane() != pane || now == was {
            return;
        }
        if tx.focus_within(was) {
            tx.focus(now, false);
        } else if self.dialog_open() {
            // The dialog gives the keyboard back to an element that is gone by then.
            self.keyboard_to(pane);
        }
    }

    /// Whether the main pane shows no file at all.
    pub(crate) fn main_pane_is_empty(&self) -> bool {
        let shows_source =
            self.main_view_mode == MainViewMode::Source && self.source_view.is_some();
        !shows_source && self.focused.is_none()
    }

    /// Gives `pane` the keyboard (the main pane, when `pane` is hidden). Nothing scrolls.
    pub fn focus_pane(&mut self, pane: FocusPane, tx: &mut Tx) {
        self.focus = pane;
        self.settle_focus();
        tx.focus(self.pane_element_key(self.focus), false);
    }

    /// `Tab` / `Shift-Tab`: the keyboard goes to the next or the previous pane that shows.
    pub fn cycle_focus(&mut self, back: bool, tx: &mut Tx) {
        let from = self.focused_pane();
        let shown = self.panes();
        let (list, panel) = (shown.list.is_some(), shown.panel.is_some());
        let to = if back {
            from.prev(list, panel)
        } else {
            from.next(list, panel)
        };
        self.focus_pane(to, tx);
    }

    // ----- The keys of the pane that has the keyboard -------------------------------------

    /// A step of the cursor in the pane that has the keyboard. Returns whether the pane took
    /// it: the side panel leaves `Enter` and `Space` to its controls.
    pub fn move_in_focused_pane(&mut self, step: Move, tx: &mut Tx) -> bool {
        // A cursor is where it was put at once: a mark that fades in behind a held key would
        // trail the cursor it marks.
        tx.instant();
        // The Branches navigator owns the movement keys while it has the keyboard.
        if self.view() == crate::WorkspaceView::Repo
            && self.history.sub_view == glintdiff_core::history::HistorySubView::Branches
            && self.focused_pane() == FocusPane::Files
        {
            self.branch_move(step, tx);
            return true;
        }
        // The commit inspector and the commits list own the movement keys while they have
        // the keyboard, whatever the navigator sub-view.
        if self.history_move(step, tx) {
            return true;
        }
        match self.focused_pane() {
            FocusPane::Files => self.move_in_navigator(step, tx),
            FocusPane::Diff => self.move_in_main_pane(step, tx),
            FocusPane::Inspector => return self.move_in_side_panel(step, tx),
        }
        true
    }

    // ----- The file navigator -------------------------------------------------------------

    /// The row the navigator's cursor is on: the heading or folder it rests on while that
    /// row shows, else the row of the selected file.
    pub fn nav_cursor_row(&self, rows: &NavRows) -> Option<usize> {
        let heading = self.nav_cursor.as_ref().and_then(|heading| {
            rows.rows().position(|row| match (row, heading) {
                (NavRow::Bucket { bucket, .. }, NavHeading::Bucket(at)) => bucket == at,
                (
                    NavRow::Tree {
                        row: FlatTreeRow::Dir { dir_path, .. },
                        ..
                    },
                    NavHeading::Dir(at),
                ) => dir_path == at,
                (NavRow::Symbol { item }, NavHeading::Symbol(at)) => item == at,
                _ => false,
            })
        });
        heading.or_else(|| {
            let selected = self.selected_path.as_deref()?;
            (0..rows.len()).find(|&row| rows.file_path(row, &self.entries) == Some(selected))
        })
    }

    /// Whether the navigator's cursor rests on the heading or folder `heading`.
    pub(crate) fn nav_cursor_is_on(&self, heading: &NavHeading) -> bool {
        self.nav_cursor.as_ref() == Some(heading)
    }

    /// Puts the navigator's cursor on `row` and keeps that row in view. A file is selected
    /// as the cursor reaches it, as in the TUI: its diff is asked for, and an answer that a
    /// later selection overtook is dropped, so holding a key down ends on one file.
    pub(crate) fn set_nav_cursor(&mut self, row: usize, rows: &NavRows, tx: &mut Tx) {
        match rows.get(row) {
            Some(NavRow::Bucket { bucket, .. }) => {
                self.nav_cursor = Some(NavHeading::Bucket(*bucket));
            }
            Some(NavRow::Tree {
                row: FlatTreeRow::Dir { dir_path, .. },
                ..
            }) => self.nav_cursor = Some(NavHeading::Dir(dir_path.clone())),
            Some(NavRow::Symbol { item }) => {
                self.nav_cursor = Some(NavHeading::Symbol(*item));
            }
            Some(_) => {
                self.nav_cursor = None;
                if let Some(path) = rows.file_path(row, &self.entries).map(str::to_string)
                    && self.selected_path.as_deref() != Some(path.as_str())
                {
                    self.diff_opts.expanded_gaps.clear();
                    self.diff_opts.expand_all_context = false;
                    self.open_repo_file(&path, false);
                }
            }
            None => return,
        }
        tx.scroll_into_view_in(NAV_SCROLL_KEY, rows.key(row, &self.entries));
    }

    fn move_in_navigator(&mut self, step: Move, tx: &mut Tx) {
        let rows = self.nav_rows();
        if rows.is_empty() {
            return;
        }
        let last = rows.len() - 1;
        let at = self.nav_cursor_row(&rows);
        let page = match self.nav_rows_in_view().len() {
            0 => PAGE_BEFORE_LAYOUT,
            in_view => in_view.saturating_sub(1),
        };
        let to = match (step, at) {
            (Move::Top, _) => 0,
            (Move::Bottom, _) => rows.step_over_symbols(last, 0),
            (Move::Left, Some(at)) => return self.nav_left(at, &rows, tx),
            (Move::Right, Some(at)) => return self.nav_right(at, &rows, tx),
            (Move::Activate, Some(at)) => return self.nav_activate(at, &rows, tx),
            // No row has the cursor yet: it starts on the first one.
            (_, None) => 0,
            (step, Some(at)) => match step.rows(page) {
                Some(delta) => rows.step_over_symbols(at, delta),
                None => return,
            },
        };
        if at != Some(to) {
            self.set_nav_cursor(to, &rows, tx);
        }
    }

    /// The row of the folder `dir`.
    fn nav_dir_row(rows: &NavRows, dir: &str) -> Option<usize> {
        rows.rows().position(|row| {
            matches!(row, NavRow::Tree { row: FlatTreeRow::Dir { dir_path, .. }, .. } if dir_path == dir)
        })
    }

    /// `h` / `←`: collapses the group or folder under the cursor; on a collapsed folder, or
    /// on a file of the tree, goes to the folder it is in.
    fn nav_left(&mut self, at: usize, rows: &NavRows, tx: &mut Tx) {
        let parent = match rows.get(at) {
            Some(NavRow::Bucket {
                bucket,
                collapsed: false,
                ..
            }) => {
                self.collapsed_buckets.insert(*bucket);
                return;
            }
            Some(NavRow::Tree {
                row:
                    FlatTreeRow::Dir {
                        dir_path,
                        is_collapsed: false,
                        ..
                    },
                ..
            }) => {
                let dir = dir_path.clone();
                return self.toggle_dir_collapsed(&dir);
            }
            Some(NavRow::Tree {
                row: FlatTreeRow::Dir { parent_dir, .. } | FlatTreeRow::File { parent_dir, .. },
                ..
            }) => parent_dir.clone(),
            Some(NavRow::Symbol { item }) => {
                // The file it is in.
                return self.set_nav_cursor(at - item - 1, rows, tx);
            }
            _ => None,
        };
        if let Some(row) = parent.and_then(|dir| Self::nav_dir_row(rows, &dir)) {
            self.set_nav_cursor(row, rows, tx);
        }
    }

    /// `l` / `→`: expands the group or folder under the cursor, or steps into an open
    /// folder; on a file, the keyboard goes to the main pane.
    fn nav_right(&mut self, at: usize, rows: &NavRows, tx: &mut Tx) {
        match rows.get(at) {
            Some(NavRow::Bucket {
                bucket, collapsed, ..
            }) => {
                if *collapsed {
                    self.collapsed_buckets.remove(bucket);
                }
            }
            Some(NavRow::Tree {
                row:
                    FlatTreeRow::Dir {
                        dir_path,
                        is_collapsed,
                        ..
                    },
                ..
            }) => {
                if *is_collapsed {
                    let dir = dir_path.clone();
                    self.toggle_dir_collapsed(&dir);
                } else if at + 1 < rows.len() {
                    self.set_nav_cursor(at + 1, rows, tx);
                }
            }
            // A file whose changed symbols show under it opens onto them.
            Some(row)
                if !matches!(row, NavRow::Symbol { .. })
                    && matches!(rows.get(at + 1), Some(NavRow::Symbol { .. })) =>
            {
                self.set_nav_cursor(at + 1, rows, tx);
            }
            Some(_) => self.focus_pane(FocusPane::Diff, tx),
            None => {}
        }
    }

    /// `Enter` / `Space`: opens or closes the group or folder under the cursor; on a file,
    /// the keyboard goes to the main pane, which shows it.
    fn nav_activate(&mut self, at: usize, rows: &NavRows, tx: &mut Tx) {
        match rows.get(at) {
            Some(NavRow::Bucket { bucket, .. }) => {
                if !self.collapsed_buckets.remove(bucket) {
                    self.collapsed_buckets.insert(*bucket);
                }
            }
            Some(NavRow::Tree {
                row: FlatTreeRow::Dir { dir_path, .. },
                ..
            }) => {
                let dir = dir_path.clone();
                self.toggle_dir_collapsed(&dir);
            }
            Some(NavRow::Symbol { item }) => {
                self.open_file_symbol(*item, tx);
                self.focus_pane(FocusPane::Diff, tx);
            }
            Some(_) => self.focus_pane(FocusPane::Diff, tx),
            None => {}
        }
    }

    // ----- The main pane ------------------------------------------------------------------

    /// The line the cursor of the main pane is on: its side and its number.
    pub fn cursor_line(&self) -> Option<(DiffSide, u32)> {
        self.active_diff_cursor.map(|(side, line, _)| (side, line))
    }

    /// The row of the diff the cursor is on, when the diff shows its line.
    pub fn cursor_row(&self) -> Option<usize> {
        let (side, line) = self.cursor_line()?;
        self.diff_rows().row_of_line(side, line)
    }

    /// The hunk the cursor is in, when the main pane shows the diff.
    pub fn cursor_hunk(&self) -> Option<usize> {
        if self.main_view_mode != MainViewMode::Diff {
            return None;
        }
        self.diff_rows().hunk_at(self.cursor_row()?)
    }

    /// How many rows a page of the main pane holds.
    fn main_page(&self) -> usize {
        match self.main_rows_in_view().len() {
            0 => PAGE_BEFORE_LAYOUT,
            in_view => in_view.saturating_sub(1).max(1),
        }
    }

    fn move_in_main_pane(&mut self, step: Move, tx: &mut Tx) {
        match self.tab() {
            // The Overview has no cursor: the keys scroll it, and Enter goes on with the
            // review.
            WindowTab::Overview if step == Move::Activate => return self.continue_review(tx),
            WindowTab::Overview => {
                let pos = self.frame.overview_scroll.get();
                return scroll_viewport(tx, OVERVIEW_SCROLL_KEY, pos, step);
            }
            WindowTab::History => {
                if step == Move::Left && self.list_shown() {
                    self.focus_pane(FocusPane::Files, tx);
                }
                return;
            }
            WindowTab::Changes | WindowTab::Code => {}
        }
        match step {
            // In a CSV/TSV table preview, Left and Right scroll the table sideways before pane
            // switching so horizontal scrolling works even while the navigator or side panel is
            // open (matching the terminal app).
            Move::Left | Move::Right if self.table_preview_showing() => {
                let pos = self.preview.preview_scroll_pos();
                let delta = if matches!(step, Move::Right) {
                    120.0
                } else {
                    -120.0
                };
                let target = (pos.offset[0] + delta).clamp(0.0, pos.max[0].max(0.0));
                tx.scroll_to_instant(crate::preview::PREVIEW_SCROLL_KEY, target, pos.offset[1]);
                return;
            }
            Move::Left if self.list_shown() => return self.focus_pane(FocusPane::Files, tx),
            Move::Right if self.panel_shown() => {
                return self.focus_pane(FocusPane::Inspector, tx);
            }
            // A line has no action of its own, except with the blame gutter showing: Enter
            // opens the commit that last changed the cursor line.
            Move::Activate
                if self.view() == crate::WorkspaceView::Repo
                    && self.main_view_mode == crate::MainViewMode::Source
                    && self.history.inspector.is_none()
                    && self.blame.shown
                    && self
                        .blame
                        .file
                        .as_ref()
                        .and_then(|file| file.at(self.cursor_line_in_pane()))
                        .is_some_and(|blamed| blamed.commit.is_some()) =>
            {
                self.blame_open_commit();
                return;
            }
            // Nothing else in the pane is activated from the keyboard: a line has no action
            // of its own, and the gap rows are expanded with `E`.
            Move::Left | Move::Right | Move::Activate => return,
            _ => {}
        }
        if self.preview.active {
            // A rendered document has no line cursor: the keys scroll it. A picture is moved
            // by its own keys.
            if self.markdown_preview_showing() {
                let pos = self.preview.preview_scroll_pos();
                scroll_viewport(tx, crate::preview::PREVIEW_SCROLL_KEY, pos, step);
            }
            return;
        }
        match self.main_view_mode {
            MainViewMode::Source => self.move_source_cursor(step, tx),
            MainViewMode::Diff => self.move_diff_cursor(step, tx),
        }
    }

    fn move_diff_cursor(&mut self, step: Move, tx: &mut Tx) {
        let rows = self.diff_rows();
        let (Some(first), Some(last), Some(focused)) =
            (rows.first_line_row(), rows.last_line_row(), &self.focused)
        else {
            // A file without lines (binary, over the size cap, a submodule pointer) has no
            // line cursor: the keys scroll what the pane shows of it, the notice and the
            // comments under it.
            let pos = self.preview.text_scroll_pos();
            scroll_viewport(tx, crate::preview::DIFF_SCROLL_KEY, pos, step);
            return;
        };
        let to = match (step, self.cursor_row()) {
            (Move::Top, _) => first,
            (Move::Bottom, _) => last,
            // The cursor is on no line the diff shows: it starts on the first one.
            (_, None) => first,
            (step, Some(at)) => match step.rows(self.main_page()) {
                Some(delta) => rows.step_lines(at, delta),
                None => return,
            },
        };
        let Some((side, line)) = rows.line_at(to, focused) else {
            return;
        };
        self.active_diff_cursor = Some((side, line, None));
        self.reveal_cursor(step, self.diff_line_key(side, line), tx);
    }

    /// Scrolls the main pane for a cursor that `step` moved to the row keyed `row`: to an end
    /// of the pane, with what is above the first line and below the last, for the steps
    /// that go there, and otherwise just far enough to show the row.
    fn reveal_cursor(&self, step: Move, row: String, tx: &mut Tx) {
        self.preview.clear_manual_scroll();
        match step {
            Move::Top => tx.scroll_to_y(self.main_scroll_key(), 0.0),
            Move::Bottom => tx.scroll_to_bottom_instant(self.main_scroll_key()),
            _ => tx.scroll_into_view(row),
        }
    }

    fn move_source_cursor(&mut self, step: Move, tx: &mut Tx) {
        let count = self.source_lines().len() as u32;
        if count == 0 {
            return;
        }
        let at = self.cursor_line().map(|(_, line)| line.clamp(1, count));
        let to = match (step, at) {
            (Move::Top, _) => 1,
            (Move::Bottom, _) => count,
            (_, None) => 1,
            (step, Some(at)) => match step.rows(self.main_page()) {
                Some(delta) => (i64::from(at) + delta as i64).clamp(1, i64::from(count)) as u32,
                None => return,
            },
        };
        self.active_diff_cursor = Some((DiffSide::New, to, None));
        self.reveal_cursor(step, self.source_line_key(to), tx);
    }

    /// `n` / `p`: the cursor goes to the first line of the next hunk, or back to the first
    /// line of the hunk it is in and from there to the hunk before. The pane moves only when
    /// the hunk is not already there to read: its header then comes to rest near the top.
    pub fn move_to_hunk(&mut self, forward: bool, tx: &mut Tx) {
        if self.main_view_mode != MainViewMode::Diff || self.preview.active {
            return;
        }
        tx.instant();
        let rows = self.diff_rows();
        let Some(focused) = &self.focused else {
            return;
        };
        let count = focused.diff.hunks.len();
        if count == 0 || rows.is_empty() {
            return;
        }
        let at = self.cursor_row();
        let hunk = match (at.and_then(|row| rows.hunk_at(row)), forward) {
            (None, true) => 0,
            (None, false) => return,
            (Some(hunk), true) if hunk + 1 < count => hunk + 1,
            (Some(_), true) => return,
            // From inside a hunk, back to its start first.
            (Some(hunk), false) if at != rows.first_line_of_hunk(hunk) => hunk,
            (Some(0), false) => return,
            (Some(hunk), false) => hunk - 1,
        };
        let (Some(header), Some(first)) =
            (rows.hunk_header_row(hunk), rows.first_line_of_hunk(hunk))
        else {
            return;
        };
        let Some((side, line)) = rows.line_at(first, focused) else {
            return;
        };
        let header_key = self.main_row_key(&rows.key(header, focused));
        let in_view = self.main_rows_in_view();
        let readable = in_view.contains(&header)
            && in_view.contains(&rows.step_lines(first, HUNK_LINES_IN_VIEW as isize - 1));
        self.active_diff_cursor = Some((side, line, None));
        self.preview.clear_manual_scroll();
        if readable {
            tx.scroll_into_view(self.diff_line_key(side, line));
        } else {
            tx.scroll_key_to(header_key, HUNK_TOP_OFFSET);
        }
    }

    /// Whether a key may act on the cursor row now: the file in the pane is the selected one,
    /// nothing is about to replace it, and its rows are the ones the last frame drew.
    pub(crate) fn acts_on_cursor_row(&mut self) -> bool {
        self.acts_on_shown_file() && self.acts_on_drawn_rows()
    }

    /// The hunk a key acts on: the one under the cursor, when the reviewer can see which one
    /// that is. The status bar says why there is none.
    fn hunk_for_key(&mut self, tx: &mut Tx) -> Option<usize> {
        if self.focused.is_none() || !self.acts_on_cursor_row() {
            return None;
        }
        if self.main_view_mode != MainViewMode::Diff || self.preview.active {
            self.status_message = Some(HUNKS_IN_DIFF_VIEW.to_string());
            return None;
        }
        let Some((row, hunk)) = self
            .cursor_row()
            .and_then(|row| Some((row, self.diff_rows().hunk_at(row)?)))
        else {
            self.status_message = Some("The cursor is on no hunk.".to_string());
            return None;
        };
        // The reader scrolled the pane away from the cursor line: the key would mark a hunk
        // that is not on screen. It shows the line first, and acts when it is pressed again.
        // Only a scroll by hand can leave the cursor behind, and only while one moves the
        // pane is the list sure to have reported the rows in view.
        let in_view = self.main_rows_in_view();
        let left_behind =
            self.preview.text_moved_by_hand() && !in_view.is_empty() && !in_view.contains(&row);
        if left_behind {
            if let Some((side, line)) = self.cursor_line() {
                tx.instant();
                tx.scroll_into_view(self.diff_line_key(side, line));
            }
            self.status_message =
                Some("The cursor line was out of view. Press the key again.".to_string());
            return None;
        }
        Some(hunk)
    }

    /// `x`: marks the hunk under the cursor Reviewed, or Unreviewed again.
    pub fn toggle_cursor_hunk_reviewed(&mut self, tx: &mut Tx) {
        if let Some(hunk) = self.hunk_for_key(tx) {
            self.toggle_hunk_reviewed(hunk);
        }
    }

    /// `X`: flags the hunk under the cursor.
    pub fn flag_cursor_hunk(&mut self, tx: &mut Tx) {
        if self.browsing_is_read_only() {
            return;
        }
        let Some(hunk) = self.hunk_for_key(tx) else {
            return;
        };
        if !self.acts_on_focused_diff() {
            return;
        }
        let Some(focused) = self.focused.clone() else {
            return;
        };
        if let Some(ws) = &self.workspace {
            let _ = ws.mark_shown_hunk(&focused.change(), hunk, ReviewStatus::Flagged);
        }
        self.refresh_entries();
        let path = focused.stat.path;
        self.select_file(&path);
    }

    /// `E`: shows 20 more lines of the context hidden above the cursor's hunk, or below it
    /// when nothing is hidden above.
    pub fn expand_context_at_cursor(&mut self, tx: &mut Tx) {
        let Some(hunk) = self.hunk_for_key(tx) else {
            return;
        };
        let Some(focused) = &self.focused else {
            return;
        };
        let hunks = &focused.diff.hunks;
        let hidden_before = |gap: usize| match hunks.get(gap) {
            Some(hunk) => hunk.hidden_before,
            None => focused.diff.hidden_after,
        };
        match [hunk, hunk + 1]
            .into_iter()
            .find(|&gap| hidden_before(gap) > 0)
        {
            Some(gap) => self.expand_gap(gap),
            None => {
                self.status_message = Some("No lines are hidden around this hunk.".to_string());
            }
        }
    }

    /// `c`: opens the comment composer on the cursor line, on the side the cursor is on, and
    /// brings that line into view, so the comment is on a line the reviewer sees and the
    /// composer names. Where there is no line to see (a rendered preview, a file without
    /// lines) the comment is on the file.
    pub fn open_composer_at_cursor(&mut self, tx: &mut Tx) {
        // Repo View writes no comments at all, changed file or not, and says so before the
        // cursor moves.
        if self.refuses_comment_in_repo_view() {
            return;
        }
        if self.selected_path.is_some() && !self.acts_on_cursor_row() {
            return;
        }
        // Refused before the cursor moves: a file the review does not change takes no comment.
        if self.refuses_new_comment() {
            return;
        }
        if self.preview.active || self.shows_submodule_path() {
            return self.open_composer_on(None, None);
        }
        match self.main_view_mode {
            MainViewMode::Diff => {
                if self.cursor_row().is_none() {
                    // The cursor is on no line the diff shows: it starts where a key that
                    // moves it would start.
                    let rows = self.diff_rows();
                    self.active_diff_cursor = rows
                        .first_line_row()
                        .zip(self.focused.as_ref())
                        .and_then(|(row, focused)| rows.line_at(row, focused))
                        .map(|(side, line)| (side, line, None));
                }
                let Some((side, line)) = self.cursor_line() else {
                    return self.open_composer_on(None, None);
                };
                let hunk = self.cursor_hunk();
                self.open_composer_on(Some((side, line)), hunk);
                tx.scroll_into_view(self.diff_line_key(side, line));
            }
            MainViewMode::Source => {
                let count = self.source_lines().len() as u32;
                let Some(line) = (count > 0).then(|| {
                    self.cursor_line()
                        .map_or(1, |(_, line)| line.clamp(1, count))
                }) else {
                    return self.open_composer_on(None, None);
                };
                self.active_diff_cursor = Some((DiffSide::New, line, None));
                self.open_composer_on(Some((DiffSide::New, line)), None);
                tx.scroll_into_view(self.source_line_key(line));
            }
        }
    }

    /// `e`: opens the file in the editor at the cursor line. A deleted line is not in the file
    /// on disk: the editor opens at the next line of the diff that is.
    pub fn open_editor_at_cursor(&mut self) {
        if self.selected_path.is_some() && !self.acts_on_drawn_rows() {
            return;
        }
        let line = self.cursor_line_on_disk().unwrap_or(1);
        self.open_in_editor(line);
    }

    /// The line of the new side the cursor is on or, from a line of the old side, nearest to.
    pub(crate) fn cursor_line_on_disk(&self) -> Option<u32> {
        let (side, line) = self.cursor_line()?;
        if side == DiffSide::New || self.main_view_mode == MainViewMode::Source {
            return Some(line);
        }
        let rows = self.diff_rows();
        let focused = self.focused.as_ref()?;
        let at = rows.row_of_line(side, line)?;
        rows.new_line_near(at, focused)
    }

    /// `gd`, `Ctrl-]` and `K`: code navigation from the cursor line, when its row is one the
    /// reviewer has seen.
    pub fn code_nav_at_cursor_key(&mut self, peek_only: bool, tx: &mut Tx) {
        if self.acts_on_tab_file() && self.acts_on_drawn_rows() {
            self.trigger_code_nav_at_cursor(peek_only, Some(tx));
        }
    }

    /// The status of the hunk under the cursor, for tests and the status bar.
    pub fn cursor_hunk_status(&self) -> Option<DerivedStatus> {
        let hunk = self.cursor_hunk()?;
        self.focused.as_ref()?.hunk_statuses.get(hunk).copied()
    }

    // ----- The side panel -----------------------------------------------------------------

    /// The side panel's keys: the AST Symbols list and the Comments tab have their own, and
    /// the other tabs scroll. `Enter` and `Space` are left to the controls of those tabs.
    fn move_in_side_panel(&mut self, step: Move, tx: &mut Tx) -> bool {
        if step == Move::Left {
            self.focus_pane(FocusPane::Diff, tx);
            return true;
        }
        let tab = self.panel_tab();
        if tab == Some(InspectorTab::AstSymbols) {
            return self.move_in_symbol_list(step, tx);
        }
        if tab == Some(InspectorTab::Comments) {
            return self.move_in_comments(step, tx);
        }
        if tab == Some(InspectorTab::FileInfo) {
            let len = self.file_info.len();
            if len == 0 && step != Move::Left {
                return true;
            }
            match step {
                Move::Down => {
                    self.file_info_cursor = (self.file_info_cursor + 1).min(len.saturating_sub(1))
                }
                Move::Up => self.file_info_cursor = self.file_info_cursor.saturating_sub(1),
                Move::Top => self.file_info_cursor = 0,
                Move::Bottom => self.file_info_cursor = len.saturating_sub(1),
                Move::HalfPageDown | Move::PageDown => {
                    self.file_info_cursor = (self.file_info_cursor + 8).min(len.saturating_sub(1))
                }
                Move::HalfPageUp | Move::PageUp => {
                    self.file_info_cursor = self.file_info_cursor.saturating_sub(8)
                }
                Move::Activate => self.dossier_activate(),
                Move::Left => {
                    self.focus_pane(FocusPane::Diff, tx);
                    return true;
                }
                Move::Right => return false,
            }
            let key = format!("file-info-row-{}", self.file_info_cursor);
            tx.scroll_into_view_in(SIDE_PANEL_SCROLL_KEY, key);
            return true;
        }
        if matches!(step, Move::Right | Move::Activate) {
            return false;
        }
        if tab == Some(InspectorTab::Assistant) {
            let code = self.code_mode();
            let pos = self.assistant_panel.scroll(code);
            scroll_viewport(tx, conversation_key(code), pos, step);
            return true;
        }
        let pos = self.side_panel_scroll.get();
        scroll_viewport(tx, SIDE_PANEL_SCROLL_KEY, pos, step);
        true
    }
}
