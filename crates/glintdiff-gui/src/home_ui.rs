//! Home: one page for what waits for the reviewer and for the repositories on this machine.
//! It is what the window shows while nothing is open, and it covers the review from the Home
//! button of the strip and `Q`.
//!
//! On the left are the places to go: the views of the Review Queue with their counts, and
//! **Repositories**. A view has its rows in the middle, with the filter line above them, and
//! the details of the chosen pull request on the right (`home_detail_ui.rs`). Repositories has
//! the ones opened before with their worktrees (`repositories_ui.rs`). The rows, the views and
//! every word about a pull request come from `review_queue_ui.rs` and
//! `glintdiff_core::review_queue`; this module has the page, its cursor and its keys.
//!
//! - **Off until asked.** While `[review_queue] enabled` is off there is only Repositories, with
//!   a card that says what turning the queue on does. No host is asked.
//! - **What was read before shows at once.** Coming to Home asks for what is stale in the
//!   background, and the rows stay while it is on its way.
//! - **The choice stays.** The cursor keeps its pull request, and its worktree, when the rows
//!   around it change.
//! - **Home comes back as it was left**, except that the first one of a window opens on the view
//!   `[review_queue] home_view` names, and so does the next one after that setting was changed.
//! - **The page fits the window.** Below [`PLACES_AUTO_WIDTH`] the places fold away unless the
//!   reader unfolded them (`⌘\` / `Ctrl+\`, or `⌘B` / `Ctrl+B`); below [`NARROW_WIDTH`] the
//!   rows and the details take turns, with a way back.
//! - **The review underneath is untouched.** It keeps its scroll positions and drafts, and a
//!   pull request opened from here goes the way every other review is opened.

use std::cell::Cell;

use glintdiff_core::review_queue::text::{clipped_line, empty_view_sentence, one_line};
use glintdiff_core::review_queue::view_settings::SAVE_AS_VIEW;
use glintdiff_core::review_queue::{QueueItemKey, SnoozeUntil};
use rune::{Cursor, El, Icon, Key, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, TextInput};

use crate::filter_ui::{self, FilterField};
use crate::focus_ui::Move;
use crate::frame_ui::SPLITTER_WIDTH;
use crate::home_detail_ui::{HOME_DETAIL_SCROLL_KEY, HomeDetail, render_detail};
use crate::pane_line::PaneLine;
use crate::repositories_ui::render_repositories;
use crate::review_queue_ui::{
    QUEUE_EDIT_VIEWS_KEY, QUEUE_FILTER_ERROR_KEY, QUEUE_FILTER_KEY, QUEUE_SAVE_VIEW_KEY,
    home_rows_width, queue_button, queue_row, row_height, save_view_card,
};
use crate::theme::GuiTheme;
use crate::{AppState, OPEN_PR_INPUT_KEY, PALETTE_INPUT_KEY};

/// Rune key of the page. It has the keyboard while it shows.
pub const HOME_KEY: &str = "home";
/// Rune key of the places on the left.
pub const HOME_PLACES_KEY: &str = "home-places";
/// Rune key of what scrolls in them.
pub const HOME_PLACES_SCROLL_KEY: &str = "home-places-scroll";
/// Rune key of the button that folds and unfolds them.
pub const HOME_PLACES_TOGGLE_KEY: &str = "home-places-toggle";
/// Rune key of **Repositories** among them.
pub const HOME_REPOSITORIES_KEY: &str = "home-place-repositories";
/// Rune key of the rows and what is above them.
pub const HOME_LIST_KEY: &str = "home-list";
/// Rune key of the scrolling rows.
pub const HOME_ROWS_KEY: &str = "home-rows";
/// Rune key of what the list says when it has no rows.
pub const HOME_EMPTY_KEY: &str = "home-empty";
/// Rune key of the button below it that leads to a view with rows.
pub const HOME_OTHER_VIEW_KEY: &str = "home-other-view";
/// Rune key of the button that shows the chosen row's details in a narrow window.
pub const HOME_DETAILS_KEY: &str = "home-details";
/// Rune key of the button that refreshes the queue.
pub const HOME_REFRESH_KEY: &str = "home-refresh";

/// Below this width of the page the places fold away, unless they were unfolded by hand.
pub const PLACES_AUTO_WIDTH: f32 = 1000.0;
/// Below this width of the page the rows and the details take turns.
pub const NARROW_WIDTH: f32 = 860.0;
/// How wide the places are.
pub const PLACES_WIDTH: f32 = 212.0;
/// The least width at which the rows, and the details beside them, can be read.
const MIN_ROWS_WIDTH: f32 = 300.0;
const MIN_DETAILS_WIDTH: f32 = 320.0;

/// How much wider than its words the room is that the filter line keeps free for Save as view.
const SAVE_VIEW_INSET: f32 = 16.0;

/// At most this many characters of a sentence from a host stand above the rows.
const MAX_SENTENCE_CHARS: usize = 300;

/// The key that opens Home and goes back from it, as the hints and the palette say it.
pub const HOME_KEY_LABEL: &str = "Q";

/// The chord that folds the places, as this platform writes it.
pub const PLACES_KEY_LABEL: &str = if cfg!(target_os = "macos") {
    "⌘\\"
} else {
    "Ctrl+\\"
};

/// Three lines: the list of places.
static PLACES_ICON: Icon = Icon {
    name: "glintdiff-places",
    view: 15.0,
    body: r#"<path d="M2.5 4H12.5M2.5 7.5H12.5M2.5 11H12.5" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round"/>"#,
};

