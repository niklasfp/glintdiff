//! The start page, Home: what the window shows while no repository is open, and over a review
//! from the strip's Home button. A summary at the top (what waits in the Review Queue,
//! reviews under way, and Open Repository, Open Pull Request and Review Queue), then two
//! cards side by side, or one above the other in a narrow window: Suggested reviews, the first
//! rows of one view of the Review Queue (`review_queue_ui.rs`), and the repositories opened
//! before, each with what can be said about it without opening its review.
//!
//! The list and what is said about a repository are `glintdiff_core::recent`; this module
//! holds the page's state and lays it out with Rune.
//!
//! - **Nothing is invented.** A row shows the folder, the branch it is on and a line from its
//!   review database, or that the folder is gone. A repository that has no review yet has no
//!   such line.
//! - **Nothing is read on the UI thread and nothing is fetched.** The repositories are looked
//!   at on a thread of their own (`GlanceRun`), read-only, and a row is laid out with room
//!   for what arrives, so no row moves when it does. Only Open Pull Request and the Review
//!   Queue use the network: the first once the reviewer has asked for a pull request, the
//!   second once the reviewer has turned it on.
//! - **The list is the window's.** A headless render and a test never read or write the list
//!   of whoever runs them: a state keeps one only after [`AppState::with_recent_repositories`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::Utc;
use glintdiff_core::recent::{
    GlanceRun, RecentRepositories, RecentRepository, RepositoryGlance, repository_name,
};
use glintdiff_core::review_queue::SnoozeUntil;
use glintdiff_core::review_queue::text::{clipped_line, one_line};
use glintdiff_core::store::ReviewGlance;
use rune::{El, Icon, Key, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use crate::focus_ui::Move;
use crate::repository_ui::{OPEN_REPOSITORY_KEY_LABEL, PALETTE_KEY_LABEL, SETTINGS_KEY_LABEL};
use crate::review_queue_ui::{
    QUEUE_SECTION_KEY, QUEUE_STATUS_KEY, home_card, queue_row_key, render_queue_off,
    render_suggested_reviews,
};
use crate::theme::GuiTheme;
use crate::{AppState, OPEN_PR_INPUT_KEY, PALETTE_INPUT_KEY};

/// Rune key of the start page. It has the keyboard while it shows.
pub const START_PAGE_KEY: &str = "start-page";
/// Rune key of the Open Repository button.
pub const START_OPEN_REPOSITORY_KEY: &str = "start-open-repository";
/// Rune key of the Open Pull Request button.
pub const START_OPEN_PULL_REQUEST_KEY: &str = "start-open-pull-request";
/// Rune key of the button that opens the Review Queue page.
pub const START_QUEUE_PAGE_KEY: &str = "start-queue-page";
/// Rune key of the summary at the top of the page.
pub const START_SUMMARY_KEY: &str = "start-summary";
/// Rune key of the summary's figure of the rows Suggested reviews come from.
pub const START_WAITING_KEY: &str = "start-stat-waiting";
/// Rune key of the summary's figure of the pull requests changed since they were opened.
pub const START_CHANGED_KEY: &str = "start-stat-changed";
/// Rune key of the summary's figure of the recent repositories with a review under way.
pub const START_UNDER_WAY_KEY: &str = "start-stat-under-way";
/// Rune key of the line that says whose queue it is and how fresh.
pub const START_FRESHNESS_KEY: &str = "start-freshness";
/// Rune key of the row that holds the two cards side by side.
pub const START_COLUMNS_KEY: &str = "start-columns";
/// Rune key of the button that returns from the start page to the review still open.
pub const START_BACK_KEY: &str = "start-back-to-review";
/// Rune key of the list of repositories opened before.
pub const START_RECENT_LIST_KEY: &str = "start-recent";
/// Rune key of what the page says in place of the list when there is none.
pub const START_RECENT_EMPTY_KEY: &str = "start-recent-empty";

/// From this width of the page on, the cards stand side by side.
pub const HOME_COLUMNS_WIDTH: f32 = 860.0;
/// The widest the page's content grows.
const HOME_MAX_WIDTH: f32 = 1180.0;

/// The command that starts the app on a repository.
pub const OPEN_REPOSITORY_COMMAND: &str = "glintdiff-gui --repo <path>";

/// Rune key of the row of the recent repository at `index`.
pub fn recent_row_key(index: usize) -> String {
    format!("start-recent-{index}")
}

/// Rune key of the button that takes the recent repository at `index` out of the list.
pub fn recent_remove_key(index: usize) -> String {
    format!("start-recent-remove-{index}")
}

/// Rune key of the folder name on the recent repository at `index`.
pub fn recent_name_key(index: usize) -> String {
    format!("start-recent-name-{index}")
}

/// Rune key of the branch badge on the recent repository at `index`.
pub fn recent_branch_key(index: usize) -> String {
    format!("start-recent-branch-{index}")
}

/// Folder of the first recent repository in the long-name start page scene.
pub(crate) const LONG_RECENT_FOLDER: &str =
    "acme-platform-worktree-feat-proj-1234-quarterly-csv-export";

/// Branch of that repository. Beside the folder, it does not fit in the recent card when
/// the card stands beside the Review Queue.
pub(crate) const LONG_RECENT_BRANCH: &str =
    "feature/proj-1234-export-the-quarterly-platform-report";

/// A second long folder in that scene, on a short branch. The branch stays whole and the
/// folder name gives way.
pub(crate) const LONG_RECENT_ON_MAIN: &str = "acme-docs-worktree-feat-proj-1234-notes-and-runbooks";

/// Horizontal padding of a branch badge (`px(6)` on each side), in points.
const BRANCH_BADGE_PAD_X: f32 = 12.0;

/// The narrowest a branch badge gets, in points. A badge shorter than this keeps its own
/// width, so the floor never widens it.
pub(crate) const BRANCH_BADGE_FLOOR: f32 = 72.0;

/// How readily the badge gives up width next to the folder name's shrink of 1. Large
/// enough that a long badge reaches [`BRANCH_BADGE_FLOOR`] before the name has given up much.
const BRANCH_BADGE_SHRINK: f32 = 20.0;

/// What the cursor of the start page can rest on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartRow {
    OpenRepository,
    OpenPullRequest,
    /// The button that opens the Review Queue page, while the queue is on.
    ReviewQueue,
    /// A pull request of Suggested reviews, by its place among their rows.
    Queue(usize),
    /// A repository of the list, by its place in it.
    Recent(usize),
}

