//! The Review Queue page: the queue on the whole window, over Home or over a review that stays
//! open beneath it, in three panes. The views with their counts and the accounts on the left,
//! the filter line and the rows in the middle, and the details of the selected pull request on
//! the right, read from its host alone, so a pull request with no clone here can be looked at
//! before anything is fetched.
//!
//! The rows, the views, the filter and every word come from `review_queue_ui.rs` and
//! `glintdiff_core::review_queue`, the same as Home's section; this module adds the page, its
//! cursor and the details.
//!
//! - **The details are read off the UI thread.** [`DetailFetch`] reads one pull request at a
//!   time on a thread of its own, always the one selected last, and [`DetailCache`] keeps what
//!   it read, in memory only. Selecting a row asks only when the cache says it must; the pane
//!   shows what the row already knows meanwhile ([`DetailView`]). The view is built when the
//!   selection, the rows or an answer change, never in a frame.
//! - **A headless render never asks a host.** Like the queue, the details are fetched only by
//!   a state that has providers ([`AppState::with_review_queue`] or a test's
//!   [`AppState::with_review_queue_providers`]).
//! - **The page fits the window.** Below [`SIDEBAR_AUTO_WIDTH`] the views fold into a switcher
//!   above the rows unless the reviewer unfolded them (`⌘\` / `Ctrl+\`, or `⌘B` / `Ctrl+B`);
//!   below [`NARROW_WIDTH`] the rows and the details take turns, with a way back.
//! - **The review underneath is untouched.** Opening and closing the page keeps the review's
//!   scroll positions and drafts; opening a pull request from it goes through the same flow as
//!   a press on a row of Home, and the review it lands on is what shows once it is open.

use glintdiff_core::issues::StateCategory;
use glintdiff_core::review_queue::QueueItemKey;
use glintdiff_core::review_queue::detail::{
    CheckOutcome, DetailCache, DetailFetch, DetailRequest, DetailStatus, DetailView,
};
use glintdiff_core::review_queue::text::{clipped_line, one_line};
use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::description_ui;
use crate::focus_ui::Move;
use crate::links_ui::link_label;
use crate::markdown_ui;
use crate::review_queue_ui::{
    QUEUE_EDIT_VIEWS_KEY, QUEUE_FILTER_ERROR_KEY, QUEUE_FILTER_KEY, QUEUE_SAVE_VIEW_KEY,
    QUEUE_SAVE_VIEW_NOTICE_KEY, RowPlace, queue_button, queue_row, render_queue_off, row_height,
    save_view_card,
};
use crate::start_ui::{START_PAGE_KEY, snooze_question_key};
use crate::theme::GuiTheme;

/// Rune key of the page. It has the keyboard while it shows.
pub const QUEUE_PAGE_KEY: &str = "queue-page";
/// Rune key of the views on the left.
pub const QUEUE_PAGE_SIDEBAR_KEY: &str = "queue-page-sidebar";
/// Rune key of the button that folds and unfolds the views.
pub const QUEUE_PAGE_SIDEBAR_TOGGLE_KEY: &str = "queue-page-sidebar-toggle";
/// Rune key of the switcher that takes the place of the views while they are folded.
pub const QUEUE_PAGE_SWITCHER_KEY: &str = "queue-page-switcher";
/// Rune key of the rows and what is above them.
pub const QUEUE_PAGE_LIST_KEY: &str = "queue-page-list";
/// Rune key of the scrolling rows.
pub const QUEUE_PAGE_ROWS_KEY: &str = "queue-page-rows";
/// Rune key of what the list says when it has no rows.
pub const QUEUE_PAGE_EMPTY_KEY: &str = "queue-page-empty";
/// Rune key of the details of the selected pull request.
pub const QUEUE_PAGE_DETAIL_KEY: &str = "queue-page-detail";
/// Rune key of the scrolling part of the details, below their pinned head.
pub const QUEUE_PAGE_DETAIL_SCROLL_KEY: &str = "queue-page-detail-scroll";
/// Rune key of the button that shows the selected row's details in a narrow window.
pub const QUEUE_PAGE_DETAILS_KEY: &str = "queue-page-details";
/// Rune key of what the details say while they are not the latest.
pub const QUEUE_PAGE_DETAIL_STATUS_KEY: &str = "queue-page-detail-status";
/// Rune key of the details' Open button.
pub const QUEUE_PAGE_OPEN_KEY: &str = "queue-page-open";
/// Rune key of the details' Open in browser button.
pub const QUEUE_PAGE_BROWSER_KEY: &str = "queue-page-browser";
/// Rune key of the details' Snooze or Bring back button.
pub const QUEUE_PAGE_SNOOZE_KEY: &str = "queue-page-snooze";
/// Rune key of the button that goes back from the details to the rows in a narrow window.
pub const QUEUE_PAGE_BACK_KEY: &str = "queue-page-back";
/// Rune key of the button that closes the page.
pub const QUEUE_PAGE_CLOSE_KEY: &str = "queue-page-close";
/// Rune key of the button that refreshes the queue.
pub const QUEUE_PAGE_REFRESH_KEY: &str = "queue-page-refresh";

/// Below this width the views fold into a switcher above the rows, unless unfolded by hand.
pub const SIDEBAR_AUTO_WIDTH: f32 = 900.0;
/// Below this width the rows and the details take turns.
pub const NARROW_WIDTH: f32 = 560.0;
/// The width of the views on the left.
pub const SIDEBAR_WIDTH: f32 = 200.0;

/// At most this many characters of a sentence from a host stand in a part of the page that
/// does not scroll.
const MAX_SENTENCE_CHARS: usize = 300;

/// The key that opens the page, as the hints and the palette say it.
pub const QUEUE_PAGE_KEY_LABEL: &str = "Q";

/// The sidebar shortcut as this platform writes it.
pub const SIDEBAR_KEY_LABEL: &str = if cfg!(target_os = "macos") {
    "⌘\\"
} else {
    "Ctrl+\\"
};