/// An arrow round: ask again.
static REFRESH_ICON: Icon = Icon {
    name: "glintdiff-refresh",
    view: 15.0,
    body: concat!(
        r#"<path d="M12.5 7.5A5 5 0 1 1 10.9 3.8" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round"/>"#,
        r#"<path d="M11.2 1.5V4.2H8.5" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
    ),
};

/// Rune key of the row of the pull request `key`.
pub fn home_row_key(key: &QueueItemKey) -> String {
    format!(
        "home-row-{}-{}-{}",
        key.host.to_ascii_lowercase(),
        key.repo_path,
        key.number
    )
}

/// Rune key of the view at `index` among the places.
pub fn home_view_key(index: usize) -> String {
    format!("home-view-{index}")
}

/// Rune key of what is said about the account at `index`.
pub fn home_note_key(index: usize) -> String {
    format!("home-note-{index}")
}

/// What Home shows beside its places.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HomePlace {
    /// The chosen view of the Review Queue.
    #[default]
    Queue,
    Repositories,
}

/// Home, as the window remembers it. It outlives the review on screen.
#[derive(Default)]
pub struct HomeUi {
    /// Home covers a review that is still open.
    pub(crate) open: bool,
    /// Where the reader is, while the queue is on ([`AppState::home_place`]).
    place: HomePlace,
    /// The chosen row, as its place among the rows of the chosen view.
    pub(crate) cursor: usize,
    /// Whether the places were folded (`false`) or unfolded (`true`) by hand; `None` follows
    /// the width of the window.
    places: Option<bool>,
    /// How wide the page is, in points, as the frame being built has it: 0 before the first.
    width: Cell<f32>,
    /// In a narrow window: the details show in place of the rows. Read through
    /// [`Self::shows_detail`].
    showing_detail: bool,
    /// The details of the chosen pull request.
    pub(crate) pane: HomeDetail,
    /// Another view was chosen: its first row is.
    view_changed: bool,
    /// The pull request that was chosen when the filter line took it out of the rows. It is
    /// chosen again once it is listed again, unless the reader chose or used another row since.
    filtered_out: Option<QueueItemKey>,
    /// What is to be scrolled before the next frame.
    pub(crate) scroll: HomeScroll,
}

/// The scrolling Home asks for when its rows or its cursor change, applied where a [`Tx`] is
/// at hand ([`AppState::apply_home_scroll`]).
#[derive(Default)]
pub(crate) struct HomeScroll {
    /// The rows to their top: another view.
    rows_top: bool,
    /// The chosen row into view: the rows changed around it.
    selection: bool,
    /// The chosen row into view once the rows have been laid out: they mount at their top when
    /// they come on screen again, and a request made before their first layout lands short.
    selection_after_mount: bool,
    /// The place Home is at into view, among the places on the left.
    place: bool,
    /// The same once the places have been laid out.
    place_after_mount: bool,
    /// The details to their top: another pull request.
    pub(crate) detail_top: bool,
}

impl HomeUi {
    /// Whether the window is so narrow that the rows and the details take turns.
    pub fn narrow(&self) -> bool {
        let width = self.width.get();
        width > 0.0 && width < NARROW_WIDTH
    }

    /// Whether the places show: as folded or unfolded by hand, else whenever the window is
    /// wide enough.
    pub fn places_shown(&self) -> bool {
        let width = self.width.get();
        self.places
            .unwrap_or(width <= 0.0 || width >= PLACES_AUTO_WIDTH)
    }

    /// Whether a narrow window shows the details in place of the rows.
    pub fn shows_detail(&self) -> bool {
        self.showing_detail && self.narrow()
    }

    /// How wide the details are beside the rows until the reader drags their line.
    pub(crate) fn details_width(&self) -> f32 {
        (self.width.get() * 0.36).clamp(340.0, 520.0)
    }

    /// The least and the most width the details can have, so that they and the rows can be
    /// read.
    pub(crate) fn details_range(&self) -> (f32, f32) {
        let places = if self.places_shown() {
            PLACES_WIDTH
        } else {
            0.0
        };
        let room = self.width.get() - places - SPLITTER_WIDTH;
        (
            MIN_DETAILS_WIDTH,
            (room - MIN_ROWS_WIDTH).max(MIN_DETAILS_WIDTH),
        )
    }

    /// How wide the page is, in points; without end before the first frame.
    pub(crate) fn page_width(&self) -> f32 {
        match self.width.get() {
            width if width > 0.0 => width,
            _ => f32::MAX,
        }
    }

    /// A frame is built for a page `width` points wide.
    pub(crate) fn set_width(&self, width: f32) {
        self.width.set(width.max(0.0));
    }
}

impl AppState {
    // ----- Coming and going ---------------------------------------------------------------

    /// Whether the window shows Home: nothing is open, or Home covers the review.
    pub fn shows_home(&self) -> bool {
        self.workspace.is_none() || self.home.open
    }

    /// Whether something covers the review: Home, or Settings, which can be over Home too.
    pub(crate) fn covers_review(&self) -> bool {
        self.shows_home() || self.settings.open
    }