/// The start page and the list of repositories opened before. It outlives the review on
/// screen: the File menu and the "Open pull request" prompt read the list too.
#[derive(Default)]
pub struct StartUi {
    /// This window keeps a list (see the module documentation).
    live: bool,
    /// The list as last read from its file. Empty while the list is turned off.
    list: RecentRepositories,
    /// What is known about the listed repositories by now.
    glances: HashMap<PathBuf, RepositoryGlance>,
    /// The thread that looks at them, while it has not answered for all.
    run: Option<GlanceRun>,
    /// The row the cursor is on, as its place among [`AppState::start_rows`].
    pub(crate) cursor: usize,
    /// How wide the page was laid out, in points: 0 before its first layout.
    pub(crate) width: f32,
    /// How many of the listed repositories have a review under way, as far as they were
    /// looked at: counted when the list or a glance changes, never in a frame.
    under_way: usize,
}

impl StartUi {
    /// What is known about the listed repository at `path`. `None` until it was looked at.
    pub fn glance(&self, path: &Path) -> Option<&RepositoryGlance> {
        self.glances.get(path)
    }

    /// Counts the reviews under way again, after the list or the glances changed.
    fn glances_changed(&mut self) {
        self.under_way = self
            .list
            .entries()
            .iter()
            .filter(|entry| {
                self.glances
                    .get(&entry.path)
                    .and_then(RepositoryGlance::progress)
                    .is_some()
            })
            .count();
    }
}

/// The app icon, drawn from its source in `assets/`: the dark icon on a dark theme, and the
/// one drawn for light backgrounds on a light theme, as the README hero does.
pub(crate) fn logo(dark: bool) -> &'static Icon {
    static DARK: OnceLock<Icon> = OnceLock::new();
    static LIGHT: OnceLock<Icon> = OnceLock::new();
    let (cell, name, svg) = if dark {
        (
            &DARK,
            "glintdiff-app-icon",
            include_str!("../../../assets/glintdiff-icon.svg"),
        )
    } else {
        (
            &LIGHT,
            "glintdiff-app-icon-light",
            include_str!("../../../assets/glintdiff-icon-light.svg"),
        )
    };
    cell.get_or_init(|| {
        // An icon is the elements inside the `<svg>` element.
        let inner = svg
            .find("<svg")
            .and_then(|start| svg[start..].find('>').map(|end| start + end + 1))
            .and_then(|from| svg.rfind("</svg>").map(|to| &svg[from..to]))
            .unwrap_or_default();
        Icon {
            name,
            view: 1024.0,
            body: inner,
        }
    })
}

impl AppState {
    // ----- The list -----------------------------------------------------------------------

    /// For a start that opens a window: from now on the repositories this window opens are
    /// remembered and offered again, unless that is turned off in Settings. The repository
    /// the start opened is the first of them.
    ///
    /// When the setting is off (including when changed in the TUI or `config.toml`), any
    /// existing `recent.json` is deleted so paths are not left behind.
    pub fn with_recent_repositories(mut self) -> Self {
        self.start.live = true;
        if !self.app_config.ui.remember_recent_repositories
            && let Some(file) = self.config_paths.recent_file()
        {
            let _ = RecentRepositories::clear(file);
        }
        self.reload_recents();
        self.remember_open_repository();
        if self.shows_start_page() {
            self.show_start_page();
        }
        self
    }

    /// The file the list is kept in, when this window keeps one and it is not turned off.
    fn recent_file(&self) -> Option<&Path> {
        if !self.start.live || !self.app_config.ui.remember_recent_repositories {
            return None;
        }
        self.config_paths.recent_file()
    }

    /// Owned copy of [`Self::recent_file`] for background threads.
    pub(crate) fn recent_file_path(&self) -> Option<PathBuf> {
        self.recent_file().map(Path::to_path_buf)
    }

    /// Applies the result of recording the opened repository on a background thread.
    pub(crate) fn apply_recent_record(&mut self, result: Result<RecentRepositories, String>) {
        match result {
            Ok(list) => self.set_recents(list),
            Err(e) => {
                if self.status_message.is_none() {
                    self.status_message = Some(format!(
                        "The list of recent repositories could not be written: {e}"
                    ));
                }
            }
        }
    }

    /// Whether repositories are remembered: the start page says so when they are not.
    pub fn remembers_repositories(&self) -> bool {
        self.recent_file().is_some()
    }

    /// The repositories opened before, the most recent first. Empty when none are
    /// remembered.
    pub fn recent_repositories(&self) -> &[RecentRepository] {
        self.start.list.entries()
    }

    /// Reads the list again: another window may have changed it.
    fn reload_recents(&mut self) {
        let list = match self.recent_file() {
            Some(file) => RecentRepositories::load(file),
            None => RecentRepositories::default(),
        };
        self.set_recents(list);
    }