/// Rune key of the page's row of the pull request `key`.
pub fn page_row_key(key: &QueueItemKey) -> String {
    format!(
        "queue-page-row-{}-{}-{}",
        key.host, key.repo_path, key.number
    )
}

/// Rune key of the Snooze or Bring back button on the page's row of `key`.
pub fn page_row_snooze_key(key: &QueueItemKey) -> String {
    format!("{}-snooze", page_row_key(key))
}

/// Rune key of the view at `index` among the views on the left.
pub fn page_view_key(index: usize) -> String {
    format!("queue-page-view-{index}")
}

/// The page's state, part of the window's queue.
#[derive(Default)]
pub struct QueuePage {
    /// The page shows.
    pub(crate) open: bool,
    /// The selected row, as its place among the rows of the chosen view.
    pub(crate) cursor: usize,
    /// Whether the views were folded (`false`) or unfolded (`true`) by hand; `None` follows
    /// the width of the window.
    pub(crate) sidebar: Option<bool>,
    /// How wide the page was laid out, in points: 0 before its first layout.
    pub(crate) width: f32,
    /// In a narrow window: the details show in place of the rows.
    pub(crate) showing_detail: bool,
    /// What was read about the pull requests asked about.
    pub(crate) details: DetailCache,
    /// The thread that reads them, once one was asked about.
    fetch: Option<DetailFetch>,
    /// The details of the selected row, built when they or the row change.
    pub(crate) detail: Option<DetailView>,
    /// The description of [`Self::detail`] cut at its alerts, for the renderer.
    document: markdown_ui::Document,
    /// Another view was chosen: the selection starts at its first row.
    view_changed: bool,
    /// Where the rows and the details are to be scrolled before the next frame.
    scroll: PageScroll,
}

/// The scrolling the page asks for when its rows or its selection change, applied where a
/// [`Tx`] is at hand ([`AppState::apply_queue_page_scroll`]).
#[derive(Default)]
struct PageScroll {
    /// The rows to their top: another view.
    rows_top: bool,
    /// The selected row into view: the rows changed under it.
    selection: bool,
    /// The selected row into view once the rows have been laid out: they mount at their top
    /// (the page opens again, or a narrow window brings them back), and a request made
    /// before their first layout lands short.
    selection_after_mount: bool,
    /// The details to their top: another pull request.
    detail_top: bool,
}

impl QueuePage {
    /// Whether the window is so narrow that the rows and the details take turns.
    pub fn narrow(&self) -> bool {
        self.width > 0.0 && self.width < NARROW_WIDTH
    }

    /// Whether the views show on the left: as unfolded or folded by hand, else whenever the
    /// window is wide enough. Never in a narrow window.
    pub fn sidebar_shown(&self) -> bool {
        if self.narrow() {
            return false;
        }
        self.sidebar
            .unwrap_or(self.width <= 0.0 || self.width >= SIDEBAR_AUTO_WIDTH)
    }
}

impl AppState {
    // ----- Showing the page ---------------------------------------------------------------

    /// Whether the queue is on screen: Home shows it, or the page does. Its runs belong to
    /// that time.
    pub(crate) fn queue_on_screen(&self) -> bool {
        self.shows_start_page() || self.queue.page.open
    }

    /// Whether something covers the review: Home or the page.
    pub(crate) fn covers_review(&self) -> bool {
        self.queue_on_screen()
    }