    /// `Q` and the strip's Home button: Home over the review, or back to it. The review stays
    /// open underneath, as it is. While nothing is open there is nothing to go back to.
    ///
    /// From Settings it goes to Home, which may be what Settings covers.
    pub fn toggle_home(&mut self) {
        if self.settings.open {
            self.close_settings();
            if self.shows_home() {
                return;
            }
        }
        if self.workspace.is_none() {
            return;
        }
        if self.home.open {
            self.close_home();
            return;
        }
        // Home covers the Code tab, and with it the requests of a Code Mode agent.
        self.leave_code_mode();
        self.note_covered();
        self.home.open = true;
        self.home.showing_detail = false;
        self.status_message = None;
        self.pending_focus = Some(HOME_KEY);
        self.home_shown();
    }

    /// Back to the review that stayed open under Home and Settings. Nothing of it is read again.
    pub fn close_home(&mut self) {
        self.close_settings();
        self.leave_home();
    }

    /// [`Self::close_home`], but Settings stays when it is over Home.
    pub(crate) fn leave_home(&mut self) {
        if !self.home.open {
            return;
        }
        self.home.open = false;
        self.repositories_left();
        self.leave_home_questions();
        self.queue_details_dropped();
        if self.workspace.is_some() {
            self.stop_review_queue();
            self.keyboard_to(self.focused_pane());
        }
    }

    /// Whatever Home asks is about what was on screen: it does not come back with the next
    /// place, view or Home.
    pub(crate) fn leave_home_questions(&mut self) {
        self.queue.snooze = None;
        self.queue.menu = None;
        self.cancel_save_queue_view();
    }

    /// Home comes on screen: what is known shows at once, and what is stale is asked for.
    pub(crate) fn home_shown(&mut self) {
        self.repositories_shown();
        self.review_queue_home_shown();
        let last = self.queue.shown.len().saturating_sub(1);
        self.home.cursor = self.home.cursor.min(last);
        self.home.scroll.selection_after_mount = true;
        self.home.scroll.place_after_mount = true;
        self.sync_queue_detail();
    }

    /// Home stayed on screen while the review under it was replaced: only what it lists of the
    /// repository that is open is asked for, and the reader's place is left alone.
    pub(crate) fn home_stays(&mut self) {
        self.repositories_shown();
        self.review_queue_home_shown();
        self.sync_queue_detail();
    }

    /// The palette's "Review Queue": Home, at the view it was left on.
    pub fn show_review_queue(&mut self) {
        self.close_settings();
        if !self.shows_home() {
            self.toggle_home();
        }
        self.show_home_place(HomePlace::Queue);
        self.pending_focus = Some(HOME_KEY);
    }

    /// The palette's "Refresh Review Queue": Home, at the view it was left on, with one forced
    /// refresh and not a refresh of a stale view followed by another.
    pub fn refresh_review_queue_on_home(&mut self) {
        self.close_settings();
        if !self.shows_home() {
            // Home asks for the view as it comes on screen: forced, once.
            self.queue.pending_force = self.review_queue_enabled();
            self.show_review_queue();
        } else {
            self.show_review_queue();
            self.refresh_review_queue();
        }
    }

    // ----- Places -------------------------------------------------------------------------

    /// Where Home is. While the queue is off there is only Repositories.
    pub fn home_place(&self) -> HomePlace {
        if self.review_queue_enabled() && !self.queue.views().is_empty() {
            self.home.place
        } else {
            HomePlace::Repositories
        }
    }

    /// Whether the rows of the queue are on screen.
    pub(crate) fn shows_home_queue(&self) -> bool {
        self.shows_home() && self.home_place() == HomePlace::Queue
    }

    /// Goes to `place`, as it was left.
    pub fn show_home_place(&mut self, place: HomePlace) {
        let from = self.home_place();
        self.home.place = place;
        self.home.scroll.place = true;
        if self.home_place() == from {
            return;
        }
        self.leave_home_questions();
        self.home.showing_detail = false;
        self.home.scroll.selection_after_mount = true;
        match self.home_place() {
            HomePlace::Queue => self.sync_queue_detail(),
            HomePlace::Repositories => self.count_uncommitted(),
        }
    }

    /// `[` and `]`, `Tab` and `Shift-Tab`: the place before or after this one, wrapping around.
    /// The views come first and Repositories last, as on the left.
    pub fn step_home_place(&mut self, forward: bool) {
        let views = match self.review_queue_enabled() {
            true => self.queue.views().len(),
            false => 0,
        };
        let at = match self.home_place() {
            HomePlace::Queue => self.queue.view_index(),
            HomePlace::Repositories => views,
        };
        let count = views + 1;
        let next = if forward {
            (at + 1) % count
        } else {
            (at + count - 1) % count
        };
        if next == views {
            self.show_home_place(HomePlace::Repositories);
        } else {
            self.select_review_queue_view(next);
        }
    }

    /// `⌘\` / `Ctrl+\` (or `⌘B` / `Ctrl+B`) and the button: the places fold or unfold, and stay
    /// so whatever the width of the window.
    pub fn toggle_home_places(&mut self) {
        let shown = self.home.places_shown();
        self.home.places = Some(!shown);
        // They mount at their top.
        self.home.scroll.place_after_mount = true;
    }

    // ----- The chosen row -----------------------------------------------------------------

    /// The chosen row, if the view has rows.
    pub fn home_selected(&self) -> Option<&crate::review_queue_ui::ShownRow> {
        self.queue.shown.get(self.home.cursor)
    }

    /// Chooses the row at `index` and shows what is known about it, asking its host when the
    /// details are missing or older than the row.
    pub fn select_home_row(&mut self, index: usize) {
        if index >= self.queue.shown.len() {
            return;
        }
        self.home.cursor = index;
        self.home_choice_stands();
        self.sync_queue_detail();
    }