    fn set_recents(&mut self, list: RecentRepositories) {
        if list == self.start.list {
            return;
        }
        // A crash report written from now on names none of them by path.
        for path in list.paths() {
            glintdiff_core::crash::note_repository_path(&path);
        }
        self.start
            .glances
            .retain(|path, _| list.entries().iter().any(|e| &e.path == path));
        self.start.list = list;
        self.start.glances_changed();
        // The command palette lists the repositories too.
        self.nav_values_changed();
        let last = self.start_rows().len().saturating_sub(1);
        self.start.cursor = self.start.cursor.min(last);
    }

    /// Puts the open repository first in the list. Called once it has opened: a folder that
    /// could not be opened is never listed.
    pub(crate) fn remember_open_repository(&mut self) {
        let (Some(file), Some(ws)) = (self.recent_file(), &self.workspace) else {
            return;
        };
        let Ok(path) = std::path::absolute(ws.git.workdir()) else {
            return;
        };
        match RecentRepositories::record(file, &path, Utc::now()) {
            Ok(list) => self.set_recents(list),
            Err(e) => {
                // The repository is open all the same; this is said where nothing else is.
                if self.status_message.is_none() {
                    self.status_message = Some(format!(
                        "The list of recent repositories could not be written: {e}"
                    ));
                }
            }
        }
    }

    /// Takes `repository` out of the list. Nothing in the repository is touched.
    pub fn forget_recent(&mut self, repository: &Path) {
        let Some(file) = self.recent_file() else {
            return;
        };
        match RecentRepositories::forget(file, repository) {
            Ok(list) => {
                self.set_recents(list);
                self.status_message = Some(format!(
                    "Removed {} from the recent repositories.",
                    repository_name(repository)
                ));
            }
            Err(e) => {
                self.status_message = Some(format!(
                    "The list of recent repositories could not be written: {e}"
                ));
            }
        }
    }

    /// Clear Recent: forgets every repository of the list.
    pub fn clear_recents(&mut self) {
        let Some(file) = self.recent_file() else {
            return;
        };
        match RecentRepositories::clear(file) {
            Ok(()) => {
                self.set_recents(RecentRepositories::default());
                self.start.run = None;
                self.status_message = Some("Cleared the recent repositories.".to_string());
            }
            Err(e) => {
                self.status_message = Some(format!(
                    "The list of recent repositories could not be cleared: {e}"
                ));
            }
        }
    }

    /// The setting was saved: turned off, the list is deleted and nothing of it stays on
    /// screen; turned on, the open repository is the first to be remembered.
    pub(crate) fn recent_setting_saved(&mut self) {
        if !self.start.live {
            return;
        }
        if self.app_config.ui.remember_recent_repositories {
            self.reload_recents();
            self.remember_open_repository();
            if self.shows_start_page() {
                self.show_start_page();
            }
        } else {
            if let Some(file) = self.config_paths.recent_file()
                && let Err(e) = RecentRepositories::clear(file)
            {
                self.status_message = Some(format!(
                    "The list of recent repositories could not be deleted: {e}"
                ));
            }
            self.start.run = None;
            self.set_recents(RecentRepositories::default());
        }
    }

    /// Opens a repository of the list. Always re-checks the folder (a stale "Missing" glance
    /// from an unmounted drive never blocks opening it later), and requires the folder itself
    /// to still be the repository's working tree.
    pub fn open_recent(&mut self, repository: &Path) {
        self.open_recent_repository(repository.to_path_buf());
    }

    // ----- The page -----------------------------------------------------------------------

    /// Whether the window shows the start page: no repository is open, or the review is
    /// still open behind the page the Home button toggled over it.
    pub fn shows_start_page(&self) -> bool {
        self.workspace.is_none() || self.start_page_open
    }

    /// The strip's Home button: over an open review it shows the start page without
    /// closing anything, and a second press goes back to the review. Without a repository
    /// there is nothing to toggle.
    pub fn toggle_start_page(&mut self) {
        if self.workspace.is_none() {
            return;
        }
        if self.start_page_open {
            self.close_start_page();
        } else {
            // Home covers Repo View, and with it the requests of a Code Mode agent.
            self.leave_code_mode();
            self.note_covered();
            self.start_page_open = true;
            self.status_message = None;
            self.pending_focus = Some(START_PAGE_KEY);
            self.show_start_page();
        }
    }

    /// Back to the review that stayed open under the start page. The review was never torn
    /// down, so nothing is read or reloaded.
    pub fn close_start_page(&mut self) {
        if !self.start_page_open {
            return;
        }
        self.start_page_open = false;
        self.start.run = None;
        self.queue.snooze = None;
        self.cancel_save_queue_view();
        self.queue.save_view_notice = None;
        // The page over Home goes on showing the queue, and keeps the keyboard.
        if !self.queue_on_screen() {
            self.stop_review_queue();
        }
        if self.workspace.is_some() && !self.queue.page.open {
            let pane = self.focused_pane();
            self.pending_focus = Some(self.pane_element_key(pane));
        }
    }

    /// The start page comes on screen: the list is read again and its repositories are
    /// looked at, on a thread of their own. A state that waits for its answers (a headless
    /// render, a test) has them when this returns.
    pub(crate) fn show_start_page(&mut self) {
        self.reload_recents();
        self.review_queue_home_shown();
        let paths = self.start.list.paths();
        if paths.is_empty() {
            self.start.run = None;
            return;
        }
        let run = GlanceRun::start(paths, self.repository.waker());
        if self.background.waits() {
            self.start.glances.extend(run.wait());
            self.start.glances_changed();
            self.start.run = None;
        } else {
            self.start.run = Some(run);
        }
    }

    /// Attaches the window waker to a glance run that started before `setup`.
    pub(crate) fn set_start_waker(&self, waker: glintdiff_core::worker::WorkerNotify) {
        if let Some(run) = &self.start.run {
            run.set_notify(waker);
        }
    }