    /// The element whose keys are the queue's, where its fields hand the keyboard back.
    pub(crate) fn queue_keys_key(&self) -> &'static str {
        if self.queue.page.open {
            QUEUE_PAGE_KEY
        } else {
            START_PAGE_KEY
        }
    }

    /// `Q`, the title bar's button and the palette's "Review Queue": the page over whatever
    /// shows, with the selected row's details. Nothing underneath is closed.
    pub fn open_review_queue_page(&mut self) {
        if self.queue.page.open {
            self.pending_focus = Some(QUEUE_PAGE_KEY);
            return;
        }
        self.queue.page.open = true;
        self.queue.page.showing_detail = false;
        self.queue.snooze = None;
        self.cancel_save_queue_view();
        self.queue.save_view_notice = None;
        self.status_message = None;
        self.pending_focus = Some(QUEUE_PAGE_KEY);
        self.review_queue_home_shown();
        let last = self.queue.shown.len().saturating_sub(1);
        self.queue.page.cursor = self.queue.page.cursor.min(last);
        // The rows mount at their top: the selection is brought back into view.
        self.queue.page.scroll.selection_after_mount = true;
        self.sync_queue_detail();
    }

    /// `Esc`, `q` and the close button: back to what the page covered, as it was.
    pub fn close_review_queue_page(&mut self) {
        if !self.queue.page.open {
            return;
        }
        self.queue.page.open = false;
        self.queue.snooze = None;
        self.cancel_save_queue_view();
        self.queue.save_view_notice = None;
        self.queue_details_dropped();
        if !self.queue_on_screen() {
            self.stop_review_queue();
        } else if self.shows_start_page() {
            // Home shows a view of its own: it is asked for when stale, as opening Home asks.
            self.refresh_review_queue_view(false);
        }
        self.pending_focus = Some(if self.shows_start_page() {
            START_PAGE_KEY
        } else {
            let pane = self.focused_pane();
            self.pane_element_key(pane)
        });
    }

    /// Home over the page (the title bar's Home button, the palette's "Show Start Page"):
    /// Home comes first, so the queue stays on screen and its run on its way, forced or not,
    /// goes on.
    pub fn show_home_from_queue_page(&mut self) {
        if !self.start_page_open {
            self.toggle_start_page();
        }
        self.close_review_queue_page();
    }

    /// The title bar's button: the page, or back from it.
    pub fn toggle_review_queue_page(&mut self) {
        if self.queue.page.open {
            self.close_review_queue_page();
        } else {
            self.open_review_queue_page();
        }
    }

    /// `⌘\` / `Ctrl+\` (or `⌘B` / `Ctrl+B`) and the button: the views fold or unfold, and
    /// stay so whatever the width of the window.
    pub fn toggle_queue_sidebar(&mut self) {
        let shown = self.queue.page.sidebar_shown();
        self.queue.page.sidebar = Some(!shown);
    }

    /// The page was laid out `width` points wide.
    pub(crate) fn queue_page_laid_out(&mut self, width: f32) {
        let page = &mut self.queue.page;
        if (page.width - width).abs() < 0.5 {
            return;
        }
        page.width = width;
        if !page.narrow() {
            page.showing_detail = false;
        }
    }

    // ----- The selection ------------------------------------------------------------------

    /// The selected row, if the view has rows.
    pub fn queue_page_selected(&self) -> Option<&crate::review_queue_ui::ShownRow> {
        self.queue.shown.get(self.queue.page.cursor)
    }

    /// Selects the row at `index` and shows what is known about it, asking its host when the
    /// details are missing or older than the row.
    pub fn select_queue_page_row(&mut self, index: usize) {
        if index >= self.queue.shown.len() {
            return;
        }
        self.queue.page.cursor = index;
        self.sync_queue_detail();
    }

    /// In a narrow window: the details of the selected row in place of the rows.
    pub fn show_queue_page_detail(&mut self) {
        if self.queue.page.narrow() && self.queue_page_selected().is_some() {
            self.queue.page.showing_detail = true;
        }
    }

    /// `‹ Queue`: back from the details to the rows, which mount at their top, so the
    /// selection is brought back into view.
    pub fn show_queue_page_rows(&mut self) {
        let page = &mut self.queue.page;
        if page.showing_detail {
            page.showing_detail = false;
            page.scroll.selection_after_mount = true;
        }
    }

    /// Selects the row at `index` from outside the rows ("Next in Review Queue") and scrolls
    /// it into view.
    pub(crate) fn select_queue_page_row_in_view(&mut self, index: usize) {
        self.select_queue_page_row(index);
        let scroll = &mut self.queue.page.scroll;
        scroll.rows_top = false;
        scroll.selection = true;
    }

    fn move_queue_page_cursor(&mut self, step: Move, tx: &mut Tx) {
        let count = self.queue.shown.len();
        if count == 0 {
            return;
        }
        let page_rows = 10;
        let at = self.queue.page.cursor.min(count - 1);
        let to = match step {
            Move::Down => at + 1,
            Move::Up => at.saturating_sub(1),
            Move::Top => 0,
            Move::Bottom => count - 1,
            Move::PageDown | Move::HalfPageDown => at + page_rows,
            Move::PageUp | Move::HalfPageUp => at.saturating_sub(page_rows),
            Move::Left | Move::Right | Move::Activate => at,
        }
        .min(count - 1);
        self.select_queue_page_row(to);
        if let Some(shown) = self.queue.shown.get(to) {
            tx.scroll_into_view(page_row_key(&shown.row.item.key));
        }
    }

    /// The pull request the selected row is, before the rows are worked out again.
    pub(crate) fn queue_page_anchor(&self) -> Option<QueueItemKey> {
        self.queue_page_selected()
            .map(|shown| shown.row.item.key.clone())
    }

    /// The selection stays on the same pull request when the rows change, or on the row that
    /// took its place.
    pub(crate) fn restore_queue_page_anchor(&mut self, anchor: Option<QueueItemKey>) {
        let shown = &self.queue.shown;
        let page = &mut self.queue.page;
        if std::mem::take(&mut page.view_changed) {
            // Another view starts at its first row, scrolled to the top.
            page.cursor = 0;
            page.scroll.rows_top = true;
        } else {
            let at = anchor
                .and_then(|key| shown.iter().position(|row| row.row.item.key == key))
                .unwrap_or_else(|| page.cursor.min(shown.len().saturating_sub(1)));
            if at != page.cursor {
                page.scroll.selection = true;
            }
            page.cursor = at;
        }
        if shown.is_empty() {
            page.showing_detail = false;
        }
        self.sync_queue_detail();
    }

    /// Another view is about to be chosen while the page shows: it starts at its first row,
    /// and with the rows, which a narrow window may have put aside for the details.
    pub(crate) fn queue_page_view_changing(&mut self) {
        let page = &mut self.queue.page;
        if page.open {
            page.view_changed = true;
            page.showing_detail = false;
        }
    }

    /// Scrolls the rows and the details where the last change of the page asked for. Returns
    /// whether it asked for anything.
    pub(crate) fn apply_queue_page_scroll(&mut self, tx: &mut Tx) -> bool {
        let scroll = std::mem::take(&mut self.queue.page.scroll);
        if !self.queue.page.open {
            return false;
        }
        let mut asked = false;
        if scroll.rows_top {
            tx.scroll_to_instant(QUEUE_PAGE_ROWS_KEY, 0.0, 0.0);
            asked = true;
        } else if scroll.selection
            && let Some(shown) = self.queue_page_selected()
        {
            tx.scroll_into_view(page_row_key(&shown.row.item.key));
            asked = true;
        }
        if scroll.detail_top {
            tx.scroll_to_instant(QUEUE_PAGE_DETAIL_SCROLL_KEY, 0.0, 0.0);
            asked = true;
        }
        if scroll.selection_after_mount {
            // Asked at the next poll, after the frame that lays the rows out.
            self.queue.page.scroll.selection = true;
            asked = true;
        }
        asked
    }

    // ----- The details --------------------------------------------------------------------

    /// Asks for the selected row's details when the cache says they must be read, and builds
    /// what the pane shows again.
    pub(crate) fn sync_queue_detail(&mut self) {
        if !self.queue.page.open {
            return;
        }
        let Some(row) = self.queue_page_selected().map(|shown| shown.row.clone()) else {
            self.queue.page.detail = None;
            self.queue.page.document = markdown_ui::Document::default();
            return;
        };
        let now = self.clock.now();
        if self.review_queue_enabled()
            && self.queue.providers.is_some()
            && self.queue.page.details.wants(&row, now)
        {
            self.request_queue_detail(&row);
        }
        self.rebuild_queue_detail();
    }

    fn request_queue_detail(&mut self, row: &glintdiff_core::review_queue::QueueRow) {
        let Some(providers) = self.queue.providers.clone() else {
            return;
        };
        let waker = self.repository.waker();
        let config = self.app_config.clone();
        let waits = self.background.waits();
        let now = self.clock.now();
        let page = &mut self.queue.page;
        // A fetch that ended since the last poll answers what it left and makes way for a new
        // one, so this request is not answered with its end.
        if let Some(gone) = page.fetch.take_if(|fetch| !fetch.is_alive()) {
            for answer in gone.poll() {
                page.details.apply(answer, now);
            }
        }
        let fetch = page
            .fetch
            .get_or_insert_with(|| DetailFetch::start(move || providers(&config), waker));
        page.details.mark_loading(row);
        fetch.request(DetailRequest {
            key: row.item.key.clone(),
            node_id: row.item.node_id.clone(),
        });
        if !waits {
            return;
        }
        // A state that waits for its answers (a test) has this one when the call returns.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let key = &row.item.key;
        loop {
            let now = self.clock.now();
            let page = &mut self.queue.page;
            let Some(fetch) = &page.fetch else {
                break;
            };
            // Read before the answers: once it is gone, `poll` answers what it left.
            let alive = fetch.is_alive();
            for answer in fetch.poll() {
                page.details.apply(answer, now);
            }
            if !alive {
                page.fetch = None;
            }
            let loading = page.details.get(key).is_some_and(|entry| entry.loading);
            if !loading || std::time::Instant::now() > deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.share_host_holds();
    }

    /// The details the page is reading, while it shows: the selected row's when they are on
    /// their way, else another's.
    pub(crate) fn queue_detail_activity(&self) -> Option<glintdiff_core::activity::Activity> {
        let page = &self.queue.page;
        if !page.open {
            return None;
        }
        let selected = self
            .queue_page_selected()
            .map(|shown| &shown.row.item.key)
            .filter(|key| page.details.get(key).is_some_and(|entry| entry.loading));
        let key = selected.or_else(|| {
            page.details
                .loading()
                .min_by(|a, b| (&a.repo_path, a.number).cmp(&(&b.repo_path, b.number)))
        })?;
        Some(glintdiff_core::activity::Activity::reading_details(
            &format!("{}#{}", key.repo_path, key.number),
        ))
    }

    /// Tells the link cards about a host the details found out of reach, and the details
    /// about one the link cards found signed out or out of reach ([`glintdiff_core::link_preview::HostHold`]).
    /// Returns whether a hold went either way, which can change what the details or a card
    /// say.
    pub(crate) fn share_host_holds(&mut self) -> bool {
        let to_details = self.link_card.previews.take_holds();
        let wall = self.clock.now();
        for hold in &to_details {
            self.queue.page.details.hold(hold, wall);
        }
        let to_cards = self.queue.page.details.take_holds();
        let now = std::time::Instant::now();
        for hold in &to_cards {
            self.link_card.previews.hold(hold, now);
        }
        if !to_details.is_empty() && self.queue.page.open {
            self.rebuild_queue_detail();
        }
        !to_details.is_empty() || !to_cards.is_empty()
    }

    fn rebuild_queue_detail(&mut self) {
        let now = self.clock.now();
        let detail = self.queue_page_selected().map(|shown| {
            DetailView::build(&shown.row, &self.queue.page.details, &shown.viewer, now)
        });
        let page = &mut self.queue.page;
        let old_key = page.detail.as_ref().map(|d| &d.key);
        if detail.as_ref().map(|d| &d.key) != old_key {
            page.scroll.detail_top = true;
        }
        let same_text = match (&page.detail, &detail) {
            (Some(old), Some(new)) => old.description == new.description,
            (None, None) => true,
            _ => false,
        };
        if !same_text {
            page.document = detail
                .as_ref()
                .map(|detail| description_ui::document_of(&detail.description))
                .unwrap_or_default();
        }
        page.detail = detail;
    }

    /// Takes the answers that arrived. Returns whether the details shown changed.
    pub(crate) fn poll_queue_details(&mut self) -> bool {
        let page = &mut self.queue.page;
        let Some(fetch) = &page.fetch else {
            return false;
        };
        // Read before the answers: a fetch seen gone here has answered, in this `poll`,
        // every request it left, and the next one starts a new thread.
        let alive = fetch.is_alive();
        let answers = fetch.poll();
        if !alive {
            page.fetch = None;
        }
        if answers.is_empty() {
            return false;
        }
        let now = self.clock.now();
        for answer in answers {
            page.details.apply(answer, now);
        }
        self.sync_queue_detail();
        true
    }

    /// The `[github]` settings changed: what failed may work now. The fetch is dropped,
    /// since it builds its providers from the settings it started with, and the next request
    /// starts one with the settings as saved.
    pub(crate) fn queue_details_reset(&mut self) {
        let page = &mut self.queue.page;
        page.fetch = None;
        page.details.cancel_loading();
        page.details.forget_failures();
        self.sync_queue_detail();
    }

    /// The page closed or the queue was turned off: the request on its way is dropped. What
    /// was read stays in memory for the next time.
    pub(crate) fn queue_details_dropped(&mut self) {
        let enabled = self.review_queue_enabled();
        let page = &mut self.queue.page;
        page.fetch = None;
        page.details.cancel_loading();
        if !enabled {
            page.details = DetailCache::default();
            page.detail = None;
            page.document = markdown_ui::Document::default();
        }
    }

    /// For the scenes of the page: the queue of `scene` on the page over the review, with the
    /// row `selected` selected and its details read, or on their way with `loading`. No host
    /// is asked.
    pub(crate) fn queue_page_scene(
        &mut self,
        scene: crate::review_queue_ui::QueueScene,
        selected: usize,
        loading: bool,
        sidebar: Option<bool>,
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
        self.queue.page.details =
            glintdiff_core::review_queue::sample::sample_details(&rows, loading);
        self.queue.page.open = true;
        self.queue.page.sidebar = sidebar;
        self.queue.page.cursor = selected.min(rows.len().saturating_sub(1));
        self.rebuild_queue_detail();
    }
}

