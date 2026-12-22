//! The Review Queue on Home: the pull requests that wait for the reviewer, across their
//! repositories, in view tabs with counts, a filter line, and rows that open through the
//! "Open pull request" flow.
//!
//! Everything the section shows comes from `glintdiff_core::review_queue`: the rows and their
//! order ([`ReviewQueue::rows`]), the counts, the status line, the words of a row
//! (`review_queue::text`) and the views ([`ReviewQueueConfig::usable_views`]). This module
//! holds what the window adds: which view and filter are chosen, the runs on their way, and
//! the layout.
//!
//! - **Off until asked.** While `[review_queue] enabled` is off, Home shows a card that says
//!   what turning it on does, and nothing is read or fetched.
//! - **Nothing blocks a frame.** The snapshot is read, the hosts are asked and the clones are
//!   looked at on threads of their own ([`ReviewQueueRun`]); a frame draws what has arrived.
//!   A state that waits for its answers (a headless render, a test) has them when the call
//!   that started them returns.
//! - **A run belongs to Home.** Showing Home asks for what the chosen view needs, once it is
//!   stale; leaving Home drops the run on its way and tells the queue so
//!   ([`ReviewQueue::cancel_refresh`]).
//! - **The queue is the window's.** A headless render and a test never read or write the
//!   snapshot of whoever runs them, and never ask a host: a state does either only after
//!   [`AppState::with_review_queue`] or [`AppState::with_review_queue_providers`].
//! - **Snoozes stay here.** `z` on a row asks how long to snooze it (until it changes or until
//!   tomorrow) and `u` brings a snoozed row back; the snoozes are kept in a file of their own
//!   ([`Snoozes`]), off the UI thread, and no host is told.
//! - **Next in Review Queue** (`N` in a review, and the palette) opens the row after the one
//!   last opened from the queue, in the view it was opened from, through the same flow as a
//!   press on a row; once a review opened that way is published, the status line names the
//!   key. Neither asks a host.
//!
//! [`ReviewQueueConfig::usable_views`]: glintdiff_core::config::ReviewQueueConfig::usable_views

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use chrono::{DateTime, Utc};
use glintdiff_core::config::AppConfig;
use glintdiff_core::providers::github_queue::queue_providers;
use glintdiff_core::pull_request::{PullRequestKey, PullRequestRef};
use glintdiff_core::review_queue::local::LocalScan;
use glintdiff_core::review_queue::query::{Source, ViewQuery};
use glintdiff_core::review_queue::run::{ProviderSlots, QueueEvent, QueueRequest, ReviewQueueRun};
use glintdiff_core::review_queue::text::{
    CHANGED_SINCE_OPENED, HELD_VIEW_REFRESH_NOTE, ci_badge, clipped_line, local_line,
    next_sentence, nothing_next_sentence, one_line, second_line, size_text, snoozed_sentence,
    threads_text, unsnoozed_sentence, why_text,
};

use glintdiff_core::review_queue::view_settings::{
    QueryCheck, SAVE_AS_VIEW, SAVE_FILTER_FIRST, ViewForm, combined_query, save_views,
};
use glintdiff_core::review_queue::{
    AccountStatus, QueueItemKey, QueueRow, QueueView, ReviewQueue, SnoozeChanges, SnoozeUntil,
    Snoozes,
};
use glintdiff_core::worker::WorkerNotify;
use rune::{El, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::queue_page_ui::QueuePage;
use crate::start_ui::StartRow;
use crate::theme::GuiTheme;

/// Rune key of Home's Suggested reviews card.
pub const QUEUE_SECTION_KEY: &str = "start-queue";
/// Rune key of the name of the view (and the filter) Suggested reviews come from.
pub const QUEUE_HOME_VIEW_KEY: &str = "start-queue-home-view";
/// Rune key of the line under Suggested reviews that says how many more the view has.
pub const QUEUE_HOME_MORE_KEY: &str = "start-queue-more";
/// Rune key of the card Home shows while the queue is off.
pub const QUEUE_OFF_KEY: &str = "start-queue-off";
/// Rune key of the card's button that turns the queue on.
pub const QUEUE_TURN_ON_KEY: &str = "start-queue-turn-on";
/// Rune key of the button that opens the Review Queue page.
pub const QUEUE_OPEN_PAGE_KEY: &str = "start-queue-open-page";
/// Rune key of the page's filter line's text field.
pub const QUEUE_FILTER_KEY: &str = "queue-page-filter";
/// Rune key of the page's button that saves the chosen view and the filter as a view.
pub const QUEUE_SAVE_VIEW_KEY: &str = "queue-page-save-view";
/// Rune key of the page's button that shows the views in Settings.
pub const QUEUE_EDIT_VIEWS_KEY: &str = "queue-page-edit-views";
/// Rune key of the card that asks for the name of the view Save as view keeps.
pub const QUEUE_SAVE_VIEW_CARD_KEY: &str = "queue-page-save-view-card";
/// Rune key of the name input of that card.
pub const QUEUE_SAVE_VIEW_NAME_KEY: &str = "queue-page-save-view-name";
/// Rune key of what Save as view says about the filter line when it cannot start.
pub const QUEUE_SAVE_VIEW_NOTICE_KEY: &str = "queue-page-save-view-notice";
/// Rune key of what the filter line says when what was typed does not parse.
pub const QUEUE_FILTER_ERROR_KEY: &str = "queue-page-filter-error";
/// Rune key of the refresh button.
pub const QUEUE_REFRESH_KEY: &str = "start-queue-refresh";
/// Rune key of the status line.
pub const QUEUE_STATUS_KEY: &str = "start-queue-status";
/// Rune key of Suggested reviews' rows.
pub const QUEUE_ROWS_KEY: &str = "start-queue-rows";
/// Rune key of what Suggested reviews say in place of rows.
pub const QUEUE_EMPTY_KEY: &str = "start-queue-empty";
/// Rune key of the question how long to snooze a row.
pub const QUEUE_SNOOZE_KEY: &str = "start-queue-snooze";
/// Rune key of the question's "Until it changes".
pub const QUEUE_SNOOZE_CHANGED_KEY: &str = "start-queue-snooze-changed";
/// Rune key of the question's "Until tomorrow".
pub const QUEUE_SNOOZE_TOMORROW_KEY: &str = "start-queue-snooze-tomorrow";
/// Rune key of the question's Cancel.
pub const QUEUE_SNOOZE_CANCEL_KEY: &str = "start-queue-snooze-cancel";

/// How many rows Home's Suggested reviews show at most; the page shows them all.
pub const HOME_ROWS: usize = 5;

/// What the button that opens the page says.
pub const OPEN_QUEUE_PAGE: &str = "Open Review Queue ›";

/// Rune key of the sentence of the account error at `index`.
pub fn queue_error_key(index: usize) -> String {
    format!("start-queue-error-{index}")
}

/// Rune key of the row of the pull request `key`.
pub fn queue_row_key(key: &QueueItemKey) -> String {
    format!(
        "start-queue-row-{}-{}-{}",
        key.host.to_ascii_lowercase(),
        key.repo_path,
        key.number
    )
}

/// Rune key of the button of a row that snoozes it, or brings it back in the Snoozed view.
pub fn queue_row_snooze_key(key: &QueueItemKey) -> String {
    format!("{}-snooze", queue_row_key(key))
}

/// Rune key of the suggestion at `index` in the "Open pull request" prompt.
pub fn queue_suggestion_key(index: usize) -> String {
    format!("open-pr-suggestion-{index}")
}

/// Builds the providers of a run, one per host. Called on the run's thread: building one may
/// run a program (`gh auth token`).
pub type QueueProviders = Arc<dyn Fn(&AppConfig) -> ProviderSlots + Send + Sync>;

/// A row as the section draws it: the row, whether the view could not tell whether it
/// belongs, and the login of the account it was listed for.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownRow {
    pub row: QueueRow,
    pub uncertain: bool,
    pub viewer: String,
}

/// The question asked before a row is snoozed: until it changes, or until tomorrow.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingSnooze {
    pub key: QueueItemKey,
    /// The answer `Enter` presses: until tomorrow when set, until it changes otherwise.
    pub tomorrow_selected: bool,
}

/// The row last opened from the queue, and where: what "Next in Review Queue" goes on from.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenedFrom {
    /// The view it was opened from, by its name.
    pub view: String,
    pub key: QueueItemKey,
    /// The review it was opened as, and the repository it was fetched in.
    pub review: PullRequestKey,
    pub clone: PathBuf,
    /// It was opened from Home's Suggested reviews: the next row is the next of those, under
    /// their filter, not under the page's filter line.
    pub home: bool,
}

/// Where a row of the Review Queue was opened from, which says the view "Next in Review
/// Queue" goes on in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowOrigin {
    /// The Review Queue page, or "Next in Review Queue" going on from one of its rows.
    Page,
    /// Home's Suggested reviews, or the next of them.
    Home,
    /// A suggestion of the "Open pull request" prompt, which come from the first view.
    Prompt,
}

/// Ordered file operations executed by the single background queue persistence thread so
/// snapshot saves, snooze merges, snapshot loads, and turn-off deletes never race.
enum QueueFileOp {
    LoadSnapshot {
        generation: u64,
        snapshot_file: PathBuf,
        snooze_file: Option<PathBuf>,
    },
    SaveSnapshot {
        file: PathBuf,
        queue: Box<ReviewQueue>,
    },
    SaveSnoozes {
        generation: u64,
        file: PathBuf,
        changes: SnoozeChanges,
        now: DateTime<Utc>,
    },
    DeleteAll {
        snapshot_file: Option<PathBuf>,
        snooze_file: Option<PathBuf>,
    },
}

/// Answers sent back from the background queue persistence thread to `poll_review_queue`.
enum QueueFileOutcome {
    Loaded {
        generation: u64,
        queue: Box<ReviewQueue>,
    },
    SnapshotSaved,
    SnoozesSaved {
        generation: u64,
        changes: SnoozeChanges,
        result: std::result::Result<Snoozes, String>,
    },
    Deleted {
        error: Option<String>,
    },
}

/// Single FIFO background thread owning all Review Queue file I/O for a window.
struct QueueFileWriter {
    tx: mpsc::Sender<QueueFileOp>,
    rx: mpsc::Receiver<QueueFileOutcome>,
    waker: Arc<Mutex<Option<WorkerNotify>>>,
    pending: usize,
}