    /// Takes what the thread has found out about the listed repositories. Returns whether
    /// there was anything.
    pub(crate) fn poll_start_page(&mut self) -> bool {
        let Some(run) = &self.start.run else {
            return false;
        };
        let answers = run.poll();
        if answers.is_empty() {
            return false;
        }
        self.start.glances.extend(answers);
        self.start.glances_changed();
        if self
            .start
            .list
            .entries()
            .iter()
            .all(|e| self.start.glances.contains_key(&e.path))
        {
            self.start.run = None;
        }
        true
    }

    /// For the scenes of the start page: the window without a repository, and with `recent`
    /// a list as a few days of reviewing leave it. The repositories are made up for the
    /// picture; no list is read and none is written.
    pub(crate) fn start_page_scene(&mut self, recent: bool) {
        self.start_page_scene_with(recent, false);
    }

    /// [`Self::start_page_scene`] with a long folder on a long branch, and a long folder on
    /// `main`, too wide for the card when Recent repositories stands beside the Review Queue.
    pub(crate) fn start_page_long_recent_scene(&mut self) {
        self.start_page_scene_with(true, true);
    }

    fn start_page_scene_with(&mut self, recent: bool, long_name: bool) {
        self.palette_open = false;
        self.composer_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        self.peek_snippet = None;
        self.def_picker = None;
        self.workspace = None;
        self.entries.clear();
        self.nav_rows_changed();
        self.summary = Default::default();
        self.all_comments.clear();
        self.set_external(Default::default());
        self.selected_path = None;
        self.focused = None;
        self.source_view = None;
        self.clear_syntax();
        self.main_file_changed();
        self.status_message = None;
        self.no_repository = true;
        self.start_page_open = false;
        self.start.run = None;
        self.start.cursor = 0;
        self.start.glances.clear();
        self.start.list = RecentRepositories::default();
        self.start.glances_changed();
        self.nav_values_changed();
        // The scenes of the page show the queue as a first start has it: off.
        self.review_queue_scene(false, |_| {});
        if !recent {
            return;
        }

        let root = PathBuf::from(if cfg!(windows) {
            r"C:\Users\dev\src"
        } else {
            "/home/dev/src"
        });
        let present = |branch: &str, review: Option<ReviewGlance>| RepositoryGlance::Present {
            branch: branch.to_string(),
            review,
        };
        let first_folder = if long_name {
            LONG_RECENT_FOLDER
        } else {
            "example-app"
        };
        let first_branch = if long_name {
            LONG_RECENT_BRANCH
        } else {
            "feature/proj-128-csv-export"
        };
        let mut demo = vec![(
            first_folder,
            present(
                first_branch,
                Some(ReviewGlance {
                    reviewed_files: 4,
                    flagged_files: 1,
                    open_comments: 2,
                    pull_request: Some((128, "Export reports as CSV".to_string())),
                    ..ReviewGlance::default()
                }),
            ),
        )];
        if long_name {
            demo.push((LONG_RECENT_ON_MAIN, present("main", None)));
        }
        demo.extend([
            ("platform", present("main", None)),
            (
                "billing-service",
                present(
                    "feature/proj-97-retry-webhooks",
                    Some(ReviewGlance {
                        reviewed_files: 7,
                        flagged_files: 0,
                        open_comments: 0,
                        pull_request: None,
                        ..ReviewGlance::default()
                    }),
                ),
            ),
            ("docs-site", RepositoryGlance::Missing),
        ]);
        self.start.list =
            RecentRepositories::from_entries(demo.iter().map(|(name, _)| RecentRepository {
                path: root.join(name),
                opened_at: Default::default(),
            }));
        for (name, glance) in demo {
            self.start.glances.insert(root.join(name), glance);
        }
        self.start.glances_changed();
        // The cursor on the repository opened last, as after moving down to it.
        self.set_start_cursor(StartRow::Recent(0));
    }

    /// What the cursor can rest on, from the top of the page.
    pub fn start_rows(&self) -> Vec<StartRow> {
        let mut rows = vec![StartRow::OpenRepository, StartRow::OpenPullRequest];
        if self.review_queue_enabled() {
            rows.push(StartRow::ReviewQueue);
            if self.shows_suggested_reviews() {
                rows.extend((0..self.queue.home_rows().len()).map(StartRow::Queue));
            }
        }
        rows.extend((0..self.start.list.entries().len()).map(StartRow::Recent));
        rows
    }

    /// Whether Home shows Suggested reviews: the queue is on and `[review_queue]
    /// home_suggestions` has not hidden them.
    pub fn shows_suggested_reviews(&self) -> bool {
        self.review_queue_enabled() && self.app_config.review_queue.home_suggestions
    }

    /// Whether the cards stand side by side: the page is wide enough, or has not been laid
    /// out yet.
    pub fn home_in_columns(&self) -> bool {
        self.start.width <= 0.0 || self.start.width >= HOME_COLUMNS_WIDTH
    }

    /// The page was laid out `width` points wide.
    pub(crate) fn home_laid_out(&mut self, width: f32) {
        if (self.start.width - width).abs() >= 0.5 {
            self.start.width = width;
        }
    }

    /// How many of the recent repositories have a review under way, as far as they were
    /// looked at.
    pub fn reviews_under_way(&self) -> usize {
        self.start.under_way
    }

    /// The summary's figure of reviews under way: the cursor on the first of them.
    pub fn show_reviews_under_way(&mut self) {
        let first = self.start.list.entries().iter().position(|entry| {
            self.start
                .glance(&entry.path)
                .and_then(RepositoryGlance::progress)
                .is_some()
        });
        if let Some(at) = first {
            self.set_start_cursor(StartRow::Recent(at));
            self.pending_focus = Some(START_PAGE_KEY);
        }
    }