/// Keys of the page: `j` / `k` and the arrows move the selection, `Enter` opens it, `o` opens
/// it in the browser, `[` and `]` (`Tab` and `Shift-Tab`) choose the view, `f` the filter,
/// `r` refreshes, `z` / `u` snooze and bring back, `N` opens the next row, `S` saves the
/// filter as a view and `E` edits the views; `⌘\` / `Ctrl+\` (or `⌘B` / `Ctrl+B`) folds the
/// views. In a narrow window `l` / `→` shows the details and `h` / `←` the rows again. `Esc`
/// and `q` close the page.
pub fn queue_page_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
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
            s.toggle_queue_sidebar();
            return true;
        }
    }
    if e.mods.alt || e.mods.cmd || e.mods.ctrl {
        // `Ctrl-d` / `Ctrl-u` move a half page, as everywhere else.
        if let Some(step) = Move::from_event(e) {
            s.move_queue_page_cursor(step, tx);
            return true;
        }
        return false;
    }
    if e.key == Key::Escape {
        if s.queue.save_view.is_some() {
            s.cancel_save_queue_view();
        } else if s.queue.page.showing_detail {
            s.show_queue_page_rows();
        } else {
            s.close_review_queue_page();
        }
        return true;
    }
    if !s.review_queue_enabled() {
        return match &e.key {
            Key::Enter => {
                s.turn_on_review_queue();
                true
            }
            Key::Text(t) if t == "q" || t == "Q" => {
                s.close_review_queue_page();
                true
            }
            _ => false,
        };
    }
    if e.key == Key::Tab {
        s.step_review_queue_view(!e.mods.shift);
        return true;
    }
    if let Some(step) = Move::from_event(e) {
        match step {
            Move::Activate => {
                if let Some(key) = s.queue_page_selected().map(|r| r.row.item.key.clone()) {
                    s.open_review_queue_row(&key);
                    focus_prompt(s, tx);
                }
            }
            Move::Right => s.show_queue_page_detail(),
            Move::Left => s.show_queue_page_rows(),
            step => s.move_queue_page_cursor(step, tx),
        }
        return true;
    }
    let Key::Text(t) = &e.key else {
        return false;
    };
    match t.as_str() {
        "q" | "Q" => s.close_review_queue_page(),
        "r" => s.refresh_review_queue(),
        "[" | "]" => s.step_review_queue_view(t == "]"),
        "f" | "/" => {
            // The filter is with the rows, which a narrow window may have put aside.
            s.show_queue_page_rows();
            tx.focus_when_shown(QUEUE_FILTER_KEY, false);
            s.pending_focus = None;
        }
        "o" => {
            if let Some(url) = s.queue.page.detail.as_ref().map(|d| d.url.clone())
                && !url.is_empty()
            {
                s.open_link(&url, tx);
            }
        }
        "z" | "u" => match s.queue_page_selected().map(|r| r.row.item.key.clone()) {
            Some(key) if t == "z" => s.ask_snooze_review_queue_row(&key),
            Some(key) => s.unsnooze_review_queue_row(&key),
            None => {
                s.status_message = Some("The view has no pull request to snooze.".to_string());
            }
        },
        "N" => {
            s.next_in_review_queue();
            focus_prompt(s, tx);
        }
        "S" => {
            s.show_queue_page_rows();
            s.begin_save_queue_view();
        }
        "E" => s.edit_queue_views(),
        "T" => s.cycle_theme(true),
        _ => return false,
    }
    true
}