impl QueueFileWriter {
    fn start(initial_waker: Option<WorkerNotify>) -> std::io::Result<Self> {
        let (op_tx, op_rx) = mpsc::channel::<QueueFileOp>();
        let (out_tx, out_rx) = mpsc::channel::<QueueFileOutcome>();
        let waker = Arc::new(Mutex::new(initial_waker));
        let thread_waker = Arc::clone(&waker);
        std::thread::Builder::new()
            .name("glintdiff-review-queue-io".to_string())
            .spawn(move || {
                while let Ok(op) = op_rx.recv() {
                    let outcome = match op {
                        QueueFileOp::LoadSnapshot {
                            generation,
                            snapshot_file,
                            snooze_file,
                        } => {
                            let mut queue = ReviewQueue::load(&snapshot_file);
                            if let Some(snooze_file) = snooze_file {
                                queue.set_snoozes(Snoozes::load(&snooze_file));
                            }
                            QueueFileOutcome::Loaded {
                                generation,
                                queue: Box::new(queue),
                            }
                        }
                        QueueFileOp::SaveSnapshot { file, queue } => {
                            let _ = queue.save(&file);
                            QueueFileOutcome::SnapshotSaved
                        }
                        QueueFileOp::SaveSnoozes {
                            generation,
                            file,
                            changes,
                            now,
                        } => {
                            let result = changes.save(&file, now).map_err(|e| e.to_string());
                            QueueFileOutcome::SnoozesSaved {
                                generation,
                                changes,
                                result,
                            }
                        }
                        QueueFileOp::DeleteAll {
                            snapshot_file,
                            snooze_file,
                        } => {
                            let mut error = None;
                            if let Some(file) = snapshot_file
                                && let Err(e) = ReviewQueue::delete(&file)
                            {
                                error = Some(format!(
                                    "The Review Queue's saved list could not be deleted: {e}"
                                ));
                            }
                            if let Some(file) = snooze_file
                                && let Err(e) = Snoozes::delete(&file)
                            {
                                error = Some(format!(
                                    "The Review Queue's snoozes could not be deleted: {e}"
                                ));
                            }
                            QueueFileOutcome::Deleted { error }
                        }
                    };
                    if out_tx.send(outcome).is_err() {
                        break;
                    }
                    if let Ok(guard) = thread_waker.lock()
                        && let Some(notify) = guard.as_ref()
                    {
                        notify();
                    }
                }
            })?;
        Ok(Self {
            tx: op_tx,
            rx: out_rx,
            waker,
            pending: 0,
        })
    }

    fn set_waker(&self, waker: WorkerNotify) {
        if let Ok(mut guard) = self.waker.lock() {
            *guard = Some(waker);
        }
    }

    fn send(&mut self, op: QueueFileOp) -> std::result::Result<(), QueueFileOp> {
        self.tx.send(op).map_err(|e| e.0)?;
        self.pending += 1;
        Ok(())
    }
}

/// The Review Queue of the window.
#[derive(Default)]
pub struct QueueUi {
    /// Builds the providers of a run. `None`: this state never asks a host (see the module
    /// documentation).
    pub(crate) providers: Option<QueueProviders>,
    /// Where the snapshot is kept: a window's only.
    snapshot_file: Option<PathBuf>,
    /// Where the snoozes are kept: a window's only.
    snooze_file: Option<PathBuf>,
    /// The question how long to snooze a row, while it waits for an answer.
    pub(crate) snooze: Option<PendingSnooze>,
    /// The row being opened from the queue, and the name of the view it is opened from.
    pub(crate) opening: Option<(String, QueueItemKey)>,
    /// The row being opened came from Home's Suggested reviews.
    pub(crate) opening_home: bool,
    /// The row last opened from the queue.
    pub(crate) opened: Option<OpenedFrom>,
    pub(crate) queue: ReviewQueue,
    /// Bumped whenever the queue is turned off/cleared so stale async load/snooze outcomes are
    /// ignored.
    generation: u64,
    /// The snapshot was read, or there is none to read.
    loaded: bool,
    /// A snapshot read is queued on the background file writer.
    loading: bool,
    /// A snooze save is currently on its way to the background file writer.
    snooze_save_in_flight: bool,
    /// Ordered background writer for snapshot, snooze, and delete operations.
    io: Option<QueueFileWriter>,
    /// The run that asks the hosts, while it has not finished.
    pub(crate) run: Option<ReviewQueueRun>,
    /// The local join of the rows the queue holds, while it has not finished.
    local_run: Option<ReviewQueueRun>,
    /// The views the tabs show, with their parsed queries.
    views: Vec<(QueueView, ViewQuery)>,
    /// The view the tabs have chosen, as its place among them.
    view: usize,
    /// The filter line.
    pub filter: rune::TextEdit,
    /// The text the filter was last read from.
    filter_text: String,
    /// The filter last typed that parses; `None` while the line is empty.
    filter_query: Option<ViewQuery>,
    /// Why what is typed now does not parse: the rows keep the last filter that did.
    pub(crate) filter_error: Option<String>,
    /// The rows of the chosen view under the filter, worked out when they change.
    pub(crate) shown: Vec<ShownRow>,
    /// How many rows each view has, as its tab says; worked out with the rows.
    pub(crate) counts: Vec<Option<usize>>,
    /// The accounts of the chosen view as its header says; worked out with the rows.
    pub(crate) accounts: Vec<AccountStatus>,
    /// Home's Suggested reviews: the view they come from (`[review_queue] home_view`), as its
    /// place among the views.
    pub(crate) home_view: usize,
    /// The filter over them (`[review_queue] home_filter`), when it can be read.
    home_filter: Option<ViewQuery>,
    /// Their rows, the first [`HOME_ROWS`] of the view under that filter; worked out with the
    /// rows of the chosen view.
    pub(crate) home: Vec<ShownRow>,
    /// How many rows the view has under that filter, all of them, once it was listed.
    pub(crate) home_count: Option<usize>,
    /// How many of those are known to have moved on at their host since they were last
    /// opened here. The page that figure opens (`local:changed`) also lists, marked, the
    /// rows it cannot tell about yet.
    pub(crate) home_changed: usize,
    /// The accounts of that view, as Home's summary says.
    pub(crate) home_accounts: Vec<AccountStatus>,
    /// A refresh was asked for before the snapshot was read: it is forced once it has been.
    pending_force: bool,
    /// The rows of the first view that the "Open pull request" prompt suggests.
    suggestions: Vec<ShownRow>,
    /// The prompt's text the suggestions were worked out for.
    suggest_text: Option<String>,
    /// Counts the times the rows were worked out, for the list's version.
    pub(crate) revision: u64,
    /// How many runs that ask the hosts were started.
    pub(crate) runs_started: usize,
    /// Save as view: the view being named, while its card is open.
    pub(crate) save_view: Option<ViewForm>,
    /// The view's query captured when Save as view opened, so copying its listing never reads
    /// another tab.
    save_view_from: Option<ViewQuery>,
    /// The name input of that card.
    pub save_view_name: rune::TextEdit,
    /// Why Save as view could not start: the filter line is empty or cannot be read.
    pub(crate) save_view_notice: Option<&'static str>,
    /// The Review Queue page: the queue on the whole window, with a pull request's details.
    pub(crate) page: QueuePage,
}

impl QueueUi {
    /// The rows of the chosen view, in order.
    pub fn rows(&self) -> &[ShownRow] {
        &self.shown
    }

    /// The views of the tabs.
    pub fn views(&self) -> &[(QueueView, ViewQuery)] {
        &self.views
    }

    /// The chosen view, as its place among the tabs.
    pub fn view_index(&self) -> usize {
        self.view.min(self.views.len().saturating_sub(1))
    }

    /// The suggestions of the "Open pull request" prompt.
    pub fn suggestions(&self) -> &[ShownRow] {
        &self.suggestions
    }

    /// Whether a run that asks the hosts is on its way.
    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    pub(crate) fn chosen(&self) -> Option<&ViewQuery> {
        self.views.get(self.view_index()).map(|(_, query)| query)
    }

    /// The rows of Home's Suggested reviews, at most [`HOME_ROWS`].
    pub fn home_rows(&self) -> &[ShownRow] {
        &self.home
    }

    /// The view Home's Suggested reviews come from, as its place among the views.
    pub fn home_view_index(&self) -> usize {
        self.home_view.min(self.views.len().saturating_sub(1))
    }

    /// The view Home's Suggested reviews come from, with its query.
    pub(crate) fn home_view(&self) -> Option<&(QueueView, ViewQuery)> {
        self.views.get(self.home_view_index())
    }

    /// The filter over Home's Suggested reviews.
    pub(crate) fn home_filter(&self) -> Option<&ViewQuery> {
        self.home_filter.as_ref()
    }
}

impl AppState {
    // ----- Setup --------------------------------------------------------------------------

    /// For a start that opens a window: the queue is read from its snapshot and asked of the
    /// hosts once it is on. While it is off any snapshot left behind is deleted, so titles
    /// of pull requests are not kept on disk.
    pub fn with_review_queue(mut self) -> Self {
        self.queue.providers = Some(Arc::new(queue_providers));
        self.queue.snapshot_file = self.config_paths.review_queue_file().map(PathBuf::from);
        self.queue.snooze_file = self
            .config_paths
            .review_queue_snooze_file()
            .map(PathBuf::from);
        if !self.app_config.review_queue.enabled {
            self.delete_queue_files();
        }
        if self.queue_on_screen() {
            self.review_queue_home_shown();
        }
        self
    }

    /// For tests: the queue asks `providers` instead of the hosts, and keeps no snapshot
    /// unless [`Self::with_review_queue_snapshot`] named one first.
    pub fn with_review_queue_providers(mut self, providers: QueueProviders) -> Self {
        self.queue.providers = Some(providers);
        if self.queue_on_screen() {
            self.review_queue_home_shown();
        }
        self
    }

    /// For tests: the queue keeps its snapshot in `file`, in a scratch directory, and its
    /// snoozes next to it in `review_queue_snoozed.json`.
    #[cfg(test)]
    pub(crate) fn with_review_queue_snapshot(mut self, file: PathBuf) -> Self {
        self.queue.snooze_file = Some(file.with_file_name("review_queue_snoozed.json"));
        self.queue.snapshot_file = Some(file);
        self
    }

    /// For tests: the queue is on and holds `queue`, as if its snapshot had been read; the
    /// providers and files already set stay.
    #[cfg(test)]
    pub(crate) fn fill_review_queue(&mut self, queue: ReviewQueue) {
        self.app_config.review_queue.enabled = true;
        self.sync_queue_views();
        self.queue.loading = false;
        self.queue.loaded = true;
        self.queue.queue = queue;
        self.queue_rows_changed();
    }

    /// For tests: whether any background queue file operation is still pending.
    #[cfg(test)]
    pub(crate) fn queue_io_pending(&self) -> bool {
        self.queue.io.as_ref().is_some_and(|io| io.pending > 0)
    }

    /// Whether the queue's snapshot was read, or there was none to read.
    #[cfg(test)]
    pub(crate) fn review_queue_loaded(&self) -> bool {
        self.queue.loaded
    }

    /// Whether the queue is turned on.
    pub fn review_queue_enabled(&self) -> bool {
        self.app_config.review_queue.enabled
    }

    /// Reads the views from the settings again: they may have changed.
    pub(crate) fn sync_queue_views(&mut self) {
        if self.sync_queue_views_returning_dropped() {
            self.save_queue_snapshot();
        }
    }