    /// The palette's "Review Queue": Home, with the cursor on the queue.
    pub fn show_review_queue(&mut self) {
        if self.workspace.is_some() && !self.start_page_open {
            self.toggle_start_page();
        }
        if !self.shows_start_page() {
            return;
        }
        if self.queue.home_rows().is_empty() || !self.shows_suggested_reviews() {
            self.set_start_cursor(StartRow::ReviewQueue);
        } else {
            self.set_start_cursor(StartRow::Queue(0));
        }
        self.pending_focus = Some(START_PAGE_KEY);
    }

    /// The row the cursor is on.
    pub fn start_cursor(&self) -> StartRow {
        let rows = self.start_rows();
        rows[self.start.cursor.min(rows.len() - 1)]
    }

    /// Puts the cursor on `row`, when the page has it.
    pub fn set_start_cursor(&mut self, row: StartRow) {
        if let Some(at) = self.start_rows().iter().position(|r| *r == row) {
            self.start.cursor = at;
        }
    }

    fn move_start_cursor(&mut self, step: Move, tx: &mut Tx) {
        let last = self.start_rows().len() - 1;
        let at = self.start.cursor.min(last);
        self.start.cursor = match step {
            Move::Down | Move::Right => (at + 1).min(last),
            Move::Up | Move::Left => at.saturating_sub(1),
            Move::Top | Move::PageUp | Move::HalfPageUp => 0,
            Move::Bottom | Move::PageDown | Move::HalfPageDown => last,
            Move::Activate => at,
        };
        self.scroll_start_cursor_into_view(tx);
    }

    fn scroll_start_cursor_into_view(&self, tx: &mut Tx) {
        match self.start_cursor() {
            StartRow::Recent(index) => tx.scroll_into_view(recent_row_key(index)),
            StartRow::OpenRepository | StartRow::OpenPullRequest | StartRow::ReviewQueue => {
                tx.scroll_into_view(START_SUMMARY_KEY);
            }
            StartRow::Queue(index) => match self.queue_row_at(index) {
                Some(shown) => tx.scroll_into_view(queue_row_key(&shown.row.item.key)),
                None => tx.scroll_into_view(QUEUE_SECTION_KEY),
            },
        }
    }

    fn activate_start_row(&mut self, row: StartRow) {
        match row {
            StartRow::OpenRepository => self.choose_repository(),
            StartRow::OpenPullRequest => self.open_pull_request_prompt(),
            StartRow::ReviewQueue => self.open_review_queue_page(),
            StartRow::Queue(index) => {
                if let Some(key) = self.queue_row_at(index).map(|r| r.row.item.key.clone()) {
                    self.open_review_queue_row_from(&key, crate::review_queue_ui::RowOrigin::Home);
                }
            }
            StartRow::Recent(index) => {
                if let Some(path) = self
                    .recent_repositories()
                    .get(index)
                    .map(|r| r.path.clone())
                {
                    self.open_recent(&path);
                }
            }
        }
    }
}

/// Keys of the start page: `j` / `k` and the arrows move the cursor (`Tab` too), `Enter`
/// opens what it is on, `x` takes a repository out of the list, `o` opens a repository, `#` a
/// pull request and `Q` the Review Queue page. While the Review Queue is on, `r` refreshes
/// Suggested reviews, `z` snoozes the row under the cursor (asking until when), `u` brings a
/// snoozed row back, and `N` opens the next row after the one last opened. Views and the
/// filter line are the page's.
pub fn start_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if e.mods.alt || e.mods.cmd || e.mods.ctrl {
        return false;
    }
    // The question how long to snooze a row is a modal over Home: it takes keys before
    // anything underneath, including the inline Save as view card.
    if snooze_question_key(s, e) {
        return true;
    }
    // Save as view's card is open on Home: Esc cancels it before closing Home.
    if e.key == Key::Escape && s.queue.save_view.is_some() {
        s.cancel_save_queue_view();
        return true;
    }
    // The page was toggled over a review that is still open: Esc is the way back.
    if e.key == Key::Escape && s.start_page_open {
        s.close_start_page();
        return true;
    }
    if e.key == Key::Tab {
        let step = if e.mods.shift { Move::Up } else { Move::Down };
        s.move_start_cursor(step, tx);
        return true;
    }
    if let Some(step) = Move::from_event(e) {
        if step == Move::Activate {
            let row = s.start_cursor();
            s.activate_start_row(row);
            focus_prompt(s, tx);
        } else {
            s.move_start_cursor(step, tx);
        }
        return true;
    }
    let remove = match &e.key {
        Key::Delete | Key::Backspace => true,
        Key::Text(t) => t == "x",
        _ => false,
    };
    if remove {
        if let StartRow::Recent(index) = s.start_cursor()
            && let Some(path) = s.recent_repositories().get(index).map(|r| r.path.clone())
        {
            s.forget_recent(&path);
        }
        return true;
    }
    match &e.key {
        Key::Text(t) => match t.as_str() {
            "o" => s.choose_repository(),
            "#" => {
                s.open_pull_request_prompt();
                focus_prompt(s, tx);
            }
            "T" => s.cycle_theme(true),
            "Q" => s.open_review_queue_page(),
            "r" if s.review_queue_enabled() => s.refresh_review_queue(),
            "z" | "u" if s.review_queue_enabled() => {
                let key = match s.start_cursor() {
                    StartRow::Queue(at) => s.queue_row_at(at).map(|r| r.row.item.key.clone()),
                    _ => None,
                };
                match key {
                    Some(key) if t == "z" => s.ask_snooze_review_queue_row(&key),
                    Some(key) => s.unsnooze_review_queue_row(&key),
                    None => {
                        s.status_message = Some(
                            "Move the cursor to a pull request of Suggested reviews first."
                                .to_string(),
                        );
                    }
                }
            }
            "N" if s.review_queue_enabled() => {
                s.next_in_review_queue();
                focus_prompt(s, tx);
            }
            "/" => {
                s.open_palette();
                tx.focus_when_shown(PALETTE_INPUT_KEY, false);
                s.pending_focus = None;
            }
            _ => return false,
        },
        _ => return false,
    }
    true
}