    /// The reader chose the row the cursor is on, or did something with it: a pull request the
    /// filter line took out of the rows is not gone back to.
    pub(crate) fn home_choice_stands(&mut self) {
        self.home.filtered_out = None;
    }

    /// Chooses the row at `index` from outside the rows ("Next in Review Queue"), and has it in
    /// view when Home shows.
    pub(crate) fn select_home_row_in_view(&mut self, index: usize) {
        self.home.view_changed = false;
        self.select_home_row(index);
        self.home.scroll.rows_top = false;
        self.home.scroll.selection = true;
    }

    /// In a narrow window: the details of the chosen row in place of the rows.
    pub fn show_home_detail(&mut self) {
        if self.home.narrow() && self.shows_home_queue() && self.home_selected().is_some() {
            self.home.showing_detail = true;
            self.home_choice_stands();
        }
    }

    /// Back from the details to the rows, which mount at their top.
    pub fn show_home_rows(&mut self) {
        if self.home.showing_detail {
            self.home.showing_detail = false;
            self.home.scroll.selection_after_mount = true;
        }
    }

    fn move_home_cursor(&mut self, step: Move, tx: &mut Tx) {
        if self.home_place() == HomePlace::Repositories {
            self.move_repository_cursor(step, tx);
            return;
        }
        let Some(to) = step.within(self.home.cursor, self.queue.shown.len()) else {
            return;
        };
        self.select_home_row(to);
        if let Some(shown) = self.queue.shown.get(to) {
            tx.scroll_into_view(home_row_key(&shown.row.item.key));
        }
    }

    /// The pull request the chosen row is, before the rows are worked out again.
    pub(crate) fn home_anchor(&self) -> Option<QueueItemKey> {
        self.home_selected().map(|shown| shown.row.item.key.clone())
    }

    /// The filter line is about to list other rows: what is chosen now is what the reader goes
    /// back to when a letter more lists it again.
    pub(crate) fn home_filter_changing(&mut self) {
        if self.home.filtered_out.is_none() {
            self.home.filtered_out = self.home_anchor();
        }
    }

    /// The choice stays on the same pull request when the rows change, or on the row that took
    /// its place. One the filter line took out is chosen again when it is back.
    pub(crate) fn restore_home_anchor(&mut self, anchor: Option<QueueItemKey>) {
        let shown = &self.queue.shown;
        let home = &mut self.home;
        if std::mem::take(&mut home.view_changed) {
            home.cursor = 0;
            home.filtered_out = None;
            home.scroll.rows_top = true;
        } else {
            let place = |key: &QueueItemKey| shown.iter().position(|row| row.row.item.key == *key);
            let back = home.filtered_out.as_ref().and_then(place);
            if back.is_some() {
                home.filtered_out = None;
            }
            let at = back
                .or_else(|| anchor.as_ref().and_then(place))
                .unwrap_or_else(|| home.cursor.min(shown.len().saturating_sub(1)));
            if at != home.cursor {
                home.scroll.selection = true;
            }
            home.cursor = at;
        }
        if shown.is_empty() {
            home.showing_detail = false;
        }
        self.sync_queue_detail();
    }

    /// Another view is about to be chosen: it starts at its first row, and with the rows, which
    /// a narrow window may have put aside for the details.
    pub(crate) fn home_view_changing(&mut self) {
        self.home.view_changed = true;
        self.home.showing_detail = false;
    }

    /// Scrolls the rows and the details where the last change asked for. Returns whether it
    /// asked for anything.
    pub(crate) fn apply_home_scroll(&mut self, tx: &mut Tx) -> bool {
        if !self.shows_home() {
            return false;
        }
        let scroll = std::mem::take(&mut self.home.scroll);
        let queue = self.home_place() == HomePlace::Queue;
        let mut asked = false;
        if scroll.rows_top && queue {
            tx.scroll_to_instant(HOME_ROWS_KEY, 0.0, 0.0);
            asked = true;
        } else if scroll.selection {
            let row = if queue {
                self.home_selected()
                    .map(|shown| home_row_key(&shown.row.item.key))
            } else {
                self.repository_cursor_key()
            };
            if let Some(row) = row {
                tx.scroll_into_view(row);
                asked = true;
            }
        }
        if scroll.place && self.home.places_shown() {
            tx.scroll_into_view(match self.home_place() {
                HomePlace::Queue => home_view_key(self.queue.view_index()),
                HomePlace::Repositories => HOME_REPOSITORIES_KEY.to_string(),
            });
            asked = true;
        }
        if scroll.detail_top {
            tx.scroll_to_instant(HOME_DETAIL_SCROLL_KEY, 0.0, 0.0);
            asked = true;
        }
        if scroll.selection_after_mount {
            // Asked at the next poll, after the frame that lays the rows out.
            self.home.scroll.selection = true;
            asked = true;
        }
        if scroll.place_after_mount {
            self.home.scroll.place = true;
            asked = true;
        }
        asked
    }

    // ----- Scenes -------------------------------------------------------------------------