    fn sync_queue_views_returning_dropped(&mut self) -> bool {
        let views = self.app_config.review_queue.usable_views();
        if views == self.queue.views {
            if self.sync_home_suggestions() {
                self.queue_rows_changed();
            }
            return false;
        }
        let keep: Vec<&ViewQuery> = views.iter().map(|(_, query)| query).collect();
        // A listing that was dropped must leave the snapshot too.
        let dropped = self.queue.queue.retain_views(&keep);
        let chosen = self
            .queue
            .views
            .get(self.queue.view_index())
            .map(|(_, query)| query.clone());
        self.queue.views = views;
        self.queue.view = self.queue.view_index();
        // The chosen view was removed or moved: what is chosen now is another view. A view
        // that was only renamed shows the same rows, so its selection stays.
        let now_chosen = self
            .queue
            .views
            .get(self.queue.view_index())
            .map(|(_, q)| q);
        if now_chosen != chosen.as_ref() {
            self.queue_page_view_changing();
        }
        self.sync_home_suggestions();
        self.queue_rows_changed();
        dropped
    }

    /// Reads which view and filter Home's Suggested reviews show from the settings again.
    /// Returns whether either changed.
    fn sync_home_suggestions(&mut self) -> bool {
        let config = &self.app_config.review_queue;
        let view = config.home_view_index(&self.queue.views);
        let filter = config.home_filter_query();
        if view == self.queue.home_view && filter == self.queue.home_filter {
            return false;
        }
        self.queue.home_view = view;
        self.queue.home_filter = filter;
        true
    }

    /// Attaches the window waker to runs and the file writer that started before `setup`.
    pub(crate) fn set_queue_waker(&self, waker: WorkerNotify) {
        if let Some(io) = &self.queue.io {
            io.set_waker(waker.clone());
        }
        for run in [&self.queue.run, &self.queue.local_run]
            .into_iter()
            .flatten()
        {
            run.set_notify(waker.clone());
        }
    }

    // ----- Home ---------------------------------------------------------------------------

    /// Home came on screen: the snapshot is read once, the rows are looked up in the clones,
    /// and the chosen view is fetched when it is stale.
    pub(crate) fn review_queue_home_shown(&mut self) {
        self.sync_queue_views();
        if !self.review_queue_enabled() || self.queue.providers.is_none() {
            return;
        }
        if !self.queue.loaded {
            self.load_queue_snapshot();
            return;
        }
        let force = std::mem::take(&mut self.queue.pending_force);
        self.start_queue_local();
        self.refresh_review_queue_view(force);
    }

    /// The "Open pull request" prompt opened: its suggestions are the rows of the snapshot,
    /// which is read now when Home has not read it yet. Nothing is asked of a host.
    pub(crate) fn review_queue_prompt_opened(&mut self) {
        self.sync_queue_views();
        if self.review_queue_enabled() && self.queue.providers.is_some() && !self.queue.loaded {
            self.load_queue_snapshot();
        }
    }

    /// Ensures the single ordered background file writer exists and returns it.
    fn queue_io_mut(&mut self) -> Option<&mut QueueFileWriter> {
        if self.queue.io.is_none() {
            self.queue.io = QueueFileWriter::start(self.repository.waker()).ok();
        }
        self.queue.io.as_mut()
    }

    /// Reads the snapshot on the ordered background file writer. The refresh waits for it,
    /// because whether a view is stale depends on what it holds.
    fn load_queue_snapshot(&mut self) {
        if self.queue.loading {
            return;
        }
        let Some(snapshot_file) = self.queue.snapshot_file.clone() else {
            self.queue_snapshot_loaded(ReviewQueue::default());
            return;
        };
        let snooze_file = self.queue.snooze_file.clone();
        if self.background.waits() && self.queue.io.is_none() {
            let mut queue = ReviewQueue::load(&snapshot_file);
            if let Some(snooze_file) = snooze_file {
                queue.set_snoozes(Snoozes::load(&snooze_file));
            }
            self.queue_snapshot_loaded(queue);
            return;
        }
        let generation = self.queue.generation;
        let op = QueueFileOp::LoadSnapshot {
            generation,
            snapshot_file,
            snooze_file,
        };
        if let Some(io) = self.queue_io_mut()
            && io.send(op).is_ok()
        {
            self.queue.loading = true;
        } else {
            self.queue_snapshot_loaded(ReviewQueue::default());
        }
    }

    fn queue_snapshot_loaded(&mut self, queue: ReviewQueue) {
        self.queue.loading = false;
        self.queue.loaded = true;
        self.queue.queue = queue;
        let views: Vec<&ViewQuery> = self.queue.views.iter().map(|(_, query)| query).collect();
        if self.queue.queue.retain_views(&views) {
            self.save_queue_snapshot();
        }
        self.queue_rows_changed();
        let force = std::mem::take(&mut self.queue.pending_force);
        if self.queue_on_screen() && self.review_queue_enabled() {
            self.start_queue_local();
            self.refresh_review_queue_view(force);
        }
    }

    /// What the local join looks at: the open repository, then the ones opened before.
    fn queue_scan(&self) -> LocalScan {
        let mut repositories: Vec<PathBuf> = Vec::new();
        if let Some(ws) = &self.workspace {
            repositories.push(ws.git.workdir().to_path_buf());
        }
        for recent in self.recent_repositories() {
            if !repositories.contains(&recent.path) {
                repositories.push(recent.path.clone());
            }
        }
        LocalScan {
            repositories,
            host_override: self.app_config.github.host.clone(),
        }
    }

    /// Looks the rows the queue holds up in the clones, with no network: a review opened
    /// since they were listed shows its progress.
    fn start_queue_local(&mut self) {
        let Some(request) = self.queue.queue.local_request() else {
            return;
        };
        let seq = request.seq;
        let run = ReviewQueueRun::start_local(request, self.queue_scan(), self.repository.waker());
        if self.background.waits() {
            self.apply_queue_events(seq, run.wait());
        } else {
            self.queue.local_run = Some(run);
        }
    }

    /// Asks for what the view on screen needs (the page's chosen view, or the view of Home's
    /// Suggested reviews): when it is stale, or always with `force`.
    pub(crate) fn refresh_review_queue_view(&mut self, force: bool) {
        if !self.review_queue_enabled() || self.queue.providers.is_none() || !self.queue.loaded {
            return;
        }
        let Some(view) = self.queue_view_on_screen().cloned() else {
            return;
        };
        if force && matches!(view.source(), Ok(Source::Held)) {
            self.status_message = Some(HELD_VIEW_REFRESH_NOTE.to_string());
            return;
        }
        let minutes = u64::from(self.app_config.review_queue.refresh_after_minutes);
        let refresh_after = Duration::from_secs(minutes.saturating_mul(60));
        let now = self.clock.now();
        if let Some(request) = self
            .queue
            .queue
            .refresh_request(&view, now, refresh_after, force)
        {
            self.start_queue_run(request);
        }
        self.queue_rows_changed();
    }

    /// `r` and the refresh button: asks the hosts again, whether or not the view is stale.
    /// A run on its way is dropped for the new one.
    /// Before the snapshot was read the refresh waits for it, and is forced then.
    pub fn refresh_review_queue(&mut self) {
        if !self.review_queue_enabled() || self.queue.providers.is_none() {
            return;
        }
        if !self.queue.loaded {
            self.queue.pending_force = true;
            self.load_queue_snapshot();
            return;
        }
        self.refresh_review_queue_view(true);
    }

    /// The palette's "Refresh Review Queue": Home, with the cursor on the queue, and one
    /// forced refresh, not a refresh of a stale view followed by another.
    pub fn refresh_review_queue_on_home(&mut self) {
        if self.queue.page.open {
            self.refresh_review_queue();
            return;
        }
        if self.shows_start_page() {
            self.show_review_queue();
            self.refresh_review_queue();
            return;
        }
        // Home asks for the view as it comes on screen: forced, once.
        self.queue.pending_force = self.review_queue_enabled();
        self.show_review_queue();
        if !self.shows_start_page() {
            self.queue.pending_force = false;
        }
    }

    fn start_queue_run(&mut self, request: QueueRequest) {
        let Some(providers) = self.queue.providers.clone() else {
            return;
        };
        let seq = request.seq;
        let config = self.app_config.clone();
        // The run it replaces is dropped: its events are not applied any more.
        self.queue.run = None;
        let run = ReviewQueueRun::start(
            request,
            move || providers(&config),
            self.queue_scan(),
            self.repository.waker(),
        );
        self.queue.runs_started += 1;
        if self.background.waits() {
            self.apply_queue_events(seq, run.wait());
            self.save_queue_snapshot();
        } else {
            self.queue.run = Some(run);
        }
    }

    /// The `seq` of the run that asks the hosts, while one is on its way.
    #[cfg(test)]
    pub(crate) fn queue_run_seq(&self) -> Option<u64> {
        self.queue.run.as_ref().map(ReviewQueueRun::seq)
    }

    /// Applies `events` of the run with `seq`. Returns whether anything shown changed.
    pub(crate) fn apply_queue_events(&mut self, seq: u64, events: Vec<QueueEvent>) -> bool {
        let now = self.clock.now();
        let mut changed = false;
        for event in events {
            changed |= self.queue.queue.apply(seq, event, now);
        }
        if changed {
            self.queue_rows_changed();
        }
        changed
    }

    /// Keeps the listings for the next start, through the ordered background file writer. The
    /// snoozes are not written with them: only when something about them changed here, a
    /// snoozed pull request a refresh no longer lists, say.
    fn save_queue_snapshot(&mut self) {
        if !self.review_queue_enabled() {
            return;
        }
        if let Some(file) = self.queue.snapshot_file.clone() {
            if self.background.waits() && self.queue.io.is_none() {
                let _ = self.queue.queue.save(&file);
            } else {
                let queue = Box::new(self.queue.queue.clone());
                if let Some(io) = self.queue_io_mut() {
                    let _ = io.send(QueueFileOp::SaveSnapshot { file, queue });
                }
            }
        }
        if self.queue.queue.has_snooze_changes() && self.save_queue_snoozes() {
            self.queue_rows_changed();
        }
    }

    /// Keeps what changed here about the snoozes, through the ordered background file writer:
    /// the file is read again and only those changes are applied to it, so the snoozes another
    /// running GlintDiff kept stay. Returns whether the held snoozes changed synchronously (in
    /// async mode outcomes arrive in [`Self::poll_review_queue`]).
    fn save_queue_snoozes(&mut self) -> bool {
        if !self.review_queue_enabled() {
            return false;
        }
        let Some(file) = self.queue.snooze_file.clone() else {
            return false;
        };
        let now = self.clock.now();
        if self.background.waits() && self.queue.io.is_none() {
            let before = self.queue.queue.snoozes().clone();
            if let Err(err) = self.queue.queue.save_snoozes(&file, now) {
                self.status_message = Some(format!(
                    "Could not keep the snoozed pull requests for the next start: {err}"
                ));
            }
            return *self.queue.queue.snoozes() != before;
        }
        if self.queue.snooze_save_in_flight {
            return false;
        }
        let changes = self.queue.queue.take_snooze_changes();
        if changes.is_empty() {
            return false;
        }
        let generation = self.queue.generation;
        let op = QueueFileOp::SaveSnoozes {
            generation,
            file,
            changes,
            now,
        };
        match self.queue_io_mut() {
            Some(io) => match io.send(op) {
                Ok(()) => self.queue.snooze_save_in_flight = true,
                Err(QueueFileOp::SaveSnoozes { changes, .. }) => {
                    self.queue.queue.restore_snooze_changes(changes);
                }
                Err(_) => {}
            },
            None => {
                if let QueueFileOp::SaveSnoozes { changes, .. } = op {
                    self.queue.queue.restore_snooze_changes(changes);
                }
            }
        }
        false
    }