/// The keys of the question how long to snooze a row, while it is asked: `c` until it
/// changes, `t` until tomorrow, `Tab` or the arrows and `Enter`, `Esc` or `q` for nothing.
/// Returns whether the question took the key.
pub(crate) fn snooze_question_key(s: &mut AppState, e: &KeyEvent) -> bool {
    if let Some(pending) = &mut s.queue.snooze {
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
        return true;
    }
    false
}

/// Puts the keyboard in the "Open pull request" prompt when a key just opened it.
fn focus_prompt(s: &mut AppState, tx: &mut Tx) {
    if s.open_pr.open {
        tx.focus_when_shown(OPEN_PR_INPUT_KEY, false);
        s.pending_focus = None;
    }
}

/// The body of a window without a repository, and of Home over a review.
pub fn render_start_page(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let cursor = s.start_cursor();
    let line = theme.fonts.small.line_height;

    let mut page = col()
        .w_full()
        .max_w(HOME_MAX_WIDTH)
        .self_center()
        .padding(28.0)
        .gap(18.0)
        .child(render_summary(s, cursor, theme, kit));

    // A repository that was named and could not be opened: said here, and the page works.
    if !s.no_repository
        && let Some(error) = &s.startup_error
    {
        page = page.child(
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
                    text(error.clone())
                        .wrap()
                        .font(theme.mono(kit))
                        .color(theme.muted),
                ),
        );
    }

    let queue_card = if !s.review_queue_enabled() {
        Some(render_queue_off(s, theme, kit))
    } else if s.shows_suggested_reviews() {
        Some(render_suggested_reviews(s, cursor, theme, kit))
    } else {
        None
    };
    let recent_card = render_recent(s, cursor, line, theme, kit);
    page = page.child(match queue_card {
        Some(queue_card) if s.home_in_columns() => row()
            .key(START_COLUMNS_KEY)
            .w_full()
            .gap(18.0)
            .items_start()
            // Suggested reviews have more to say on a line than a repository has.
            .child(col().w(0.0).grow(3.0).min_w(0.0).child(queue_card))
            .child(col().w(0.0).grow(2.0).min_w(0.0).child(recent_card)),
        Some(queue_card) => col()
            .key(START_COLUMNS_KEY)
            .w_full()
            .gap(18.0)
            .child(queue_card)
            .child(recent_card),
        None => recent_card,
    });

    let selected_snoozed = match cursor {
        StartRow::Queue(index) => s
            .queue_row_at(index)
            .is_some_and(|shown| s.queue.queue.snooze_of(&shown.row.item.key).is_some()),
        _ => s.home_shows_snoozed(),
    };
    let queue_keys = if !s.review_queue_enabled() {
        ""
    } else if !s.shows_suggested_reviews() {
        "Q queue · r refresh · "
    } else if selected_snoozed {
        "Q queue · r refresh · u bring back · "
    } else {
        "Q queue · r refresh · z snooze · "
    };
    let hints = if s.start_page_open {
        format!(
            "Esc back to review · ↑ ↓ move · Enter open · x remove from the list · \
             {queue_keys}{PALETTE_KEY_LABEL} commands · {SETTINGS_KEY_LABEL} settings"
        )
    } else {
        format!(
            "↑ ↓ move · Enter open · x remove from the list · {queue_keys}\
             {PALETTE_KEY_LABEL} commands · {SETTINGS_KEY_LABEL} settings"
        )
    };
    let mut hints_col = col()
        .key("start-hints")
        .w_full()
        .gap(4.0)
        .child(text(hints).wrap().font(theme.small(kit)).color(theme.muted));
    // The command that starts without a repository is no help to a review already open.
    if !s.start_page_open {
        hints_col = hints_col.child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text("From a terminal:")
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(
                    text(OPEN_REPOSITORY_COMMAND)
                        .key("no-repository-command")
                        .font(theme.mono_small(kit))
                        .color(theme.ink_secondary),
                ),
        );
    }
    page = page.child(hints_col);

    kit.scroll_bar(
        col()
            .key(START_PAGE_KEY)
            .role("group")
            .label("Start page")
            .focusable(true)
            .no_focus_ring()
            .on_key(crate::handle_key)
            // The scroll view's own width, which its parent gives it and its content cannot
            // change, so the cards standing side by side or stacked never feed back into it.
            .on_layout(|st: &mut AppState, [_, _, w, _]| st.home_laid_out(w))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(page),
    )
}