    /// For the scenes: Home over the review with the queue of `scene`, the row `selected`
    /// chosen, and its details read, or on their way with `loading`. No host is asked.
    pub(crate) fn home_queue_scene(
        &mut self,
        scene: crate::review_queue_ui::QueueScene,
        selected: usize,
        loading: bool,
    ) {
        self.review_queue_scene(true, |queue| {
            crate::review_queue_ui::fill_scene_queue(queue, scene);
        });
        let rows: Vec<_> = self
            .queue
            .shown
            .iter()
            .map(|shown| shown.row.clone())
            .collect();
        self.home = HomeUi {
            open: self.workspace.is_some(),
            cursor: selected.min(rows.len().saturating_sub(1)),
            ..HomeUi::default()
        };
        self.home.pane.details =
            glintdiff_core::review_queue::sample::sample_details(&rows, loading);
        self.repositories_scene();
        self.sync_queue_detail();
    }
}

// ----- Keys ----------------------------------------------------------------------------------

/// The keys of Home. Everywhere on it: `[` and `]` (`Tab` and `Shift-Tab`) go to another place,
/// `j` / `k` and the arrows move, `Enter` opens what is chosen, `r` reads again, `#` opens a pull
/// request, `N` the next row of the queue, `⌘\` / `Ctrl+\` (or `⌘B` / `Ctrl+B`) folds the
/// places, and `Esc`, `q` and `Q` go back to the review underneath.
///
/// On a view: `f` or `/` the filter, `F` the menu of filters, `o` opens it in the browser, `z` / `u` snooze and bring
/// back, `S` saves the filter as a view and `E` edits the views; in a narrow window `l` / `→`
/// shows the details and `h` / `←` the rows again. On Repositories: `o` opens a folder and `x`
/// takes a repository out of the list.
pub fn home_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if snooze_question_key(s, e) {
        return true;
    }
    if e.mods.cmd || e.mods.ctrl {
        let chord = match &e.key {
            Key::Command(c) => Some(c.to_ascii_lowercase()),
            Key::Text(t) => t.chars().next().map(|c| c.to_ascii_lowercase()),
            _ => None,
        };
        if matches!(chord, Some('\\' | 'b')) && !e.mods.alt {
            s.toggle_home_places();
            return true;
        }
    }
    if e.mods.alt || e.mods.cmd || e.mods.ctrl {
        // `Ctrl-d` / `Ctrl-u` move a half page, as everywhere else.
        if let Some(step) = Move::from_event(e) {
            s.move_home_cursor(step, tx);
            return true;
        }
        return false;
    }
    let on_queue = s.home_place() == HomePlace::Queue;
    if e.key == Key::Escape {
        if s.queue.save_view.is_some() {
            s.cancel_save_queue_view();
        } else if s.home.shows_detail() {
            s.show_home_rows();
        } else {
            s.close_home();
        }
        return true;
    }
    if e.key == Key::Tab {
        if !s.review_queue_enabled() {
            // One place: the key walks the controls, as it does everywhere else.
            return false;
        }
        s.step_home_place(!e.mods.shift);
        return true;
    }
    if let Some(step) = Move::from_event(e) {
        match step {
            Move::Activate if on_queue => {
                if let Some(key) = s.home_anchor() {
                    s.open_review_queue_row(&key);
                    focus_prompt(s, tx);
                }
            }
            Move::Activate => s.open_repository_at_cursor(),
            Move::Right => s.show_home_detail(),
            Move::Left => s.show_home_rows(),
            step => s.move_home_cursor(step, tx),
        }
        return true;
    }
    if matches!(e.key, Key::Delete | Key::Backspace) && !on_queue {
        s.forget_repository_at_cursor();
        return true;
    }
    let Key::Text(t) = &e.key else {
        return false;
    };
    match t.as_str() {
        "q" | "Q" => s.close_home(),
        "[" | "]" => s.step_home_place(t == "]"),
        "#" => {
            s.open_pull_request_prompt();
            focus_prompt(s, tx);
        }
        "T" => s.cycle_theme(true),
        "N" => {
            s.next_in_review_queue();
            focus_prompt(s, tx);
        }
        "E" if s.review_queue_enabled() => s.edit_queue_views(),
        _ if on_queue => return queue_key(s, t, tx),
        "r" => s.repositories_shown(),
        "o" => s.choose_repository(),
        "x" => s.forget_repository_at_cursor(),
        "/" => {
            s.open_palette();
            tx.focus_when_shown(PALETTE_INPUT_KEY, false);
            s.pending_focus = None;
        }
        _ => return false,
    }
    true
}

/// The letters that belong to a view of the queue.
fn queue_key(s: &mut AppState, letter: &str, tx: &mut Tx) -> bool {
    match letter {
        "r" => s.refresh_review_queue(),
        "f" | "/" => {
            // The filter is with the rows, which a narrow window may have put aside.
            s.show_home_rows();
            tx.focus_when_shown(QUEUE_FILTER_KEY, false);
            s.pending_focus = None;
        }
        "F" => s.toggle_filter_menu(),
        "o" => {
            let url = s.home.pane.detail.as_ref().map(|d| d.url.clone());
            if let Some(url) = url.filter(|url| !url.is_empty()) {
                s.open_link(&url, tx);
            }
        }
        "z" | "u" => match s.home_anchor() {
            Some(key) if letter == "z" => s.ask_snooze_review_queue_row(&key),
            Some(key) => s.unsnooze_review_queue_row(&key),
            None => {
                s.status_message = Some("The view has no pull request to snooze.".to_string());
            }
        },
        "S" => {
            s.show_home_rows();
            s.begin_save_queue_view();
        }
        _ => return false,
    }
    true
}