/// Puts the keyboard in the "Open pull request" prompt when a key just opened it.
fn focus_prompt(s: &mut AppState, tx: &mut Tx) {
    if s.open_pr.open {
        tx.focus_when_shown(crate::OPEN_PR_INPUT_KEY, false);
        s.pending_focus = None;
    }
}

// ----- Layout --------------------------------------------------------------------------------

/// The page.
pub fn render_queue_page(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> El {
    let page = &s.queue.page;
    let mut body = row().key("queue-page-body").w_full().grow(1.0).min_h(0.0);
    if !s.review_queue_enabled() {
        body = body.child(
            col()
                .w_full()
                .padding(24.0)
                .items_center()
                .child(col().w(560.0).child(render_queue_off(s, theme, kit))),
        );
    } else if page.narrow() {
        body = body.child(if page.showing_detail {
            render_detail(s, theme, kit, syn, true)
        } else {
            render_list(s, theme, kit)
        });
    } else {
        if page.sidebar_shown() {
            body = body.child(render_sidebar(s, theme, kit));
        }
        let detail_width = if page.width > 0.0 {
            (page.width * 0.4).clamp(320.0, 560.0)
        } else {
            440.0
        };
        body = body.child(render_list(s, theme, kit)).child(
            col()
                .w(detail_width)
                .h_full()
                .min_h(0.0)
                .border_sides([0.0, 0.0, 0.0, 1.0], theme.border)
                .child(render_detail(s, theme, kit, syn, false)),
        );
    }

    col()
        .key(QUEUE_PAGE_KEY)
        .role("group")
        .label("Review Queue")
        .focusable(true)
        .no_focus_ring()
        .on_key(crate::handle_key)
        .on_layout(|st: &mut AppState, [_, _, w, _]| st.queue_page_laid_out(w))
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme.bg)
        .child(body)
}