/// The summary at the top of Home: the app, the way back to a review left open, what waits
/// in the Review Queue and which reviews are under way, whose queue it is and how fresh, and
/// the three things to start from.
fn render_summary(s: &AppState, cursor: StartRow, theme: &GuiTheme, kit: &Kit) -> El {
    let mut title = row()
        .w_full()
        .gap(14.0)
        .center_y()
        .child(icon(logo(theme.dark), theme.fonts.ui.line_height * 2.6).a11y_hidden())
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("GlintDiff")
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(
                    text("Review a branch or a pull request, file by file.")
                        .truncate()
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        );
    // The page was toggled over a review that is still open: say plainly how to go back.
    if s.start_page_open {
        title = title.child(
            row()
                .key(START_BACK_KEY)
                .role("button")
                .label("Back to review")
                .help("Back to the review (Esc)")
                .px(10.0)
                .py(5.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(theme.bg)
                .border(1.0, theme.border_subtle)
                .on_press(|st: &mut AppState| st.close_start_page())
                .child(
                    text("← Back to review")
                        .font(theme.ui_semibold(kit))
                        .color(theme.accent),
                )
                .child(
                    text("Esc")
                        .font(theme.mono_small(kit))
                        .color(theme.muted)
                        .a11y_hidden(),
                ),
        );
    }

    let action = |key: &'static str, title: &'static str, keys: &'static str, row_of: StartRow| {
        let on = cursor == row_of;
        row()
            .key(key)
            .role("button")
            .label(title)
            .checked(on)
            .px(12.0)
            .py(7.0)
            .gap(10.0)
            .center_y()
            .radius(7.0)
            .fill(if on { theme.selected_bg } else { theme.bg })
            .border(
                1.0,
                if on {
                    theme.border_focus
                } else {
                    theme.border_subtle
                },
            )
            .child(text(title).font(theme.ui_semibold(kit)).color(theme.accent))
            .child(
                text(keys)
                    .font(theme.mono_small(kit))
                    .color(theme.muted)
                    .a11y_hidden(),
            )
    };
    let mut actions = row()
        .key("start-actions")
        .w_full()
        .gap(10.0)
        .flex_wrap()
        .child(
            action(
                START_OPEN_REPOSITORY_KEY,
                "Open Repository…",
                OPEN_REPOSITORY_KEY_LABEL,
                StartRow::OpenRepository,
            )
            .help("Choose the folder of a clone, or drop it on this window")
            .on_press(|st: &mut AppState| {
                st.set_start_cursor(StartRow::OpenRepository);
                st.choose_repository();
            }),
        )
        .child(
            action(
                START_OPEN_PULL_REQUEST_KEY,
                "Open Pull Request…",
                "#",
                StartRow::OpenPullRequest,
            )
            .help("By its URL or as owner/repo#123. Nothing is checked out")
            .on_press(|st: &mut AppState| {
                st.set_start_cursor(StartRow::OpenPullRequest);
                st.open_pull_request_prompt();
            }),
        );
    if s.review_queue_enabled() {
        actions = actions.child(
            action(
                START_QUEUE_PAGE_KEY,
                "Review Queue",
                crate::queue_page_ui::QUEUE_PAGE_KEY_LABEL,
                StartRow::ReviewQueue,
            )
            .help("The whole Review Queue, with the details of a pull request")
            .on_press(|st: &mut AppState| {
                st.set_start_cursor(StartRow::ReviewQueue);
                st.open_review_queue_page();
            }),
        );
    }

    let mut summary = home_card(START_SUMMARY_KEY, theme)
        .padding(18.0)
        .gap(14.0)
        .child(title);
    let figures = render_figures(s, theme, kit);
    if let Some(figures) = figures {
        summary = summary.child(figures);
    }
    summary = summary.child(actions);
    if let Some(freshness) = render_freshness(s, theme, kit) {
        summary = summary.child(freshness);
    }
    summary
}

/// The figures of the summary, each a button that shows what it counts: the rows Suggested
/// reviews come from, those that changed since they were opened here, and the recent
/// repositories with a review under way. `None` while there is nothing to count.
fn render_figures(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let figure = |key: &'static str, value: String, label: String, help: &'static str| {
        row()
            .key(key)
            .role("button")
            .label(format!("{value} {label}"))
            .help(help)
            .px(12.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(7.0)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .child(text(value).font(theme.ui_semibold(kit)).color(theme.ink))
            .child(
                text(label)
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            )
    };
    let mut figures = row().key("start-figures").w_full().gap(10.0).flex_wrap();
    let mut any = false;
    if s.review_queue_enabled()
        && let (Some(count), Some((view, _))) = (s.queue.home_count, s.queue.home_view())
    {
        any = true;
        figures = figures.child(
            figure(
                START_WAITING_KEY,
                count.to_string(),
                format!("in {}", clipped_line(&view.name, 40)),
                "Show them on the Review Queue page",
            )
            .on_press(|st: &mut AppState| st.open_home_view_on_page(None)),
        );
        let changed = s.queue.home_changed;
        if changed > 0 {
            figures = figures.child(
                figure(
                    START_CHANGED_KEY,
                    changed.to_string(),
                    "changed since you opened them".to_string(),
                    "Show them on the Review Queue page",
                )
                .on_press(|st: &mut AppState| {
                    st.open_home_view_on_page(Some(CHANGED_SINCE_OPENED_FILTER));
                }),
            );
        }
    }
    let under_way = s.reviews_under_way();
    if under_way > 0 {
        any = true;
        figures = figures.child(
            figure(
                START_UNDER_WAY_KEY,
                under_way.to_string(),
                if under_way == 1 {
                    "review under way".to_string()
                } else {
                    "reviews under way".to_string()
                },
                "Go to the first of them among the recent repositories",
            )
            .on_press(|st: &mut AppState| st.show_reviews_under_way()),
        );
    }
    any.then_some(figures)
}

/// The filter that lists the pull requests changed at their host since they were opened here.
pub const CHANGED_SINCE_OPENED_FILTER: &str = "local:changed";

/// Whose queue it is and how fresh, with the run on its way: `None` while the queue is off.
fn render_freshness(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if !s.review_queue_enabled() {
        return None;
    }
    let ui = &s.queue;
    let mut line = row().key(START_FRESHNESS_KEY).w_full().gap(8.0).center_y();
    if let Some(activity) = ui.queue.activity() {
        line = line.child(crate::activity_ui::indicator(
            crate::activity_ui::QUEUE_ACTIVITY_KEY,
            &activity,
            0,
            theme,
            kit,
        ));
    }
    let logins: Vec<String> = ui
        .home_accounts
        .iter()
        .filter_map(|account| account.login.as_deref())
        .map(|login| format!("@{}", one_line(login)))
        .collect();
    if !logins.is_empty() {
        line = line.child(
            text(logins.join(" · "))
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        );
    }
    let status = ui
        .home_view()
        .map(|(_, view)| ui.queue.status_line(view, &s.clock))
        .unwrap_or_default();
    Some(
        line.child(
            text(status)
                .key(QUEUE_STATUS_KEY)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.muted),
        ),
    )
}