/// The keys of the question how long to snooze a row, while it is asked: `c` until it changes,
/// `t` until tomorrow, `Tab` or the arrows and `Enter`, `Esc` or `q` for nothing. Returns
/// whether the question took the key.
fn snooze_question_key(s: &mut AppState, e: &KeyEvent) -> bool {
    let Some(pending) = &mut s.queue.snooze else {
        return false;
    };
    match &e.key {
        Key::Escape => s.cancel_review_queue_snooze(),
        Key::Tab | Key::Left | Key::Right => {
            pending.tomorrow_selected = !pending.tomorrow_selected;
        }
        Key::Enter => {
            let until = if pending.tomorrow_selected {
                SnoozeUntil::Tomorrow
            } else {
                SnoozeUntil::Changed
            };
            s.snooze_review_queue_row(until);
        }
        Key::Text(t) if t == "c" => s.snooze_review_queue_row(SnoozeUntil::Changed),
        Key::Text(t) if t == "t" => s.snooze_review_queue_row(SnoozeUntil::Tomorrow),
        Key::Text(t) if t == "q" => s.cancel_review_queue_snooze(),
        _ => {}
    }
    true
}

/// Puts the keyboard in the switcher when a key has just opened it.
fn focus_prompt(s: &mut AppState, tx: &mut Tx) {
    if s.open_pr.open {
        tx.focus_when_shown(OPEN_PR_INPUT_KEY, false);
        s.pending_focus = None;
    }
}

// ----- Layout --------------------------------------------------------------------------------

/// The page.
pub fn render_home(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> El {
    let home = &s.home;
    let mut panes = row().w_full().grow(1.0).min_h(0.0);
    if home.places_shown() {
        panes = panes.child(render_places(s, theme, kit));
    }
    panes = match s.home_place() {
        HomePlace::Repositories => panes.child(render_repositories(s, theme, kit)),
        HomePlace::Queue if home.narrow() => panes.child(if home.shows_detail() {
            render_detail(s, theme, kit, syn, true)
        } else {
            render_list(s, theme, kit)
        }),
        HomePlace::Queue => {
            let line = PaneLine::HomeDetails;
            panes
                .child(render_list(s, theme, kit))
                .child(crate::pane_line::render(s, line, theme))
                .child(render_detail(s, theme, kit, syn, false).w(s.pane_line_width(line)))
        }
    };
    let mut page = col()
        .key(HOME_KEY)
        .role("group")
        .label("Home")
        .focusable(true)
        .no_focus_ring()
        .on_key(crate::handle_key)
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme.bg);
    // A repository that was named and could not be opened: said here, and the page works.
    if !s.no_repository
        && let Some(error) = &s.startup_error
    {
        page = page.child(startup_error(error, theme, kit));
    }
    page.child(panes)
}

fn startup_error(error: &str, theme: &GuiTheme, kit: &Kit) -> El {
    col().w_full().padding(12.0).child(
        col()
            .key("startup-error")
            .w_full()
            .padding(12.0)
            .gap(6.0)
            .radius(8.0)
            .border(1.0, theme.crit)
            .child(
                text("Unable to open Git repository")
                    .font(theme.ui_semibold(kit))
                    .color(theme.crit),
            )
            .child(
                text(error.to_string())
                    .wrap()
                    .font(theme.mono(kit))
                    .color(theme.muted),
            ),
    )
}

/// One of the places: its name, and how much is there.
fn place(
    key: String,
    name: String,
    count: Option<usize>,
    here: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    // Nothing waits: no number, so that the ones that are there stand out.
    let count = count.filter(|count| *count > 0);
    let spoken = match count {
        Some(count) => format!("{name} {count}"),
        None => name.clone(),
    };
    row()
        .key(key)
        .role("tab")
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(1.0, 0.0, theme.border_focus)
        .label(spoken)
        .a11y_selected(here)
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if here { theme.selected_bg } else { theme.bar })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .child(
            text(name)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .font(if here {
                    theme.ui_semibold(kit)
                } else {
                    theme.ui(kit)
                })
                .color(theme.ink),
        )
        .children(count.map(|count| {
            text(count.to_string())
                .font(theme.small(kit))
                .color(if here {
                    theme.ink_secondary
                } else {
                    theme.muted
                })
        }))
}

/// The places: the views of the queue with their counts, the accounts they are read for, and
/// the repositories on this machine.
fn render_places(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.queue;
    let here = s.home_place();
    let heading = |label: &'static str| {
        text(label)
            .font(theme.section_heading(kit))
            .color(theme.muted)
    };
    let mut places = col().w_full().padding(10.0).gap(2.0);
    if s.review_queue_enabled() {
        places = places.child(row().px(8.0).py(4.0).child(heading("WAITING FOR YOU")));
        for (index, (view, _)) in ui.views().iter().enumerate() {
            places = places.child(
                place(
                    home_view_key(index),
                    clipped_line(&view.name, 40),
                    ui.counts.get(index).copied().flatten(),
                    here == HomePlace::Queue && index == ui.view_index(),
                    theme,
                    kit,
                )
                .on_press(move |st: &mut AppState| st.select_review_queue_view(index)),
            );
        }
        places = places.child(row().px(4.0).pt(4.0).pb(10.0).child(queue_button(
            QUEUE_EDIT_VIEWS_KEY,
            "Edit views",
            "Add, rename, reorder and remove views in Settings (E)",
            theme,
            kit,
            |st| st.edit_queue_views(),
        )));
    }
    places = places
        .child(row().px(8.0).py(4.0).child(heading("ON THIS MACHINE")))
        .child(
            place(
                HOME_REPOSITORIES_KEY.to_string(),
                "Repositories".to_string(),
                Some(s.repositories.listed().len()),
                here == HomePlace::Repositories,
                theme,
                kit,
            )
            .on_press(|st: &mut AppState| st.show_home_place(HomePlace::Repositories)),
        );

    let mut pane = col()
        .key(HOME_PLACES_KEY)
        .role("navigation")
        .label("Home")
        .w(PLACES_WIDTH)
        .h_full()
        .min_h(0.0)
        .fill(theme.bar)
        .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
        .child(
            kit.scroll_bar(
                col()
                    .key(HOME_PLACES_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(places),
            ),
        );
    // Whose queue it is, which matters most when there are several.
    let who: Vec<String> = ui
        .accounts
        .iter()
        .filter_map(|account| {
            let login = account.login.as_deref()?;
            Some(format!(
                "@{} · {}",
                one_line(login),
                one_line(&account.host)
            ))
        })
        .collect();
    if s.review_queue_enabled() && !who.is_empty() {
        pane = pane.child(
            col()
                .key("home-accounts")
                .w_full()
                .px(18.0)
                .py(10.0)
                .gap(2.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
                .children(who.into_iter().map(|who| {
                    text(who)
                        .truncate()
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.muted)
                })),
        );
    }
    pane
}