/// The views with their counts, Save as view and Edit views, and the accounts.
fn render_sidebar(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.queue;
    let chosen = ui.view_index();
    let mut views = col().w_full().gap(2.0);
    for (index, (view, _)) in ui.views().iter().enumerate() {
        let on = index == chosen;
        let name = clipped_line(&view.name, 40);
        let count = ui
            .counts
            .get(index)
            .copied()
            .flatten()
            .map(|count| count.to_string())
            .unwrap_or_default();
        views = views.child(
            row()
                .key(page_view_key(index))
                .role("tab")
                .label(if count.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {count}")
                })
                .checked(on)
                .w_full()
                .px(8.0)
                .py(5.0)
                .gap(6.0)
                .radius(5.0)
                .center_y()
                .fill(if on { theme.selected_bg } else { theme.panel })
                .on_press(move |st: &mut AppState| st.select_review_queue_view(index))
                .child(
                    text(name)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(if on { theme.accent } else { theme.ink }),
                )
                .child(text(count).font(theme.mono_small(kit)).color(theme.muted)),
        );
    }

    let mut accounts = col().w_full().gap(4.0);
    for account in &ui.accounts {
        let who = match &account.login {
            Some(login) => format!("@{} · {}", one_line(login), one_line(&account.host)),
            None => one_line(&account.host),
        };
        accounts = accounts.child(
            text(who)
                .truncate()
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        );
        if let Some(error) = &account.error {
            accounts = accounts.child(
                text(clipped_line(&error.to_string(), MAX_SENTENCE_CHARS))
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.warn),
            );
        }
    }

    col()
        .key(QUEUE_PAGE_SIDEBAR_KEY)
        .w(SIDEBAR_WIDTH)
        .h_full()
        .min_h(0.0)
        .padding(10.0)
        .gap(8.0)
        .fill(theme.bar)
        .border_sides([0.0, 0.0, 0.0, 1.0], theme.border)
        .child(
            text("VIEWS")
                .font(theme.section_heading(kit))
                .color(theme.muted),
        )
        .child(
            kit.scroll_bar(
                col()
                    .key("queue-page-views-scroll")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(views),
            ),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(queue_button(
                    "queue-page-new-view",
                    "+ New view",
                    "Keep the view with the filter as a view of its own (S)",
                    theme,
                    kit,
                    |st| st.begin_save_queue_view(),
                ))
                .child(queue_button(
                    QUEUE_EDIT_VIEWS_KEY,
                    "Edit views",
                    "Add, rename, reorder and remove views in Settings (E)",
                    theme,
                    kit,
                    |st| st.edit_queue_views(),
                )),
        )
        .child(
            col()
                .key("queue-page-accounts")
                .w_full()
                .pt(8.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
                .child(accounts),
        )
}