/// The card of the repositories opened before.
fn render_recent(s: &AppState, cursor: StartRow, line: f32, theme: &GuiTheme, kit: &Kit) -> El {
    let recents = s.recent_repositories();
    let mut heading = row().w_full().gap(8.0).center_y().child(
        text("RECENT REPOSITORIES")
            .font(theme.section_heading(kit))
            .color(theme.muted),
    );
    if !recents.is_empty() {
        heading = heading.child(el().grow(1.0)).child(
            row()
                .key("start-recent-clear")
                .role("button")
                .label("Clear recent repositories")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(theme.bg)
                .border(1.0, theme.border_subtle)
                .on_press(|st: &mut AppState| st.clear_recents())
                .child(text("Clear").font(theme.small(kit)).color(theme.muted)),
        );
    }
    let mut list = home_card(START_RECENT_LIST_KEY, theme)
        .gap(8.0)
        .child(heading);

    if recents.is_empty() {
        list = list.child(
            text(if s.remembers_repositories() {
                "Repositories you open are listed here."
            } else if s.app_config.ui.remember_recent_repositories {
                "No repository has been opened yet."
            } else {
                "Recent repositories are turned off in Settings."
            })
            .key(START_RECENT_EMPTY_KEY)
            .font(theme.small(kit))
            .color(theme.muted),
        );
    }
    for (index, recent) in recents.iter().enumerate() {
        list = list.child(recent_row(s, index, recent, cursor, line, theme, kit));
    }
    list
}

/// One repository of the list: its folder and branch, where it is, and the line of its
/// review. The row is as tall with the last two as without, so it does not move when they
/// arrive.
fn recent_row(
    s: &AppState,
    index: usize,
    recent: &RecentRepository,
    cursor: StartRow,
    line: f32,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let on = cursor == StartRow::Recent(index);
    let glance = s.start.glance(&recent.path);
    let problem = glance.and_then(RepositoryGlance::problem);
    let name = recent.name();
    let shown_path = s.config_paths.display(&recent.path);

    // Remove does not shrink. The badge does, but not below its own text, and not below
    // [`BRANCH_BADGE_FLOOR`] when the branch is longer than that: a short branch stays whole,
    // and a long one shortens to a chip. Overflow is shared in proportion to shrink factor
    // times width, so the badge's large factor spends it there until the floor. The folder
    // name, at shrink 1 from `truncate_middle`, then takes what remains and shortens from
    // the middle.
    let mut title = row().w_full().min_w(0.0).gap(8.0).center_y().child(
        text(name.clone())
            .key(recent_name_key(index))
            .truncate_middle()
            .font(theme.ui_semibold(kit))
            .color(if problem.is_some() {
                theme.muted
            } else {
                theme.ink
            }),
    );
    if let Some(RepositoryGlance::Present { branch, .. }) = glance {
        let branch_min = (rune::text::advance(branch, theme.mono_small(kit)) + BRANCH_BADGE_PAD_X)
            .min(BRANCH_BADGE_FLOOR);
        title = title.child(
            row()
                .key(recent_branch_key(index))
                .shrink_by(BRANCH_BADGE_SHRINK)
                .min_w(branch_min)
                .px(6.0)
                .py(1.0)
                .radius(4.0)
                .fill(theme.hunk_bg)
                .child(
                    text(branch.clone())
                        .truncate()
                        .min_w(0.0)
                        .font(theme.mono_small(kit))
                        .color(theme.hunk_fg),
                ),
        );
    }
    let remove_path = recent.path.clone();
    title = title.child(el().grow(1.0)).child(
        row()
            .key(recent_remove_key(index))
            .role("button")
            .label(format!("Remove {name} from the recent repositories"))
            .help("Remove from the list (x)")
            .px(8.0)
            .py(2.0)
            .radius(5.0)
            .fill(theme.bg)
            .on_press(move |st: &mut AppState| st.forget_recent(&remove_path))
            .child(text("Remove").font(theme.small(kit)).color(theme.muted)),
    );

    let detail = match (problem, glance.and_then(RepositoryGlance::progress)) {
        (Some(problem), _) => text(problem).color(theme.warn),
        (None, Some(progress)) => text(progress).color(theme.ink_secondary),
        // Nothing to say, or not looked at yet: the line is kept free.
        (None, None) => text("").color(theme.muted),
    };

    let open_path = recent.path.clone();
    col()
        .key(recent_row_key(index))
        .role("button")
        .label(format!("Open {name}, {shown_path}"))
        .checked(on)
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(3.0)
        .radius(8.0)
        .fill(if on { theme.selected_bg } else { theme.bg })
        .border(
            1.0,
            if on {
                theme.border_focus
            } else {
                theme.border_subtle
            },
        )
        .on_press(move |st: &mut AppState| st.open_recent(&open_path))
        .child(title)
        .child(
            text(shown_path)
                .truncate_middle()
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
        .child(
            row()
                .w_full()
                .min_h(line)
                .child(detail.truncate().font(theme.small(kit))),
        )
}