    /// Removes the snapshot and snooze files through the ordered background file writer so
    /// an earlier in-flight save can never recreate them after turning the queue off. Falls
    /// back to deleting them synchronously if the writer cannot be started or reached, so
    /// turning the queue off never leaves titles on disk.
    fn delete_queue_files(&mut self) {
        let snapshot_file = self.queue.snapshot_file.clone();
        let snooze_file = self.queue.snooze_file.clone();
        if snapshot_file.is_none() && snooze_file.is_none() {
            return;
        }
        if self.background.waits() && self.queue.io.is_none() {
            self.delete_queue_files_sync(snapshot_file, snooze_file);
            return;
        }
        let op = QueueFileOp::DeleteAll {
            snapshot_file,
            snooze_file,
        };
        match self.queue_io_mut() {
            Some(io) => {
                if let Err(QueueFileOp::DeleteAll {
                    snapshot_file,
                    snooze_file,
                }) = io.send(op)
                {
                    self.delete_queue_files_sync(snapshot_file, snooze_file);
                }
            }
            None => {
                if let QueueFileOp::DeleteAll {
                    snapshot_file,
                    snooze_file,
                } = op
                {
                    self.delete_queue_files_sync(snapshot_file, snooze_file);
                }
            }
        }
    }

    fn delete_queue_files_sync(
        &mut self,
        snapshot_file: Option<PathBuf>,
        snooze_file: Option<PathBuf>,
    ) {
        if let Some(file) = snapshot_file
            && let Err(e) = ReviewQueue::delete(&file)
        {
            self.status_message = Some(format!(
                "The Review Queue's saved list could not be deleted: {e}"
            ));
        }
        if let Some(file) = snooze_file
            && let Err(e) = Snoozes::delete(&file)
        {
            self.status_message = Some(format!(
                "The Review Queue's snoozes could not be deleted: {e}"
            ));
        }
    }

    /// Drops the runs on their way: Home was left.
    pub(crate) fn stop_review_queue(&mut self) {
        self.queue.pending_force = false;
        if self.queue.run.take().is_some() {
            self.queue.queue.cancel_refresh();
            self.queue_rows_changed();
        }
        self.queue.local_run = None;
    }