/// A button with an icon in the header of a place.
fn icon_button(
    key: &'static str,
    label: &'static str,
    help: String,
    glyph: &'static Icon,
    theme: &GuiTheme,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .help(help)
        .padding(5.0)
        .radius(6.0)
        .fill(theme.bg)
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .child(
            icon(glyph, theme.fonts.ui.line_height)
                .color(theme.ink_secondary)
                .a11y_hidden(),
        )
}

/// The line at the top of a place: the button that folds the places, its name, and what
/// `rest` adds at the right.
pub(crate) fn place_header(
    name: String,
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    rest: impl IntoIterator<Item = El>,
) -> El {
    let shown = s.home.places_shown();
    row()
        .w_full()
        .min_h(theme.fonts.ui.line_height + 12.0)
        .gap(8.0)
        .center_y()
        .child(
            icon_button(
                HOME_PLACES_TOGGLE_KEY,
                "Views and repositories",
                format!(
                    "{} the views and repositories ({PLACES_KEY_LABEL})",
                    if shown { "Hide" } else { "Show" }
                ),
                &PLACES_ICON,
                theme,
            )
            .checked(shown)
            .on_press(|st: &mut AppState| st.toggle_home_places()),
        )
        .child(
            text(name)
                .truncate()
                .min_w(0.0)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(el().grow(1.0))
        .children(rest)
}

/// The filter line, what is to be said about the accounts, and the rows of the chosen view.
fn render_list(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.queue;
    let home = &s.home;
    let chosen = ui.view_index();
    let name = ui
        .views()
        .get(chosen)
        .map(|(view, _)| clipped_line(&view.name, 40))
        .unwrap_or_default();
    let count = ui.counts.get(chosen).copied().flatten();

    let mut buttons = Vec::new();
    // The run on its way: what it asks, and how many rows it has looked at.
    if let Some(activity) = ui.queue.activity() {
        buttons.push(crate::activity_ui::indicator(
            crate::activity_ui::QUEUE_ACTIVITY_KEY,
            &activity,
            0,
            theme,
            kit,
        ));
    }
    if home.narrow() && home.pane.detail.is_some() {
        // A press on a row chooses it; the details take the rows' place from here.
        buttons.push(queue_button(
            HOME_DETAILS_KEY,
            "Details ›",
            "The chosen pull request's details (→)",
            theme,
            kit,
            |st| st.show_home_detail(),
        ));
    }
    buttons.push(
        icon_button(
            HOME_REFRESH_KEY,
            "Refresh the Review Queue",
            "Refresh (r)".to_string(),
            &REFRESH_ICON,
            theme,
        )
        .on_press(|st: &mut AppState| st.refresh_review_queue()),
    );

    let mistake = s.said_mistake(FilterField::Line, ui.mistake.as_ref());
    let mut filter = TextInput::new(&ui.filter)
        .label("Filter the Review Queue")
        .placeholder("Type a word, or a filter such as ci:failing")
        .width(None)
        .invalid(mistake.is_some())
        .decorations(
            mistake
                .map(|mistake| filter_ui::mark(mistake, theme))
                .into_iter()
                .collect::<Vec<_>>(),
        )
        .on_edit(|st: &mut AppState| &mut st.queue.filter)
        .on_change(|st: &mut AppState, _| st.queue_filter_edited())
        .on_submit(filter_ui::line_submitted);
    // Over the end of the field, which keeps its place and width when the button comes.
    let mut save = None;
    if ui.has_usable_filter() {
        let label = rune::text::measure(SAVE_AS_VIEW, &[], theme.small(kit), None).0;
        filter = filter.trailing(el().key("queue-save-view-room").w(label + SAVE_VIEW_INSET));
        save = Some(GuiTheme::beside_field(
            queue_button(
                QUEUE_SAVE_VIEW_KEY,
                SAVE_AS_VIEW,
                "Keep this filter as a view in the list on the left (S)",
                theme,
                kit,
                |st| st.begin_save_queue_view(),
            ),
            kit,
        ));
    }

    let mut list = col()
        .key(HOME_LIST_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(
            col()
                .w_full()
                .px(12.0)
                .pt(8.0)
                .pb(10.0)
                .gap(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
                .child(place_header(name, s, theme, kit, buttons))
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(filter_ui::filter_button(s, theme, kit))
                        .child(
                            filter_ui::with_help(
                                col().key(QUEUE_FILTER_KEY).grow(1.0).min_w(0.0),
                                FilterField::Line,
                            )
                            .child(filter_ui::with_list(filter, FilterField::Line, s).build(kit))
                            .children(save.map(|save| {
                                row()
                                    .key("queue-save-view-layer")
                                    .absolute(0.0, 0.0)
                                    .w_full()
                                    .child(el().grow(1.0))
                                    .child(save)
                            })),
                        ),
                )
                .children(filter_ui::chips(s, theme, kit))
                .children(mistake.map(|mistake| {
                    let key = QUEUE_FILTER_ERROR_KEY;
                    filter_ui::mistake_el(mistake, FilterField::Line, key, theme, kit)
                }))
                .children(
                    ui.save_view
                        .as_ref()
                        .map(|form| save_view_card(s, form, theme, kit)),
                ),
        );

    // What went wrong for an account stands above the rows it still has.
    for (index, account) in ui.accounts.iter().enumerate() {
        let Some(error) = &account.error else {
            continue;
        };
        let mut says = clipped_line(&error.to_string(), MAX_SENTENCE_CHARS);
        if let Some(at) = account.fetched_at {
            says.push_str(&format!(" Showing rows from {}.", s.clock.short(at)));
        }
        list = list.child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .fill(theme.warn.alpha(0.12))
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
                .child(
                    text(says)
                        .key(home_note_key(index))
                        .wrap()
                        .w_full()
                        .font(theme.small(kit))
                        .color(theme.ink),
                ),
        );
    }

    if ui.shown.is_empty() {
        return list.child(empty_view(s, count, theme, kit));
    }

    let height = row_height(theme);
    let selected = home.cursor;
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let rows = col()
        .w_full()
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            ui.shown.len(),
            height,
            |st: &AppState, index| match st.queue.shown.get(index) {
                Some(shown) => std::borrow::Cow::Owned(home_row_key(&shown.row.item.key)),
                None => std::borrow::Cow::Borrowed(""),
            },
            move |st: &AppState, index| {
                queue_row(st, index, selected == index, height, &row_theme, &row_kit)
            },
        )
        // A row says how far a review has come that is open.
        // It says what it has room for.
        .virtual_rows_version((
            ui.revision,
            selected,
            s.open_items_stamp(),
            home_rows_width(s).to_bits(),
        ));
    list.child(
        kit.scroll_bar(
            col()
                .key(HOME_ROWS_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .on_scroll_offset_state(|st: &mut AppState, at, tx| {
                    if !st.home_rows_scrolled(at.offset[1]) {
                        tx.live_only();
                    }
                })
                .child(rows),
        ),
    )
}

/// What a view without rows says, and where there are some.
fn empty_view(s: &AppState, count: Option<usize>, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.queue;
    let refreshing = ui.run.is_some() || ui.accounts.iter().any(|account| account.refreshing);
    let says = empty_view_sentence(
        refreshing,
        count,
        ui.accounts.iter().any(|account| account.error.is_some()),
        s.queue_view_shows_snoozed(),
    );
    let mut empty = col()
        .w_full()
        .grow(1.0)
        .padding(24.0)
        .gap(10.0)
        .items_center()
        .child(
            text(says)
                .key(HOME_EMPTY_KEY)
                .wrap()
                .font(theme.ui(kit))
                .color(theme.muted),
        );
    let elsewhere = ui
        .counts
        .iter()
        .enumerate()
        .filter_map(|(index, count)| Some((index, count.filter(|count| *count > 0)?)))
        .find(|(index, _)| *index != ui.view_index());
    if let Some((index, waiting)) = elsewhere
        && count == Some(0)
        && !refreshing
        && let Some((view, _)) = ui.views().get(index)
    {
        let label = format!("{} has {waiting}", clipped_line(&view.name, 40));
        empty = empty.child(
            row()
                .key(HOME_OTHER_VIEW_KEY)
                .role("button")
                .label(label.clone())
                .px(10.0)
                .py(4.0)
                .radius(6.0)
                .border(1.0, theme.border)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.select_review_queue_view(index))
                .child(text(label).font(theme.ui(kit)).color(theme.ink)),
        );
    }
    empty
}

/// The status bar's line while Home shows: how fresh the queue is, and the keys. An account's
/// error stands above the rows ([`home_note_key`]); here it would push the keys out.
pub(crate) fn home_status(s: &AppState) -> String {
    let back = match s.workspace {
        _ if s.home.shows_detail() => " · Esc back to the rows",
        Some(_) => " · Esc back to the review",
        None => "",
    };
    if s.home_place() == HomePlace::Repositories {
        return format!(
            "j/k move · Enter open · o open a folder · x remove from the list · # open a pull \
             request · ⌘K palette{back}"
        );
    }
    let noted = s.queue.accounts.iter().any(|a| a.error.is_some());
    let fresh = match s.queue.chosen() {
        Some(view) if !noted => format!(
            "Review Queue: {} · ",
            s.queue.queue.status_line(view, &s.clock)
        ),
        _ => String::new(),
    };
    let snooze = match s
        .home_selected()
        .is_some_and(|shown| s.queue.queue.snooze_of(&shown.row.item.key).is_some())
    {
        true => "u bring back",
        false => "z snooze",
    };
    format!(
        "{fresh}j/k move · Enter open · {snooze} · f filter · F filter menu · r refresh · [ ] views{back}"
    )
}