/// A small square button of the page's header.
fn header_button(
    key: &'static str,
    label: &'static str,
    help: String,
    glyph: &'static str,
    theme: &GuiTheme,
    kit: &Kit,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .help(help)
        .px(8.0)
        .py(3.0)
        .radius(5.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .on_press(on_press)
        .child(
            text(glyph)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
}

/// The filter line, the status, and the rows of the chosen view.
fn render_list(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.queue;
    let page = &ui.page;
    let chosen = ui.view_index();
    let view_name = ui
        .views()
        .get(chosen)
        .map(|(view, _)| clipped_line(&view.name, 40))
        .unwrap_or_default();
    let count = ui.counts.get(chosen).copied().flatten();

    let mut header = row().w_full().gap(8.0).center_y();
    if !page.narrow() {
        header = header.child(header_button(
            QUEUE_PAGE_SIDEBAR_TOGGLE_KEY,
            if page.sidebar_shown() {
                "Hide the views"
            } else {
                "Show the views"
            },
            format!("Views ({SIDEBAR_KEY_LABEL})"),
            "☰",
            theme,
            kit,
            |st| st.toggle_queue_sidebar(),
        ));
    }
    if page.narrow() && page.detail.is_some() {
        // A press on a row selects it; the details take the rows' place from here.
        header = header.child(header_button(
            QUEUE_PAGE_DETAILS_KEY,
            "Show the details",
            "The selected pull request's details (→)".to_string(),
            "Details ›",
            theme,
            kit,
            |st| st.show_queue_page_detail(),
        ));
    }
    if page.sidebar_shown() {
        header = header.child(
            text(view_name)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        );
    } else {
        // The views are folded: the chosen one names itself and steps to the next.
        let label = match count {
            Some(count) => format!("{view_name} {count} ▾"),
            None => format!("{view_name} ▾"),
        };
        header = header.child(
            row()
                .key(QUEUE_PAGE_SWITCHER_KEY)
                .role("button")
                .label(format!("View: {view_name}"))
                .help("The next view ([ and ] change it)")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(theme.selected_bg)
                .border(1.0, theme.accent)
                .on_press(|st: &mut AppState| st.step_review_queue_view(true))
                .child(text(label).font(theme.small(kit)).color(theme.accent)),
        );
    }
    let status = ui
        .chosen()
        .map(|view| ui.queue.status_line(view, &s.clock))
        .unwrap_or_default();
    header = header.child(el().grow(1.0));
    // The run on its way: what it asks, and how many rows it has enriched.
    if let Some(activity) = ui.queue.activity() {
        header = header.child(crate::activity_ui::indicator(
            crate::activity_ui::QUEUE_PAGE_ACTIVITY_KEY,
            &activity,
            0,
            theme,
            kit,
        ));
    }
    header = header
        .child(
            text(status)
                .truncate()
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.muted),
        )
        .child(header_button(
            QUEUE_PAGE_REFRESH_KEY,
            "Refresh the Review Queue",
            "Refresh (r)".to_string(),
            "↻",
            theme,
            kit,
            |st| st.refresh_review_queue(),
        ))
        .child(header_button(
            QUEUE_PAGE_CLOSE_KEY,
            "Close the Review Queue",
            "Back (Esc)".to_string(),
            "✕",
            theme,
            kit,
            |st| st.close_review_queue_page(),
        ));

    let filter = TextInput::new(&ui.filter)
        .label("Filter the Review Queue")
        .placeholder("Filter: words, author:, repo:, ci:failing, threads:unresolved… (f)")
        .width(None)
        .invalid(ui.filter_error.is_some())
        .on_edit(|st: &mut AppState| &mut st.queue.filter)
        .on_change(|st: &mut AppState, _| st.queue_filter_edited())
        .on_submit(|_: &mut AppState, tx: &mut Tx| tx.focus_when_shown(QUEUE_PAGE_KEY, false))
        .build(kit);

    let mut list = col()
        .key(QUEUE_PAGE_LIST_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .child(header)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    col()
                        .key(QUEUE_FILTER_KEY)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(filter),
                )
                .child(queue_button(
                    QUEUE_SAVE_VIEW_KEY,
                    glintdiff_core::review_queue::view_settings::SAVE_AS_VIEW,
                    "Keep the view with the filter as a view of its own (S)",
                    theme,
                    kit,
                    |st| st.begin_save_queue_view(),
                )),
        );
    if let Some(notice) = ui.save_view_notice {
        list = list.child(
            text(notice)
                .key(QUEUE_SAVE_VIEW_NOTICE_KEY)
                .wrap()
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }
    if let Some(form) = &ui.save_view {
        list = list.child(save_view_card(s, form, theme, kit));
    }
    if let Some(error) = &ui.filter_error {
        list = list.child(
            text(error.clone())
                .key(QUEUE_FILTER_ERROR_KEY)
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }
    // The accounts' errors stand above the rows here while the views, which say them too,
    // are folded.
    if !page.sidebar_shown() {
        for account in &ui.accounts {
            if let Some(error) = &account.error {
                list = list.child(
                    text(clipped_line(&error.to_string(), MAX_SENTENCE_CHARS))
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.warn),
                );
            }
        }
    }

    if ui.shown.is_empty() {
        let refreshing = ui.accounts.iter().any(|account| account.refreshing) || ui.run.is_some();
        let says = glintdiff_core::review_queue::text::empty_view_sentence(
            refreshing,
            count,
            ui.accounts.iter().any(|account| account.error.is_some()),
            s.queue_view_shows_snoozed(),
        );
        return list.child(
            text(says)
                .key(QUEUE_PAGE_EMPTY_KEY)
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }

    let height = row_height(theme);
    let selected = page.cursor;
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let rows = col()
        .w_full()
        .gap(0.0)
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            ui.shown.len(),
            height,
            |st: &AppState, index| match st.queue.shown.get(index) {
                Some(shown) => std::borrow::Cow::Owned(page_row_key(&shown.row.item.key)),
                None => std::borrow::Cow::Borrowed(""),
            },
            move |st: &AppState, index| {
                queue_row(
                    st,
                    index,
                    selected == index,
                    RowPlace::Page,
                    height,
                    &row_theme,
                    &row_kit,
                )
            },
        )
        .virtual_rows_version((ui.revision, selected));
    list.child(
        kit.scroll_bar(
            col()
                .key(QUEUE_PAGE_ROWS_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .radius(8.0)
                .border(1.0, theme.border_subtle)
                .clip_rounded(8.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        ),
    )
}

/// The colour of a state's category.
fn state_color(category: StateCategory, theme: &GuiTheme) -> rune::Color {
    match category {
        StateCategory::Open | StateCategory::Started => theme.good,
        StateCategory::Done => theme.accent,
        StateCategory::Canceled => theme.crit,
        StateCategory::Unknown => theme.muted,
    }
}

/// A heading of the details.
fn heading(label: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    text(label)
        .font(theme.section_heading(kit))
        .color(theme.muted)
}

/// The details of the selected pull request: its header and actions, pinned, and below them
/// what it is, who reviews it, its checks, the issues it is about and its description.
fn render_detail(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme, narrow: bool) -> El {
    let page = &s.queue.page;
    let mut pane = col()
        .key(QUEUE_PAGE_DETAIL_KEY)
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme.panel);
    if narrow {
        pane = pane.child(
            row().w_full().px(12.0).pt(10.0).child(
                row()
                    .key(QUEUE_PAGE_BACK_KEY)
                    .role("button")
                    .label("Back to the queue")
                    .help("Back to the rows (Esc)")
                    .px(8.0)
                    .py(3.0)
                    .radius(5.0)
                    .fill(theme.bg)
                    .border(1.0, theme.border_subtle)
                    .on_press(|st: &mut AppState| st.show_queue_page_rows())
                    .child(text("‹ Queue").font(theme.small(kit)).color(theme.accent)),
            ),
        );
    }
    let Some(detail) = &page.detail else {
        return pane.child(
            col().w_full().padding(16.0).child(
                text("Select a pull request to see its details.")
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.muted),
            ),
        );
    };
    let small = theme.small(kit);

    // The header and the actions stay in place while the rest scrolls.
    let mut head = col()
        .w_full()
        .padding(14.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    link_label(one_line(&detail.label), Some(&detail.url), theme)
                        .font(theme.mono_small(kit))
                        .color(theme.ink_secondary),
                )
                .child(
                    row()
                        .px(6.0)
                        .radius(4.0)
                        .border(1.0, state_color(detail.state.category, theme))
                        .child(
                            text(one_line(detail.state.label()))
                                .font(small)
                                .color(state_color(detail.state.category, theme)),
                        ),
                ),
        )
        .child(
            text(clipped_line(&detail.title, 200))
                .key("queue-page-detail-title")
                .wrap()
                .font(theme.ui_semibold(kit))
                .color(theme.ink)
                .selectable(true),
        )
        .child(
            text(format!(
                "@{} · {} · updated {}",
                clipped_line(&detail.author, 40),
                clipped_line(&detail.branches, 120),
                s.clock.short(detail.updated_at)
            ))
            .wrap()
            .font(small)
            .color(theme.ink_secondary),
        );
    if let Some(sentence) = detail.status_sentence() {
        let color = match detail.status {
            DetailStatus::Outdated(_) | DetailStatus::Unavailable(_) => theme.warn,
            _ => theme.muted,
        };
        let said = text(sentence.clone())
            .key(QUEUE_PAGE_DETAIL_STATUS_KEY)
            .wrap()
            .grow(1.0)
            .min_w(0.0)
            .font(small)
            .color(color);
        // While they are read, the loader every other external call shows beside it.
        let line = match (&detail.status, s.queue_detail_activity()) {
            (DetailStatus::Loading | DetailStatus::Refreshing, Some(activity)) => row()
                .w_full()
                .gap(6.0)
                .center_y()
                .role("status")
                .label(sentence)
                .child(crate::activity_ui::mark(&activity, theme, kit))
                .child(said),
            _ => row().w_full().child(said),
        };
        head = head.child(line);
    }
    let key = detail.key.clone();
    let snoozed = s.queue.queue.snooze_of(&key).is_some();
    let mut actions = row().w_full().gap(8.0).center_y().child(
        row()
            .key(QUEUE_PAGE_OPEN_KEY)
            .role("button")
            .label(format!("Open {}", detail.label))
            .help("Open it for review in its clone (Enter)")
            .px(12.0)
            .py(4.0)
            .radius(5.0)
            .fill(theme.accent)
            .on_press({
                let key = key.clone();
                move |st: &mut AppState| st.open_review_queue_row(&key)
            })
            .child(text("Open").font(small).color(theme.on_accent)),
    );
    if !detail.url.is_empty() {
        let url = detail.url.clone();
        actions = actions.child(
            row()
                .key(QUEUE_PAGE_BROWSER_KEY)
                .role("button")
                .label("Open in browser")
                .help("Open it on its host (o)")
                .px(10.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.bg)
                .border(1.0, theme.border_subtle)
                .on_press(move |st: &mut AppState, tx: &mut Tx| st.open_link(&url, tx))
                .child(text("Open in browser").font(small).color(theme.ink)),
        );
    }
    actions = actions.child(
        row()
            .key(QUEUE_PAGE_SNOOZE_KEY)
            .role("button")
            .label(if snoozed { "Bring back" } else { "Snooze" })
            .help(if snoozed {
                "Back into its views (u)"
            } else {
                "Hide it until it changes or until tomorrow (z)"
            })
            .px(10.0)
            .py(4.0)
            .radius(5.0)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .on_press(move |st: &mut AppState| {
                if snoozed {
                    st.unsnooze_review_queue_row(&key);
                } else {
                    st.ask_snooze_review_queue_row(&key);
                }
            })
            .child(
                text(if snoozed { "Bring back" } else { "Snooze" })
                    .font(small)
                    .color(theme.ink),
            ),
    );
    head = head.child(actions);

    // What it is.
    let fact = |label: &'static str, value: String| {
        row()
            .w_full()
            .gap(8.0)
            .child(text(label).w(96.0).font(small).color(theme.muted))
            .child(
                text(value)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0)
                    .font(small)
                    .color(theme.ink),
            )
    };
    let mut facts = col().key("queue-page-detail-facts").w_full().gap(4.0);
    if !detail.why.is_empty() {
        facts = facts.child(fact("Why you", detail.why.clone()));
    }
    if !detail.size.is_empty() {
        facts = facts.child(fact("Size", detail.size.clone()));
    }
    facts = facts
        .child(fact("Checks", detail.checks.clone()))
        .child(fact("Threads", detail.threads.clone()));
    if let Some(local) = &detail.local {
        facts = facts.child(fact("Here", local.clone()));
    }
    if !detail.labels.is_empty() {
        facts = facts.child(fact("Labels", detail.labels.join(", ")));
    }

    let mut body = col().w_full().padding(14.0).gap(12.0).child(facts);

    // Who reviews it.
    if detail.decision.is_some() || !detail.reviewers.is_empty() {
        let mut reviews = col()
            .key("queue-page-detail-reviewers")
            .w_full()
            .gap(4.0)
            .child(heading("REVIEWS", theme, kit));
        if let Some(decision) = detail.decision {
            reviews = reviews.child(text(decision).font(small).color(theme.ink));
        }
        for reviewer in &detail.reviewers {
            reviews = reviews.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        text(reviewer.name.clone())
                            .truncate()
                            .min_w(0.0)
                            .font(small)
                            .color(theme.ink),
                    )
                    .child(
                        text(reviewer.status.clone())
                            .font(small)
                            .color(theme.ink_secondary),
                    ),
            );
        }
        body = body.child(reviews);
    }

    // The checks of its head commit.
    if !detail.check_lines.is_empty() {
        let mut checks = col()
            .key("queue-page-detail-checks")
            .w_full()
            .gap(3.0)
            .child(heading("CHECKS", theme, kit));
        for check in &detail.check_lines {
            let (glyph, color) = match check.outcome {
                CheckOutcome::Passed => ("✓", theme.good),
                CheckOutcome::Failed => ("✗", theme.crit),
                CheckOutcome::Pending => ("•", theme.warn),
                CheckOutcome::Neutral => ("–", theme.muted),
            };
            checks = checks.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(text(glyph).font(theme.mono_small(kit)).color(color))
                    .child(
                        text(check.name.clone())
                            .truncate()
                            .min_w(0.0)
                            .font(small)
                            .color(theme.ink),
                    ),
            );
        }
        body = body.child(checks);
    }

    // The issues it closes or names.
    if !detail.linked_issues.is_empty() {
        let mut issues = col()
            .key("queue-page-detail-issues")
            .w_full()
            .gap(3.0)
            .child(heading("ISSUES", theme, kit));
        for issue in &detail.linked_issues {
            let mut line = row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    row().px(5.0).radius(4.0).fill(theme.hunk_bg).child(
                        text(issue.badge.clone())
                            .font(theme.mono_small(kit))
                            .color(theme.hunk_fg),
                    ),
                )
                .child(
                    link_label(issue.display_key.clone(), issue.url.as_deref(), theme)
                        .font(small)
                        .color(theme.ink),
                );
            if let Some(title) = &issue.title {
                line = line.child(
                    text(title.clone())
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .font(small)
                        .color(theme.ink_secondary),
                );
            }
            if let Some(state) = &issue.state {
                line = line.child(
                    text(one_line(state.label()))
                        .font(small)
                        .color(state_color(state.category, theme)),
                );
            }
            issues = issues.child(line);
        }
        body = body.child(issues);
    }

    for note in &detail.notes {
        body = body.child(text(*note).wrap().font(small).color(theme.muted));
    }

    // The description, as the host wrote it, prepared.
    if let Some(description) = description_ui::render_description(
        &detail.description,
        &page.document,
        "queue-page-description",
        theme,
        kit,
        syn,
    ) {
        body = body.child(
            col()
                .w_full()
                .gap(4.0)
                .child(heading("DESCRIPTION", theme, kit))
                .child(description),
        );
    }

    pane.child(head).child(
        kit.scroll_bar(
            col()
                .key(QUEUE_PAGE_DETAIL_SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(body),
        ),
    )
}