    /// Takes what the file writer and the runs have sent. Returns whether anything shown
    /// changed.
    pub(crate) fn poll_review_queue(&mut self) -> bool {
        let mut changed = false;
        let mut outcomes = Vec::new();
        let mut disconnected = false;
        if let Some(io) = &mut self.queue.io {
            loop {
                match io.rx.try_recv() {
                    Ok(outcome) => {
                        io.pending = io.pending.saturating_sub(1);
                        outcomes.push(outcome);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        io.pending = 0;
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.queue.io = None;
            self.queue.snooze_save_in_flight = false;
            if self.queue.loading {
                self.queue_snapshot_loaded(ReviewQueue::default());
                changed = true;
            }
        }
        for outcome in outcomes {
            match outcome {
                QueueFileOutcome::Loaded { generation, queue } => {
                    if generation == self.queue.generation && self.queue.loading {
                        self.queue_snapshot_loaded(*queue);
                        changed = true;
                    }
                }
                QueueFileOutcome::SnapshotSaved => {}
                QueueFileOutcome::SnoozesSaved {
                    generation,
                    changes,
                    result,
                } => {
                    if generation != self.queue.generation {
                        continue;
                    }
                    self.queue.snooze_save_in_flight = false;
                    if !self.review_queue_enabled() {
                        continue;
                    }
                    match result {
                        Ok(merged) => {
                            if self.queue.queue.adopt_saved_snoozes(merged) {
                                self.queue_rows_changed();
                                changed = true;
                            }
                            if self.queue.queue.has_snooze_changes() {
                                let _ = self.save_queue_snoozes();
                            }
                        }
                        Err(err) => {
                            self.queue.queue.restore_snooze_changes(changes);
                            self.status_message = Some(format!(
                                "Could not keep the snoozed pull requests for the next start: {err}"
                            ));
                            changed = true;
                        }
                    }
                }
                QueueFileOutcome::Deleted { error } => {
                    if let Some(error) = error {
                        self.status_message = Some(error);
                        changed = true;
                    }
                }
            }
        }
        if !self.queue_on_screen() && (self.queue.run.is_some() || self.queue.local_run.is_some()) {
            self.stop_review_queue();
            changed = true;
        }
        if let Some(run) = &self.queue.run {
            let seq = run.seq();
            let events = run.poll();
            if !events.is_empty() {
                let finished = events.contains(&QueueEvent::Finished);
                changed |= self.apply_queue_events(seq, events);
                if finished {
                    self.queue.run = None;
                    self.save_queue_snapshot();
                    changed = true;
                }
            }
        }
        if let Some(run) = &self.queue.local_run {
            let seq = run.seq();
            let events = run.poll();
            if !events.is_empty() {
                let finished = events.contains(&QueueEvent::Finished);
                changed |= self.apply_queue_events(seq, events);
                if finished {
                    self.queue.local_run = None;
                }
            }
        }
        changed |= self.sync_open_pr_suggestions();
        changed |= self.poll_queue_details();
        changed
    }

    // ----- Views and the filter -----------------------------------------------------------

    /// Chooses the view at `index` and asks for what it needs when it is stale. On the page
    /// it starts at its first row.
    pub fn select_review_queue_view(&mut self, index: usize) {
        self.choose_review_queue_view(index, true);
    }

    /// [`Self::select_review_queue_view`]; `first_row` false keeps the page's selection on
    /// the pull request it is on, for a view that lists the rows on screen (Save as view).
    fn choose_review_queue_view(&mut self, index: usize, first_row: bool) {
        if index >= self.queue.views.len() || index == self.queue.view_index() {
            return;
        }
        self.cancel_save_queue_view();
        self.queue.save_view_notice = None;
        if first_row {
            self.queue_page_view_changing();
        }
        self.queue.view = index;
        self.queue_rows_changed();
        self.refresh_review_queue_view(false);
    }

    /// The line under Suggested reviews' rows and the figures of Home's summary: the page, on the view they come from, with their filter in the filter
    /// line and `extra` (a term such as `local:changed`) after it, so the page lists what Home
    /// counted.
    pub fn open_home_view_on_page(&mut self, extra: Option<&str>) {
        if self.review_queue_enabled() && !self.queue.views.is_empty() {
            let home_filter = if self.queue.home_filter().is_some() {
                self.app_config.review_queue.home_filter.trim().to_string()
            } else {
                String::new()
            };
            let filter = combined_query(&home_filter, extra.unwrap_or_default());
            let index = self.queue.home_view_index();
            self.choose_review_queue_view(index, true);
            self.set_review_queue_filter(&filter);
        }
        self.open_review_queue_page();
    }

    /// `[` and `]`: the view before or after the chosen one, wrapping around.
    pub fn step_review_queue_view(&mut self, forward: bool) {
        let count = self.queue.views.len();
        if count < 2 {
            return;
        }
        let at = self.queue.view_index();
        let next = if forward {
            (at + 1) % count
        } else {
            (at + count - 1) % count
        };
        self.select_review_queue_view(next);
    }

    /// Reads the filter line again after an edit. What does not parse leaves the rows under
    /// the last filter that did, and says why.
    pub(crate) fn queue_filter_edited(&mut self) {
        let text = self.queue.filter.text.clone();
        if text == self.queue.filter_text {
            return;
        }
        self.queue.filter_text = text.clone();
        self.queue.save_view_notice = None;
        if text.trim().is_empty() {
            self.queue.filter_query = None;
            self.queue.filter_error = None;
        } else {
            match ViewQuery::parse(&text) {
                Ok(query) => {
                    self.queue.filter_query = Some(query);
                    self.queue.filter_error = None;
                }
                Err(error) => {
                    self.queue.filter_error = Some(error.message);
                    return;
                }
            }
        }
        self.queue_rows_changed();
    }

    /// Sets the filter line, as typing it would.
    pub fn set_review_queue_filter(&mut self, filter: &str) {
        self.queue.filter = rune::TextEdit::new(filter.to_string());
        self.queue_filter_edited();
    }

    /// Works the rows of the chosen view out again: the queue, the view or the filter
    /// changed.
    ///
    /// The start page's cursor stays on what it was on: the same repository or action, or
    /// the same pull request wherever its row is now. A row that is gone leaves it on the
    /// row that took its place, or on the Review Queue button above Suggested reviews when
    /// they have no rows left.
    pub(crate) fn queue_rows_changed(&mut self) {
        if self.queue.queue.expire_snoozes(self.clock.now()) {
            let _ = self.save_queue_snoozes();
        }
        let anchor = self.start_anchor();
        let page_anchor = self.queue_page_anchor();
        self.queue.revision = self.queue.revision.wrapping_add(1);
        self.queue.suggest_text = None;
        let ui = &mut self.queue;
        ui.counts = ui
            .views
            .iter()
            .map(|(_, query)| ui.queue.count(query, None))
            .collect();
        match ui.views.get(ui.view.min(ui.views.len().saturating_sub(1))) {
            Some((_, view)) => {
                ui.shown = shown_rows(&ui.queue, view, ui.filter_query.as_ref());
                ui.accounts = ui.queue.accounts(view);
            }
            None => {
                ui.shown.clear();
                ui.accounts.clear();
            }
        }
        match ui
            .views
            .get(ui.home_view.min(ui.views.len().saturating_sub(1)))
        {
            Some((_, view)) => {
                let mut home = shown_rows(&ui.queue, view, ui.home_filter.as_ref());
                ui.home_count = ui.queue.count(view, ui.home_filter.as_ref());
                ui.home_changed = home
                    .iter()
                    .filter(|shown| {
                        glintdiff_core::review_queue::changed_since_opened(&shown.row) == Some(true)
                    })
                    .count();
                home.truncate(HOME_ROWS);
                ui.home = home;
                ui.home_accounts = ui.queue.accounts(view);
            }
            None => {
                ui.home.clear();
                ui.home_count = None;
                ui.home_changed = 0;
                ui.home_accounts.clear();
            }
        }
        self.restore_start_anchor(anchor);
        self.restore_queue_page_anchor(page_anchor);
    }

    /// What the start page's cursor is on, in terms that outlast the rows moving.
    fn start_anchor(&self) -> StartAnchor {
        match self.start_cursor() {
            StartRow::Queue(at) => match self.queue.home.get(at) {
                Some(shown) => StartAnchor::Queue {
                    key: shown.row.item.key.clone(),
                    at,
                },
                None => StartAnchor::Row(StartRow::Queue(at)),
            },
            row => StartAnchor::Row(row),
        }
    }

    /// Puts the start page's cursor back on what [`Self::start_anchor`] said it was on.
    fn restore_start_anchor(&mut self, anchor: StartAnchor) {
        let rows = self.start_rows();
        let has_queue_rows = rows.iter().any(|row| matches!(row, StartRow::Queue(_)));
        let nearest_queue_row = |at: usize| {
            if has_queue_rows {
                StartRow::Queue(at.min(self.queue.home.len().saturating_sub(1)))
            } else if rows.contains(&StartRow::ReviewQueue) {
                StartRow::ReviewQueue
            } else {
                StartRow::OpenPullRequest
            }
        };
        let row = match anchor {
            StartAnchor::Queue { key, at } => self
                .queue
                .home
                .iter()
                .position(|shown| shown.row.item.key == key)
                .filter(|_| has_queue_rows)
                .map(StartRow::Queue)
                .unwrap_or_else(|| nearest_queue_row(at)),
            StartAnchor::Row(StartRow::Queue(at)) => nearest_queue_row(at),
            StartAnchor::Row(row) => row,
        };
        match rows.iter().position(|r| *r == row) {
            Some(at) => self.start.cursor = at,
            None => self.start.cursor = self.start.cursor.min(rows.len().saturating_sub(1)),
        }
    }

    // ----- Opening a row ------------------------------------------------------------------

    /// Opens the pull request of a row of the Review Queue page the way "Open pull request"
    /// opens `owner/repo#N`: the clone that has its repository as a remote is opened and the
    /// pull request fetched there. With no clone the prompt offers "Choose its folder…".
    pub fn open_review_queue_row(&mut self, key: &QueueItemKey) {
        self.open_review_queue_row_from(key, RowOrigin::Page);
    }

    /// [`Self::open_review_queue_row`] for a row of `origin`, which is what "Next in Review
    /// Queue" goes on in: a row of the page in its chosen view (the first view when the row
    /// is not among its rows), one of Home's Suggested reviews in their view, and a
    /// suggestion of the "Open pull request" prompt in the first view.
    pub(crate) fn open_review_queue_row_from(&mut self, key: &QueueItemKey, origin: RowOrigin) {
        if self.open_pull_request_is_busy() {
            return;
        }
        let in_page = self
            .queue
            .shown
            .iter()
            .any(|shown| shown.row.item.key == *key);
        let from_home = origin == RowOrigin::Home;
        let view = match origin {
            RowOrigin::Home => self.queue.home_view(),
            RowOrigin::Page if in_page => self.queue.views.get(self.queue.view_index()),
            RowOrigin::Page | RowOrigin::Prompt => self.queue.views.first(),
        }
        .map(|(view, _)| view.name.clone())
        .unwrap_or_default();
        let reference = key.reference();
        if !self.open_pr.open {
            self.open_pull_request_prompt();
            if !self.open_pr.open {
                return;
            }
        }
        self.open_pr.input = rune::TextEdit::new(reference.to_string());
        self.open_pr.suggestion = None;
        self.open_pr.error = None;
        self.open_pr.unmatched = None;
        self.queue.opening = Some((view, key.clone()));
        self.queue.opening_home = from_home;
        self.find_repository_for(reference);
    }

    /// A pull request was fetched for review: when it is the row being opened from the queue,
    /// it is what "Next in Review Queue" goes on from.
    pub(crate) fn queue_pull_request_fetched(&mut self, review: &PullRequestKey) {
        let home = std::mem::take(&mut self.queue.opening_home);
        let Some((view, key)) = self.queue.opening.take() else {
            return;
        };
        if key.number == review.number() {
            self.queue.opened = Some(OpenedFrom {
                view,
                key,
                review: review.clone(),
                clone: self.config.repo_path.clone(),
                home,
            });
        }
    }

    /// Opening a pull request ended without a review: no row of the queue is being opened.
    pub(crate) fn queue_opening_ended(&mut self) {
        self.queue.opening = None;
        self.queue.opening_home = false;
    }

    /// No clone of `reference` was found here: when it is the row being opened from the
    /// queue, the rows of its repository say so from now on, and "Next in Review Queue" steps
    /// over them instead of looking for the same clone again.
    pub(crate) fn queue_clone_not_found(&mut self, reference: &PullRequestRef) {
        let Some((_, key)) = &self.queue.opening else {
            return;
        };
        if key.reference() == *reference && self.queue.queue.note_no_clone(key) {
            self.queue_rows_changed();
        }
    }

    /// Resolves the current tab index of the view the last row was opened from, if it is still
    /// configured.
    fn resolve_opened_view(&self) -> Option<usize> {
        let opened = self.queue.opened.as_ref()?;
        self.queue
            .views
            .iter()
            .position(|(view, _)| view.name.trim() == opened.view.trim())
    }

    /// The name of the view "Next in Review Queue" goes on in, when the review on screen is
    /// the pull request last opened from the queue and the queue is on: what the status line
    /// names once that review is published.
    pub(crate) fn next_in_queue_view(&self) -> Option<&str> {
        let opened = self.queue.opened.as_ref()?;
        let ws = self.workspace.as_ref()?;
        let review = PullRequestKey::from_target(&ws.target)?;
        let same_clone = std::path::absolute(&opened.clone).ok()
            == std::path::absolute(&self.config.repo_path).ok();
        (self.review_queue_enabled() && same_clone && review == opened.review)
            .then(|| self.resolve_opened_view())
            .flatten()
            .and_then(|index| self.queue.views.get(index))
            .map(|(view, _)| view.name.as_str())
    }

    /// "Next in Review Queue" (`N` in a review, and the palette): opens the row after the one
    /// last opened from the queue, in the view it was opened from (the chosen view when none
    /// was), under the filter line, skipping rows known to have no clone. It goes through the
    /// same flow as a press on a row, so text that would be lost is asked about first. The
    /// status line says what it opens, or why nothing opens. No host is asked.
    pub fn next_in_review_queue(&mut self) {
        if !self.review_queue_enabled() {
            self.status_message = Some(
                "The Review Queue is off: Home shows it, and Turn on there turns it on."
                    .to_string(),
            );
            return;
        }
        if self.open_pull_request_is_busy() {
            self.status_message =
                Some("A pull request is being opened: wait until it is.".to_string());
            return;
        }
        self.sync_queue_views();
        if !self.queue.loaded {
            self.load_queue_snapshot();
            if !self.queue.loaded {
                self.status_message =
                    Some("The Review Queue is being read: press N again in a moment.".to_string());
                return;
            }
        }
        // After a suggestion, and on Home before anything was opened from the queue, it goes
        // on in Home's Suggested reviews.
        let on_home = self.queue.opened.is_none()
            && !self.queue.page.open
            && self.shows_start_page()
            && self.shows_suggested_reviews();
        if on_home || self.queue.opened.as_ref().is_some_and(|opened| opened.home) {
            self.next_in_home_suggestions();
            return;
        }
        if let Some(opened) = &self.queue.opened {
            let Some(index) = self.resolve_opened_view() else {
                self.status_message = Some(format!(
                    "The view {} is no longer in the Review Queue.",
                    one_line(&opened.view)
                ));
                return;
            };
            if index != self.queue.view_index() {
                // Choosing the view asks no host: it shows what the queue holds.
                self.queue_page_view_changing();
                self.queue.view = index;
                self.queue_rows_changed();
            } else if self.queue.queue.expire_snoozes(self.clock.now()) {
                let _ = self.save_queue_snoozes();
                self.queue_rows_changed();
            }
        } else if self.queue.queue.expire_snoozes(self.clock.now()) {
            let _ = self.save_queue_snoozes();
            self.queue_rows_changed();
        }
        let Some((view, query)) = self.queue.views.get(self.queue.view_index()) else {
            self.status_message = Some("The Review Queue has no view to go on in.".to_string());
            return;
        };
        let after = self.queue.opened.as_ref().map(|opened| &opened.key);
        let next = self
            .queue
            .queue
            .next_after(query, self.queue.filter_query.as_ref(), after)
            .map(|row| row.item.key.clone());
        let Some(next) = next else {
            self.status_message = Some(nothing_next_sentence(&view.name, after));
            return;
        };
        self.status_message = Some(next_sentence(&view.name, &next));
        if self.queue.page.open
            && let Some(at) = self.queue.shown.iter().position(|r| r.row.item.key == next)
        {
            self.select_queue_page_row_in_view(at);
        }
        self.open_review_queue_row_from(&next, RowOrigin::Page);
    }

    /// "Next in Review Queue" after a row opened from Home's Suggested reviews: the next row
    /// of their view under their filter, which the page's choice of view and filter line
    /// leave alone.
    fn next_in_home_suggestions(&mut self) {
        let opened = self
            .queue
            .opened
            .as_ref()
            .map(|opened| (opened.view.clone(), opened.key.clone()));
        let Some((view, query)) = self.queue.home_view() else {
            self.status_message = Some("The Review Queue has no view to go on in.".to_string());
            return;
        };
        if let Some((opened_view, _)) = &opened
            && view.name.trim() != opened_view.trim()
        {
            self.status_message = Some(format!(
                "Home's suggestions no longer come from the view {}.",
                one_line(opened_view)
            ));
            return;
        }
        let (name, query) = (view.name.clone(), query.clone());
        if self.queue.queue.expire_snoozes(self.clock.now()) {
            let _ = self.save_queue_snoozes();
            self.queue_rows_changed();
        }
        let after = opened.map(|(_, key)| key);
        let next = self
            .queue
            .queue
            .next_after(&query, self.queue.home_filter.as_ref(), after.as_ref())
            .map(|row| row.item.key.clone());
        let Some(next) = next else {
            self.status_message = Some(nothing_next_sentence(&name, after.as_ref()));
            return;
        };
        self.status_message = Some(next_sentence(&name, &next));
        if self.shows_start_page()
            && !self.queue.page.open
            && self.shows_suggested_reviews()
            && let Some(at) = self.queue.home.iter().position(|r| r.row.item.key == next)
        {
            self.set_start_cursor(StartRow::Queue(at));
        }
        self.open_review_queue_row_from(&next, RowOrigin::Home);
    }

    // ----- Snoozing -----------------------------------------------------------------------

    /// `z` on a row, or its Snooze button: asks how long to snooze it.
    pub fn ask_snooze_review_queue_row(&mut self, key: &QueueItemKey) {
        if !self
            .queue
            .shown
            .iter()
            .chain(&self.queue.home)
            .any(|shown| shown.row.item.key == *key)
        {
            return;
        }
        self.queue.snooze = Some(PendingSnooze {
            key: key.clone(),
            tomorrow_selected: false,
        });
    }

    /// The question's answer: the row is snoozed `until`, and the snoozes are kept.
    pub fn snooze_review_queue_row(&mut self, until: SnoozeUntil) {
        let Some(pending) = self.queue.snooze.take() else {
            return;
        };
        if !self.queue.queue.snooze(&pending.key, until, &self.clock) {
            return;
        }
        self.status_message = Some(snoozed_sentence(&pending.key, until));
        let _ = self.save_queue_snoozes();
        self.queue_rows_changed();
    }

    /// The question's Cancel, or `Esc`: nothing is snoozed.
    pub fn cancel_review_queue_snooze(&mut self) {
        self.queue.snooze = None;
    }

    /// `u` on a row, or its Bring back button: the snoozed row is back in its views.
    pub fn unsnooze_review_queue_row(&mut self, key: &QueueItemKey) {
        if self.queue.queue.unsnooze(key) {
            self.status_message = Some(unsnoozed_sentence(key));
            let _ = self.save_queue_snoozes();
            self.queue_rows_changed();
        } else {
            self.status_message = Some(format!(
                "{} is not snoozed: z snoozes it.",
                one_line(&key.label())
            ));
        }
    }

    /// Whether the chosen view or the active ad-hoc filter lists snoozed rows.
    pub(crate) fn queue_view_shows_snoozed(&self) -> bool {
        self.queue.chosen().is_some_and(ViewQuery::shows_snoozed)
            || self
                .queue
                .filter_query
                .as_ref()
                .is_some_and(ViewQuery::shows_snoozed)
    }

    /// The row the start page's cursor is on, when it is on one of the queue.
    pub(crate) fn queue_row_at(&self, index: usize) -> Option<&ShownRow> {
        self.queue.home.get(index)
    }

    /// Whether Home's Suggested reviews list snoozed rows: their view or their filter asks
    /// for them.
    pub(crate) fn home_shows_snoozed(&self) -> bool {
        self.queue
            .home_view()
            .is_some_and(|(_, query)| query.shows_snoozed())
            || self
                .queue
                .home_filter()
                .is_some_and(ViewQuery::shows_snoozed)
    }

    /// The view the queue on screen shows: the page's chosen view while the page shows, else
    /// the view of Home's Suggested reviews.
    pub(crate) fn queue_view_on_screen(&self) -> Option<&ViewQuery> {
        if self.queue.page.open {
            self.queue.chosen()
        } else {
            self.queue.home_view().map(|(_, query)| query)
        }
    }

    // ----- The "Open pull request" prompt -------------------------------------------------

    /// Works the prompt's suggestions out again when what is typed changed: the rows of the
    /// first view, filtered by the words typed. A text that is no query suggests nothing.
    fn sync_open_pr_suggestions(&mut self) -> bool {
        if !self.open_pr.open || !self.review_queue_enabled() {
            let had = !self.queue.suggestions.is_empty();
            self.queue.suggestions.clear();
            self.queue.suggest_text = None;
            return had;
        }
        let typed = self.open_pr.input.text.trim().to_string();
        if self.queue.suggest_text.as_deref() == Some(typed.as_str()) {
            return false;
        }
        let Some((_, first)) = self.queue.views.first() else {
            return false;
        };
        let suggestions = if typed.is_empty() {
            shown_rows(&self.queue.queue, first, None)
        } else {
            match ViewQuery::parse(&typed) {
                Ok(filter) => shown_rows(&self.queue.queue, first, Some(&filter)),
                Err(_) => Vec::new(),
            }
        };
        self.queue.suggestions = suggestions;
        self.queue.suggest_text = Some(typed);
        self.open_pr.suggestion = self
            .open_pr
            .suggestion
            .filter(|at| *at < self.queue.suggestions.len().min(MAX_SUGGESTIONS));
        true
    }

    /// The suggestion `↑` / `↓` would move from, and how many there are to move over.
    pub(crate) fn suggestion_count(&self) -> usize {
        self.queue.suggestions.len().min(MAX_SUGGESTIONS)
    }

    /// The pull request of the suggestion at `index`.
    pub(crate) fn suggestion_key(&self, index: usize) -> Option<QueueItemKey> {
        self.queue
            .suggestions
            .get(index)
            .filter(|_| index < MAX_SUGGESTIONS)
            .map(|shown| shown.row.item.key.clone())
    }

    // ----- Views ---------------------------------------------------------------------------

    /// Save as view: opens the card that asks for a name for the chosen view with the filter
    /// line, or says why it cannot while the filter is empty or cannot be read.
    pub fn begin_save_queue_view(&mut self) {
        let index = self.queue.view_index();
        let ui = &mut self.queue;
        let Some((view, query)) = ui.views.get(index) else {
            return;
        };
        if ui.filter.text.trim().is_empty() || ui.filter_error.is_some() {
            ui.save_view_notice = Some(SAVE_FILTER_FIRST);
            ui.save_view = None;
            ui.save_view_from = None;
            return;
        }
        let mut form = ViewForm::default();
        form.begin_save_filter(&view.query, &ui.filter.text);
        ui.save_view_from = Some(query.clone());
        ui.save_view = Some(form);
        ui.save_view_name = rune::TextEdit::default();
        ui.save_view_notice = None;
        // The name is typed at once: the start page's keys do not get the letters.
        self.pending_focus = Some(QUEUE_SAVE_VIEW_NAME_KEY);
    }

    /// The name input of the Save as view card changed.
    pub(crate) fn save_view_name_changed(&mut self) {
        let ui = &mut self.queue;
        if let Some(form) = &mut ui.save_view {
            form.draft.name = ui.save_view_name.text.clone();
        }
    }

    /// Cancel on the Save as view card: nothing is saved.
    pub fn cancel_save_queue_view(&mut self) {
        self.queue.save_view = None;
        self.queue.save_view_from = None;
        self.queue.save_view_name = rune::TextEdit::default();
    }

    /// Save on the Save as view card: the view is added to the views of `config.toml` as it is
    /// saved, with nothing else changed. Saved, the new view is chosen and the filter, which
    /// it now holds, is cleared, so the rows are the ones that were on screen; refused, the
    /// card stays with the reason.
    pub fn save_queue_view(&mut self) {
        self.save_view_name_changed();
        let Some(mut form) = self.queue.save_view.take() else {
            return;
        };
        let from = self.queue.save_view_from.take();
        let paths = match &self.settings.config_path_override {
            Some(path) => glintdiff_core::config_paths::ConfigPaths::for_file(path),
            None => self.config_paths.clone(),
        };
        match save_views(&paths, &mut form, |form, views| form.submit(views)) {
            Ok(Some(saved)) => {
                self.app_config.review_queue.views = saved.views.clone();
                self.queue.save_view_name = rune::TextEdit::default();
                self.queue.filter = rune::TextEdit::default();
                self.queue_filter_edited();
                let next_views = self.app_config.review_queue.usable_views();
                // Save as view adds the view at the end of the list.
                let name = saved.views.last().map(|view| view.name.trim().to_string());
                let at = name.and_then(|name| {
                    next_views
                        .iter()
                        .rposition(|(view, _)| view.name.trim() == name)
                });
                // Copy before `sync_queue_views` (`retain_views`), so an externally removed
                // `from` view is not dropped before its listing is copied.
                let copied = match (&from, at.and_then(|at| next_views.get(at))) {
                    (Some(from), Some((_, to))) => self.queue.queue.copy_search_listing(from, to),
                    _ => false,
                };
                let dropped = self.sync_queue_views_returning_dropped();
                if copied || dropped {
                    self.save_queue_snapshot();
                }
                if let Some(at) = at {
                    // The rows are the ones that were on screen: the selection stays.
                    self.choose_review_queue_view(at, false);
                }
                self.status_message = Some(saved.message);
            }
            Ok(None) => {
                self.queue.save_view = Some(form);
                self.queue.save_view_from = from;
            }
            Err(sentence) => {
                form.fail(sentence);
                self.queue.save_view = Some(form);
                self.queue.save_view_from = from;
            }
        }
    }

    /// Edit views: Settings, at the Review Queue's views.
    pub fn edit_queue_views(&mut self) {
        self.open_settings();
        self.settings.section = crate::settings::SettingsSection::QueueViews;
        // Past the queue's switch and refresh, which lead the section, to the views.
        self.pending_scroll_key = Some(crate::settings::views::VIEWS_NOTE_KEY.to_string());
    }

    // ----- Settings -----------------------------------------------------------------------

    /// The card's Turn on: `enabled = true` is saved, and the queue is asked for.
    pub fn turn_on_review_queue(&mut self) {
        if self.review_queue_enabled() {
            return;
        }
        // The file as it is saved, with only the switch changed: what this session changed
        // without saving (a font zoomed with ⌘+) stays unsaved.
        let paths = match &self.settings.config_path_override {
            Some(path) => glintdiff_core::config_paths::ConfigPaths::for_file(path),
            None => self.config_paths.clone(),
        };
        let saved = paths.load().and_then(|mut config| {
            config.review_queue.enabled = true;
            paths.save(&config)
        });
        match saved {
            Ok(saved) => {
                self.app_config.review_queue.enabled = true;
                self.status_message =
                    Some(format!("Turned the Review Queue on. {}", saved.message()));
                if self.queue_on_screen() {
                    self.review_queue_home_shown();
                }
            }
            Err(e) => {
                self.status_message = Some(format!("The Review Queue could not be turned on: {e}"));
            }
        }
    }

    /// Settings saved the queue's switch or its views: turned off, the runs stop, the rows
    /// go and the snapshot is deleted; turned on, Home asks for it.
    pub(crate) fn review_queue_setting_saved(&mut self, was_enabled: bool) {
        self.sync_queue_views();
        let enabled = self.review_queue_enabled();
        if was_enabled && !enabled {
            self.stop_review_queue();
            self.queue.generation = self.queue.generation.wrapping_add(1);
            self.queue.loading = false;
            self.queue.loaded = false;
            self.queue.snooze_save_in_flight = false;
            self.queue.queue = ReviewQueue::default();
            self.queue.snooze = None;
            self.cancel_save_queue_view();
            self.queue.save_view_notice = None;
            self.queue_details_dropped();
            self.queue_rows_changed();
            self.delete_queue_files();
        } else if enabled && self.queue_on_screen() {
            self.review_queue_home_shown();
        }
    }

    /// `[github]` settings changed (host, backend, or token): clear previous attempt
    /// freshness so the next view check asks the hosts again, immediately if Home is shown.
    pub(crate) fn review_queue_github_setting_saved(&mut self) {
        if !self.review_queue_enabled() {
            return;
        }
        self.queue.queue.reset_freshness();
        self.queue_details_reset();
        self.queue_rows_changed();
        if self.queue_on_screen() {
            self.refresh_review_queue_view(false);
        }
    }

    // ----- Scenes -------------------------------------------------------------------------

    /// For the scenes of the queue: it is turned on and holds what `fill` gives it, with no
    /// run, no snapshot and no network.
    pub(crate) fn review_queue_scene(
        &mut self,
        enabled: bool,
        fill: impl FnOnce(&mut ReviewQueue),
    ) {
        self.app_config.review_queue.enabled = enabled;
        // Suggested reviews as they start, whatever the settings of whoever renders.
        let queue_config = &mut self.app_config.review_queue;
        queue_config.home_suggestions = true;
        queue_config.home_view.clear();
        queue_config.home_filter.clear();
        self.queue = QueueUi::default();
        self.sync_queue_views();
        self.queue.loaded = true;
        fill(&mut self.queue.queue);
        self.queue_rows_changed();
    }
}

/// What the start page's cursor is on while the rows of the queue are worked out again.
enum StartAnchor {
    /// A row that is not one of the queue's, or a queue row past the last.
    Row(StartRow),
    /// The row of a pull request, and where it was.
    Queue { key: QueueItemKey, at: usize },
}

/// The most suggestions the "Open pull request" prompt lists.
pub const MAX_SUGGESTIONS: usize = 6;

/// The rows of `view` under `filter`, each with the login it was listed for.
fn shown_rows(queue: &ReviewQueue, view: &ViewQuery, filter: Option<&ViewQuery>) -> Vec<ShownRow> {
    let accounts = queue.accounts(view);
    let viewer = |host: &str| {
        accounts
            .iter()
            .find(|account| account.host.eq_ignore_ascii_case(host))
            .and_then(|account| account.login.clone())
            .unwrap_or_default()
    };
    queue
        .rows(view, filter)
        .into_iter()
        .map(|visible| ShownRow {
            row: visible.row.clone(),
            uncertain: visible.uncertain,
            viewer: viewer(&visible.row.item.key.host),
        })
        .collect()
}

// ----- Layout --------------------------------------------------------------------------------

/// The height of a row of the page: two lines and their padding. Every row has it, with or
/// without its second line, so no row moves when what it says arrives.
pub(crate) fn row_height(theme: &GuiTheme) -> f32 {
    theme.fonts.ui.line_height + theme.fonts.small.line_height + 2.0 * 6.0 + 2.0
}

/// The height of a row of Suggested reviews: the page's, with the line of facts it has
/// apart.
pub(crate) fn home_row_height(theme: &GuiTheme) -> f32 {
    row_height(theme) + facts_line_height(theme) + 2.0
}

/// The height of the line of facts of a row of Suggested reviews, which mixes small and
/// small code text.
fn facts_line_height(theme: &GuiTheme) -> f32 {
    theme
        .fonts
        .small
        .line_height
        .max(theme.fonts.mono_small.line_height)
}

/// The card Home shows while the queue is off.
pub fn render_queue_off(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .key(QUEUE_OFF_KEY)
        .w_full()
        .padding(12.0)
        .gap(6.0)
        .radius(8.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .child(
            text("REVIEW QUEUE")
                .font(theme.section_heading(kit))
                .color(theme.muted),
        )
        .child(
            text(
                "The pull requests that wait for your review, across your repositories, in \
                 views such as Needs review and Re-review. Turning it on asks GitHub for the \
                 pull requests that involve you each time Home opens.",
            )
            .wrap()
            .font(theme.small(kit))
            .color(theme.ink_secondary),
        )
        .child(
            row().w_full().child(
                row()
                    .key(QUEUE_TURN_ON_KEY)
                    .role("button")
                    .label("Turn on the Review Queue")
                    .px(12.0)
                    .py(5.0)
                    .radius(5.0)
                    .fill(theme.accent)
                    .on_press(|st: &mut AppState| st.turn_on_review_queue())
                    .child(
                        text("Turn on")
                            .font(theme.small(kit))
                            .color(theme.on_accent),
                    ),
            ),
        )
        .child(
            text(
                if s.app_config.github.backend == glintdiff_core::config::GitHubBackend::Mcp {
                    "GitHub is read through an MCP server: the queue needs a GitHub login instead."
                } else {
                    "Uses your GitHub login (gh). Nothing is written to GitHub."
                },
            )
            .font(theme.small(kit))
            .color(theme.muted),
        )
}

/// Home's Suggested reviews: the first rows of the view `[review_queue] home_view` names
/// under `home_filter`, with the button that opens the whole queue on its page there.
/// Choosing a view and filtering the rows happen on the page.
pub fn render_suggested_reviews(s: &AppState, cursor: StartRow, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.queue;
    let view_name = ui
        .home_view()
        .map(|(view, _)| clipped_line(&view.name, 40))
        .unwrap_or_default();

    let mut heading = row().w_full().gap(8.0).center_y().child(
        text("SUGGESTED REVIEWS")
            .font(theme.section_heading(kit))
            .color(theme.muted),
    );
    let mut from = view_name.clone();
    let filter = s.app_config.review_queue.home_filter.trim();
    if ui.home_filter().is_some() {
        from = format!("{from} · {}", clipped_line(filter, 40));
    }
    heading = heading
        .child(
            text(from)
                .key(QUEUE_HOME_VIEW_KEY)
                .truncate()
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key(QUEUE_REFRESH_KEY)
                .role("button")
                .label("Refresh the Review Queue")
                .help("Refresh (r)")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(theme.bg)
                .border(1.0, theme.border_subtle)
                .on_press(|st: &mut AppState| st.refresh_review_queue())
                .child(text("↻").font(theme.small(kit)).color(theme.muted)),
        )
        .child(queue_button(
            QUEUE_OPEN_PAGE_KEY,
            OPEN_QUEUE_PAGE,
            "The whole Review Queue, with the details of a pull request (Q)",
            theme,
            kit,
            // The page as it was left, as Home's Review Queue action opens it; the line under
            // the rows and the figures open it on what they count.
            |st| st.open_review_queue_page(),
        ));

    let mut card = home_card(QUEUE_SECTION_KEY, theme).child(heading);

    // What went wrong for an account: above the rows it still has.
    for (index, account) in ui.home_accounts.iter().enumerate() {
        if let Some(error) = &account.error {
            card = card.child(
                text(error.to_string())
                    .key(queue_error_key(index))
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.warn),
            );
        }
    }

    if ui.home.is_empty() {
        let refreshing =
            ui.home_accounts.iter().any(|account| account.refreshing) || ui.run.is_some();
        let says = glintdiff_core::review_queue::text::empty_view_sentence(
            refreshing,
            ui.home_count,
            ui.home_accounts
                .iter()
                .any(|account| account.error.is_some()),
            s.home_shows_snoozed(),
        );
        return card.child(
            text(says)
                .key(QUEUE_EMPTY_KEY)
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }

    // At most HOME_ROWS rows, so they are laid out whole: no list to scroll inside the page.
    let height = home_row_height(theme);
    let mut rows = col()
        .key(QUEUE_ROWS_KEY)
        .w_full()
        .radius(8.0)
        .border(1.0, theme.border_subtle)
        .clip_rounded(8.0);
    for index in 0..ui.home.len() {
        rows = rows.child(queue_row(
            s,
            index,
            cursor == StartRow::Queue(index),
            RowPlace::Home,
            height,
            theme,
            kit,
        ));
    }
    card = card.child(rows);
    if let Some(total) = ui.home_count.filter(|total| *total > ui.home.len()) {
        card = card.child(
            row()
                .key(QUEUE_HOME_MORE_KEY)
                .role("button")
                .label(format!("All {total} on the Review Queue page"))
                .on_press(|st: &mut AppState| st.open_home_view_on_page(None))
                .child(
                    text(format!(
                        "{} of {total} · the rest are on the Review Queue page",
                        ui.home.len()
                    ))
                    .font(theme.small(kit))
                    .color(theme.accent),
                ),
        );
    }
    card
}

/// A card of Home: Suggested reviews, the recent repositories, the queue while it is off.
pub(crate) fn home_card(key: &'static str, theme: &GuiTheme) -> El {
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .padding(14.0)
        .gap(10.0)
        .radius(10.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
}

/// Where a row of the queue is drawn: what a press on it does differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowPlace {
    /// Home's Suggested reviews: a press moves the start page's cursor to the row and opens
    /// it.
    Home,
    /// The Review Queue page: a press selects the row and shows its details, a double press
    /// opens it.
    Page,
}

impl RowPlace {
    /// The rows drawn there: Home's Suggested reviews, or the page's chosen view.
    pub(crate) fn rows(self, s: &AppState) -> &[ShownRow] {
        match self {
            Self::Home => &s.queue.home,
            Self::Page => &s.queue.shown,
        }
    }
}

/// One pull request: its repository and number, title, author, size, CI, threads, why the
/// reviewer is on it and when it changed; what the clone knows on a second line.
pub(crate) fn queue_row(
    s: &AppState,
    index: usize,
    on: bool,
    place: RowPlace,
    height: f32,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let Some(shown) = place.rows(s).get(index) else {
        return el().h(height);
    };
    let item = &shown.row.item;
    let key = item.key.clone();
    let small = theme.small(kit);
    let mono = theme.mono_small(kit);

    let mut first = row().w_full().gap(8.0).center_y();
    if shown.uncertain {
        first = first.child(
            text("?")
                .help("A fact this view asks about is not known yet: the row may not belong")
                .font(theme.mono_small(kit))
                .color(theme.warn),
        );
    }
    if item.is_draft {
        first = first.child(
            row()
                .px(5.0)
                .radius(4.0)
                .fill(theme.hunk_bg)
                .child(text("draft").font(small).color(theme.hunk_fg)),
        );
    }
    first = first
        .child(
            text(item.key.label())
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(clipped_line(&item.title, 200))
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .font(theme.ui(kit))
                .color(theme.ink),
        );
    // Who wrote it, its size, CI, threads and why the reviewer is on it: after the title on
    // the page, on a line of their own on Home, whose column is narrower.
    let mut facts = vec![
        text(format!("@{}", clipped_line(&item.author.login, 40)))
            .font(small)
            .color(theme.ink_secondary),
    ];
    let size = size_text(item.size.as_ref());
    if !size.is_empty() {
        facts.push(text(size).font(mono).color(theme.muted));
    }
    let ci = ci_badge(&item.ci);
    if !ci.is_empty() {
        facts.push(text(ci).font(mono).color(match ci {
            "✓" => theme.good,
            "✗" => theme.crit,
            "?" => theme.muted,
            _ => theme.warn,
        }));
    }
    facts.push(
        text(threads_text(&item.threads))
            .font(small)
            .color(theme.muted),
    );
    let why = why_text(item, &shown.viewer);
    if !why.is_empty() {
        facts.push(
            text(why)
                .truncate()
                .min_w(0.0)
                .font(small)
                .color(theme.accent),
        );
    }
    let updated = text(s.clock.short(item.updated_at))
        .font(small)
        .color(theme.muted);
    let facts_row = match place {
        RowPlace::Page => {
            first = first.children(facts).child(updated);
            None
        }
        RowPlace::Home => {
            first = first.child(updated);
            Some(
                row()
                    .w_full()
                    .h(facts_line_height(theme))
                    .gap(8.0)
                    .center_y()
                    .clip_rounded(0.0)
                    .children(facts),
            )
        }
    };

    // What the clone knows and how long the row is snoozed; a pull request that moved on
    // since it was opened here says so first, in the accent colour.
    let second = second_line(&shown.row, s.queue.queue.snooze_of(&key), &s.clock)
        .map(|line| one_line(&line))
        .unwrap_or_default();
    let (badge, rest) = match second.strip_prefix(CHANGED_SINCE_OPENED) {
        Some(rest) => (Some(CHANGED_SINCE_OPENED), rest.to_string()),
        None => (None, second),
    };
    let mut second_row = row()
        .w_full()
        .min_h(theme.fonts.small.line_height)
        .center_y();
    if let Some(badge) = badge {
        second_row = second_row.child(text(badge).font(small).color(theme.accent));
    }
    second_row = second_row.child(
        text(rest)
            .truncate()
            .grow(1.0)
            .min_w(0.0)
            .font(small)
            .color(theme.ink_secondary),
    );
    // Snooze, or Bring back when this row is snoozed: a button of its own on the row.
    let bring_back = s.queue.queue.snooze_of(&key).is_some();
    let action_key = key.clone();
    let snooze_key = match place {
        RowPlace::Home => queue_row_snooze_key(&key),
        RowPlace::Page => crate::queue_page_ui::page_row_snooze_key(&key),
    };
    second_row = second_row.child(
        row()
            .key(snooze_key)
            .role("button")
            .label(if bring_back {
                format!("Bring back {}", item.key.label())
            } else {
                format!("Snooze {}", item.key.label())
            })
            .help(if bring_back {
                "Back into its views (u)"
            } else {
                "Hide it until it changes or until tomorrow (z)"
            })
            .px(6.0)
            .radius(4.0)
            .on_press(move |st: &mut AppState| {
                if let Some(at) = place
                    .rows(st)
                    .iter()
                    .position(|r| r.row.item.key == action_key)
                {
                    match place {
                        RowPlace::Home => st.set_start_cursor(StartRow::Queue(at)),
                        RowPlace::Page => st.select_queue_page_row(at),
                    }
                }
                if bring_back {
                    st.unsnooze_review_queue_row(&action_key);
                } else {
                    st.ask_snooze_review_queue_row(&action_key);
                }
            })
            .child(
                text(if bring_back { "Bring back" } else { "Snooze" })
                    .font(small)
                    .color(theme.muted),
            ),
    );
    let card = col()
        .role("button")
        .checked(on)
        .w_full()
        .h(height)
        .px(10.0)
        .py(6.0)
        .gap(2.0)
        .fill(if on { theme.selected_bg } else { theme.bg })
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .cursor(rune::Cursor::Pointer);
    let card = match place {
        RowPlace::Home => card
            .key(queue_row_key(&key))
            .label(format!(
                "Open {}, {}",
                item.key.label(),
                one_line(&item.title)
            ))
            .on_press(move |st: &mut AppState| {
                if let Some(at) = st.queue.home.iter().position(|r| r.row.item.key == key) {
                    st.set_start_cursor(StartRow::Queue(at));
                }
                st.open_review_queue_row_from(&key, RowOrigin::Home);
            }),
        RowPlace::Page => {
            let opens = key.clone();
            card.key(crate::queue_page_ui::page_row_key(&key))
                .label(format!("{}, {}", item.key.label(), one_line(&item.title)))
                .help("Selects it; a double click opens it (Enter)")
                // Only selects, also in a narrow window, where the details then take the
                // rows' place by `→` or the Details button: were they to take it on the first
                // press, the second of a double click would land on them.
                .on_press(move |st: &mut AppState| {
                    if let Some(at) = st.queue.shown.iter().position(|r| r.row.item.key == key) {
                        st.select_queue_page_row(at);
                    }
                })
                .on_double_press(move |st: &mut AppState| st.open_review_queue_row(&opens))
        }
    };
    let card = card.child(first);
    match facts_row {
        Some(facts) => card.child(facts).child(second_row),
        None => card.child(second_row),
    }
}

/// Mounts the question how long to snooze a row, while it is asked: a dialog over Home, so
/// nothing in the list moves while it shows. Its keys are the start page's (`start_key`).
pub fn mount_snooze_question(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(pending) = &s.queue.snooze else {
        return;
    };
    if !s.queue_on_screen() {
        return;
    }
    let scrim = crate::dialog_ui::scrim("start-queue-snooze-scrim", theme);
    let layer = col()
        .key("start-queue-snooze-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .items_center()
        .child(crate::dialog_ui::modal(
            snooze_question(pending, theme, kit),
            QUEUE_SNOOZE_KEY,
            AppState::cancel_review_queue_snooze,
        ));
    overlays.push(scrim);
    overlays.push(layer);
}

/// The question how long to snooze a row: until it changes, or until tomorrow.
fn snooze_question(pending: &PendingSnooze, theme: &GuiTheme, kit: &Kit) -> El {
    let small = theme.small(kit);
    let answer = |key: &'static str, label: &'static str, until: SnoozeUntil, on: bool| {
        row()
            .key(key)
            .role("button")
            .label(label)
            .checked(on)
            .px(10.0)
            .py(4.0)
            .radius(5.0)
            .fill(if on { theme.accent } else { theme.panel })
            .border(
                1.0,
                if on {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .on_press(move |st: &mut AppState| st.snooze_review_queue_row(until))
            .child(
                text(label)
                    .font(small)
                    .color(if on { theme.on_accent } else { theme.ink }),
            )
    };
    col()
        .key(QUEUE_SNOOZE_KEY)
        .role("dialog")
        .label("Snooze")
        .w(520.0)
        .padding(14.0)
        .gap(10.0)
        .radius(9.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .child(
            text(format!("Snooze {}", one_line(&pending.key.label())))
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(
                "It leaves every view but Snoozed until it changes on the host, or until \
                 midnight here. Nothing is sent to the host.",
            )
            .wrap()
            .font(small)
            .color(theme.ink_secondary),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(answer(
                    QUEUE_SNOOZE_CHANGED_KEY,
                    "Until it changes (c)",
                    SnoozeUntil::Changed,
                    !pending.tomorrow_selected,
                ))
                .child(answer(
                    QUEUE_SNOOZE_TOMORROW_KEY,
                    "Until tomorrow (t)",
                    SnoozeUntil::Tomorrow,
                    pending.tomorrow_selected,
                ))
                .child(el().grow(1.0))
                .child(
                    row()
                        .key(QUEUE_SNOOZE_CANCEL_KEY)
                        .role("button")
                        .label("Cancel (Esc)")
                        .px(10.0)
                        .py(4.0)
                        .radius(5.0)
                        .on_press(|st: &mut AppState| st.cancel_review_queue_snooze())
                        .child(text("Cancel (Esc)").font(small).color(theme.muted)),
                ),
        )
}

/// The suggestions under the "Open pull request" prompt's field.
pub fn render_suggestions(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let suggestions = &s.queue.suggestions;
    if suggestions.is_empty() {
        return None;
    }
    let mut list = col().key("open-pr-suggestions").w_full().gap(4.0).child(
        text("From your Review Queue (↑ ↓ to choose):")
            .font(theme.small(kit))
            .color(theme.muted),
    );
    for (index, shown) in suggestions.iter().take(MAX_SUGGESTIONS).enumerate() {
        let on = s.open_pr.suggestion == Some(index);
        let item = &shown.row.item;
        let key = item.key.clone();
        list = list.child(
            row()
                .key(queue_suggestion_key(index))
                .role("button")
                .label(format!(
                    "Open {}, {}",
                    item.key.label(),
                    one_line(&item.title)
                ))
                .checked(on)
                .w_full()
                .px(8.0)
                .py(4.0)
                .gap(8.0)
                .radius(5.0)
                .center_y()
                .fill(if on { theme.selected_bg } else { theme.panel })
                .border(
                    1.0,
                    if on {
                        theme.border_focus
                    } else {
                        theme.border_subtle
                    },
                )
                .on_press(move |st: &mut AppState| {
                    st.open_review_queue_row_from(&key, RowOrigin::Prompt);
                })
                .child(text(item.key.label()).font(theme.small(kit)).color(if on {
                    theme.accent
                } else {
                    theme.ink
                }))
                .child(
                    text(clipped_line(&item.title, 200))
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                )
                .child(
                    text(local_line(&shown.row).unwrap_or_default())
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        );
    }
    Some(list)
}

// ----- Scenes --------------------------------------------------------------------------------

/// What the scenes of the queue show, built from core's shared sample queue: no host is asked.
pub use glintdiff_core::review_queue::sample::SampleQueue as QueueScene;

/// Fills `queue` for `scene` from core's shared sample fixtures.
pub(crate) fn fill_scene_queue(queue: &mut ReviewQueue, scene: QueueScene) {
    *queue = glintdiff_core::review_queue::sample::sample_queue(scene);
    if scene == QueueScene::Rows {
        glintdiff_core::review_queue::sample::list_mine(queue);
    }
}

/// A small button of the section.
pub(crate) fn queue_button(
    key: &'static str,
    label: &'static str,
    help: &'static str,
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
            text(label)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
}

/// The card of Save as view: the name to give the view, the query it keeps, what that query
/// does, and Save and Cancel.
pub(crate) fn save_view_card(s: &AppState, form: &ViewForm, theme: &GuiTheme, kit: &Kit) -> El {
    let views = &s.app_config.review_queue.views;
    let name = TextInput::new(&s.queue.save_view_name)
        .label("Name of the new view")
        .placeholder("Name of the view")
        .width(Some(260.0))
        .on_edit(|st: &mut AppState| &mut st.queue.save_view_name)
        .on_change(|st: &mut AppState, _| st.save_view_name_changed())
        .on_submit(|st: &mut AppState, _| st.save_queue_view())
        .build(kit)
        .key(QUEUE_SAVE_VIEW_NAME_KEY);
    let mut card = col()
        .key(QUEUE_SAVE_VIEW_CARD_KEY)
        .w_full()
        .gap(6.0)
        .px(12.0)
        .py(10.0)
        .radius(8.0)
        .fill(theme.panel)
        .border(1.0, theme.accent)
        // One `Esc` closes the card from its field, which would otherwise only lose the focus.
        .on_key_preview(|st: &mut AppState, e: &rune::KeyEvent, tx: &mut Tx| {
            if e.key != rune::Key::Escape {
                return false;
            }
            st.cancel_save_queue_view();
            tx.focus_when_shown(st.queue_keys_key(), false);
            true
        })
        .child(
            text(SAVE_AS_VIEW)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(name)
        .child(
            text(form.draft.query.clone())
                .key("queue-page-save-view-query")
                .wrap()
                .font(theme.mono_small(kit))
                .color(theme.ink_secondary),
        );
    if let Some(check) = form.draft_query_check() {
        let color = match check {
            QueryCheck::Problem(_) => theme.crit,
            QueryCheck::CustomSearch => theme.info,
            QueryCheck::Involvement | QueryCheck::Snoozed => theme.muted,
        };
        card = card.child(
            text(check.sentence().to_string())
                .key("queue-page-save-view-check")
                .wrap()
                .font(theme.small(kit))
                .color(color),
        );
    }
    let problem = form.draft_name_problem(views).or_else(|| {
        form.notice
            .as_ref()
            .filter(|notice| notice.is_error)
            .map(|notice| notice.text.clone())
    });
    if let Some(problem) = problem {
        card = card.child(
            text(problem)
                .key("queue-page-save-view-problem")
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }
    card.child(
        row()
            .gap(8.0)
            .child(queue_button(
                "queue-page-save-view-save",
                "Save",
                "Save the view to the settings file",
                theme,
                kit,
                |st| st.save_queue_view(),
            ))
            .child(queue_button(
                "queue-page-save-view-cancel",
                "Cancel",
                "Close without saving a view",
                theme,
                kit,
                |st| st.cancel_save_queue_view(),
            )),
    )
}
