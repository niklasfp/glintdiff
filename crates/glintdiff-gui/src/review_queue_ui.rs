//! The Review Queue in the window: the pull requests that wait for the reviewer, across their
//! repositories, as Home (`home_ui.rs`) shows them and the switcher suggests them.
//!
//! Everything it shows comes from `glintdiff_core::review_queue`: the rows and their order
//! ([`ReviewQueue::rows`]), the counts, the status line, the words of a row
//! (`review_queue::text`) and the views ([`ReviewQueueConfig::usable_views`]). This module
//! holds what the window adds: which view and filter are chosen, the runs on their way, what
//! opening a row does, and how a row looks.
//!
//! - **Off until asked.** While `[review_queue] enabled` is off nothing is read or fetched.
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
//! - **Next in Review Queue** (`N` in a review and on Home, and the palette) opens the row
//!   after the one last opened from the queue, in the view it was opened from, through the same
//!   flow as a press on a row; once a review opened that way is published, the status line
//!   names the key. Neither asks a host.
//!
//! [`ReviewQueueConfig::usable_views`]: glintdiff_core::config::ReviewQueueConfig::usable_views

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use chrono::{DateTime, Utc};
use glintdiff_core::config::AppConfig;
use glintdiff_core::providers::github_queue::queue_providers;
use glintdiff_core::pull_request::{PullRequestKey, PullRequestRef};
use glintdiff_core::review_queue::detail::ci_text;
use glintdiff_core::review_queue::filters::{Chip, Menu, Mistake, Written, mistake};
use glintdiff_core::review_queue::local::LocalScan;
use glintdiff_core::review_queue::query::{Source, ViewQuery};
use glintdiff_core::review_queue::run::{ProviderSlots, QueueEvent, QueueRequest, ReviewQueueRun};
use glintdiff_core::review_queue::text::{
    CHANGED_SINCE_OPENED, HELD_VIEW_REFRESH_NOTE, ci_badge, clipped_line, local_line,
    next_sentence, nothing_next_sentence, one_line, second_line, size_text, snoozed_sentence,
    threads_text, unsnoozed_sentence,
};
use glintdiff_core::review_queue::view_settings::{
    QueryCheck, SAVE_AS_VIEW, SAVE_FILTER_FIRST, SavedViews, ViewForm,
};
use glintdiff_core::review_queue::{
    AccountStatus, Known, QueueItemKey, QueueRow, QueueView, ReviewQueue, SnoozeChanges,
    SnoozeUntil, Snoozes,
};
use glintdiff_core::worker::WorkerNotify;
use rune::{El, Tx, col, el, icon, row, text};
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::filter_ui::{FilterField, FilterHelp};
use crate::frame_ui::SPLITTER_WIDTH;
use crate::home_ui::{HomePlace, PLACES_WIDTH, home_row_key};
use crate::pane_line::PaneLine;
use crate::theme::GuiTheme;

/// Rune key of the filter line's text field.
pub const QUEUE_FILTER_KEY: &str = "queue-filter";
/// Rune key of the button that saves the chosen view and the filter as a view.
pub const QUEUE_SAVE_VIEW_KEY: &str = "queue-save-view";
/// Rune key of the button that shows the views in Settings.
pub const QUEUE_EDIT_VIEWS_KEY: &str = "queue-edit-views";
/// Rune key of the card that asks for the name of the view Save as view keeps.
pub const QUEUE_SAVE_VIEW_CARD_KEY: &str = "queue-save-view-card";
/// Rune key of the name input of that card.
pub const QUEUE_SAVE_VIEW_NAME_KEY: &str = "queue-save-view-name";
/// Rune key of what the filter line says when what was typed does not parse.
pub const QUEUE_FILTER_ERROR_KEY: &str = "queue-filter-error";
/// Rune key of the question how long to snooze a row.
pub const QUEUE_SNOOZE_KEY: &str = "queue-snooze";
/// Rune key of the question's "Until it changes".
pub const QUEUE_SNOOZE_CHANGED_KEY: &str = "queue-snooze-changed";
/// Rune key of the question's "Until tomorrow".
pub const QUEUE_SNOOZE_TOMORROW_KEY: &str = "queue-snooze-tomorrow";
/// Rune key of the question's Cancel.
pub const QUEUE_SNOOZE_CANCEL_KEY: &str = "queue-snooze-cancel";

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
}

/// Where a row of the Review Queue was opened from, which says the view "Next in Review
/// Queue" goes on in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowOrigin {
    /// Home, or "Next in Review Queue" going on from one of its rows.
    Home,
    /// A suggestion of the switcher, which come from the first view.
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
    /// The views Home lists, with their parsed queries.
    views: Vec<(QueueView, ViewQuery)>,
    /// The chosen view, as its place among them.
    view: usize,
    /// The view Home opens on (`[review_queue] home_view`), as the setting names it and what it
    /// asks for, when Home was last put on it. `None` until it was.
    opens_on: Option<(String, ViewQuery)>,
    /// The filter line.
    pub filter: rune::TextEdit,
    /// The text the filter was last read from.
    filter_text: String,
    /// What of the filter line can be read, which is what the rows and the chips show; `None`
    /// while nothing can.
    filter_query: Option<ViewQuery>,
    /// What of the line cannot be read, and what would be right.
    pub(crate) mistake: Option<Mistake>,
    /// The filters that are set, as the chips under the line show them.
    pub(crate) chips: Vec<Chip>,
    /// The open menu of filters: its groups with their counts, worked out with the rows.
    pub(crate) menu: Option<Menu>,
    /// The row of the menu the keyboard goes to once it shows.
    pub(crate) menu_focus: Option<String>,
    /// What the line keeps for its list of what can be typed.
    pub(crate) help: FilterHelp,
    /// The rows of the chosen view under the filter, worked out when they change.
    pub(crate) shown: Vec<ShownRow>,
    /// How many rows each view has, as the list of views says; worked out with the rows.
    pub(crate) counts: Vec<Option<usize>>,
    /// The accounts of the chosen view as Home says; worked out with the rows.
    pub(crate) accounts: Vec<AccountStatus>,
    /// A refresh was asked for before the snapshot was read: it is forced once it has been.
    pub(crate) pending_force: bool,
    /// The rows of the first view that the "Open pull request" prompt suggests.
    suggestions: Vec<ShownRow>,
    /// Counts the changes of `suggestions`.
    suggestions_version: u64,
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
    /// That view is being written: the card waits for the answer.
    pub(crate) save_view_writing: bool,
    /// The name input of that card.
    pub save_view_name: rune::TextEdit,
}

impl QueueUi {
    /// The rows of the chosen view, in order.
    pub fn rows(&self) -> &[ShownRow] {
        &self.shown
    }

    #[cfg(test)]
    pub(crate) fn rows_mut(&mut self) -> &mut [ShownRow] {
        &mut self.shown
    }

    /// The views Home lists.
    pub fn views(&self) -> &[(QueueView, ViewQuery)] {
        &self.views
    }

    /// The chosen view, as its place among them.
    pub fn view_index(&self) -> usize {
        self.view.min(self.views.len().saturating_sub(1))
    }

    /// Another number after every change of [`Self::suggestions`].
    pub(crate) fn suggestions_version(&self) -> u64 {
        self.suggestions_version
    }

    /// The pull requests the switcher suggests.
    pub fn suggestions(&self) -> &[ShownRow] {
        &self.suggestions
    }

    /// Whether a run that asks the hosts is on its way.
    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// Whether something is typed in the filter line, and can be read.
    pub(crate) fn has_usable_filter(&self) -> bool {
        self.filter_query.is_some() && self.mistake.is_none()
    }

    pub(crate) fn chosen(&self) -> Option<&ViewQuery> {
        self.views.get(self.view_index()).map(|(_, query)| query)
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
        if self.shows_home() {
            self.review_queue_home_shown();
        }
        self
    }

    /// For tests: the queue asks `providers` instead of the hosts, and keeps no snapshot
    /// unless [`Self::with_review_queue_snapshot`] named one first.
    pub fn with_review_queue_providers(mut self, providers: QueueProviders) -> Self {
        self.queue.providers = Some(providers);
        if self.shows_home() {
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
        let opens_on = self.home_view_setting(&views);
        if views == self.queue.views {
            if let Some(at) = opens_on {
                self.choose_view_quietly(at);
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
        self.queue.view = opens_on.unwrap_or_else(|| self.queue.view_index());
        // The chosen view was removed or moved: what is chosen now is another view. A view
        // that was only renamed shows the same rows, so its selection stays.
        let now_chosen = self
            .queue
            .views
            .get(self.queue.view_index())
            .map(|(_, q)| q);
        if now_chosen != chosen.as_ref() {
            self.home_view_changing();
        }
        self.queue_rows_changed();
        dropped
    }

    /// Reads the view Home opens on from the settings again. Returns its place among `views`
    /// when Home is to be put on it: the first time in a window, and once the setting names
    /// another view. A view that was only renamed is the same one.
    fn home_view_setting(&mut self, views: &[(QueueView, ViewQuery)]) -> Option<usize> {
        let config = &self.app_config.review_queue;
        let at = config.home_view_index(views);
        let (_, query) = views.get(at)?;
        let now = (config.home_view.trim().to_string(), query.clone());
        let another = match &self.queue.opens_on {
            Some((name, query)) => *name != now.0 && *query != now.1,
            None => true,
        };
        self.queue.opens_on = Some(now);
        another.then_some(at)
    }

    /// Chooses the view at `index` with what the queue holds, asking nothing.
    fn choose_view_quietly(&mut self, index: usize) {
        if index != self.queue.view_index() {
            self.home_view_changing();
            self.queue.view = index;
            self.queue_rows_changed();
        }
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
        if self.shows_home() && self.review_queue_enabled() {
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

    /// The list of repositories changed while Home shows: the rows are looked up in the clones
    /// again.
    pub(crate) fn queue_clones_changed(&mut self) {
        if self.review_queue_enabled() && self.queue.providers.is_some() && self.queue.loaded {
            self.start_queue_local();
        }
    }

    /// Asks for what the chosen view needs: when it is stale, or always with `force`.
    pub(crate) fn refresh_review_queue_view(&mut self, force: bool) {
        if !self.review_queue_enabled() || self.queue.providers.is_none() || !self.queue.loaded {
            return;
        }
        let Some(view) = self.queue.chosen().cloned() else {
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
                self.say_failed(format!(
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
            self.say_failed(format!(
                "The Review Queue's saved list could not be deleted: {e}"
            ));
        }
        if let Some(file) = snooze_file
            && let Err(e) = Snoozes::delete(&file)
        {
            self.say_failed(format!(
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
                            self.say_failed(format!(
                                "Could not keep the snoozed pull requests for the next start: {err}"
                            ));
                            changed = true;
                        }
                    }
                }
                QueueFileOutcome::Deleted { error } => {
                    if let Some(error) = error {
                        self.say_failed(error);
                        changed = true;
                    }
                }
            }
        }
        if !self.shows_home() && (self.queue.run.is_some() || self.queue.local_run.is_some()) {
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

    /// Shows the view at `index` from its first row, and asks for what it needs when it is
    /// stale.
    pub fn select_review_queue_view(&mut self, index: usize) {
        self.choose_review_queue_view(index, true);
    }

    /// [`Self::select_review_queue_view`]; `first_row` false keeps the cursor on
    /// the pull request it is on, for a view that lists the rows on screen (Save as view).
    fn choose_review_queue_view(&mut self, index: usize, first_row: bool) {
        if index >= self.queue.views.len() {
            return;
        }
        if index == self.queue.view_index() {
            self.show_home_place(HomePlace::Queue);
            return;
        }
        self.leave_home_questions();
        if first_row {
            self.home_view_changing();
        } else {
            self.home_choice_stands();
        }
        self.queue.view = index;
        self.show_home_place(HomePlace::Queue);
        self.queue_rows_changed();
        self.refresh_review_queue_view(false);
    }

    /// Reads the filter line again after an edit. A term that cannot be read is said to be a
    /// mistake, and the rows are the ones of the others.
    pub(crate) fn queue_filter_edited(&mut self) {
        let text = self.queue.filter.text.clone();
        if text == self.queue.filter_text {
            return;
        }
        self.quiet_row_card();
        self.queue.help.typed();
        self.queue.filter_text = text.clone();
        let written = Written::read(&text);
        self.queue.chips = written.chips();
        self.queue.filter_query = written.query();
        self.queue.mistake = mistake(&text, &self.filter_listed(FilterField::Line));
        self.home_filter_changing();
        self.queue_rows_changed();
        self.save_view_follows_filter();
    }

    /// The card of Save as view keeps what is on screen: the filter it is about changed.
    fn save_view_follows_filter(&mut self) {
        let ui = &mut self.queue;
        if ui.save_view.is_none() || ui.save_view_writing {
            return;
        }
        if !ui.has_usable_filter() {
            self.cancel_save_queue_view();
            return;
        }
        let view = ui.views.get(ui.view_index()).map(|(view, _)| view);
        if let (Some(form), Some(view)) = (&mut ui.save_view, view) {
            let name = std::mem::take(&mut form.draft.name);
            form.begin_save_filter(&view.query, &ui.filter.text);
            form.draft.name = name;
        }
    }

    /// Sets the filter line, as typing it would.
    pub fn set_review_queue_filter(&mut self, filter: &str) {
        self.write_filter(FilterField::Line, filter, filter.len());
    }

    /// Works the rows of the chosen view out again: the queue, the view or the filter
    /// changed.
    /// Home's cursor stays on its pull request, wherever its row is now.
    pub(crate) fn queue_rows_changed(&mut self) {
        if self.queue.queue.expire_snoozes(self.clock.now()) {
            let _ = self.save_queue_snoozes();
        }
        let anchor = self.home_anchor();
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
        self.work_out_filter_menu();
        self.restore_home_anchor(anchor);
    }

    // ----- Opening a row ------------------------------------------------------------------

    /// Opens the pull request of a row of Home the way the switcher opens `owner/repo#N`: the
    /// clone that has its repository as a remote is opened and the pull request fetched there.
    /// With no clone the switcher offers "Choose its folder…".
    pub fn open_review_queue_row(&mut self, key: &QueueItemKey) {
        self.home_choice_stands();
        self.open_review_queue_row_from(key, RowOrigin::Home);
    }

    /// [`Self::open_review_queue_row`] for a row of `origin`, which is what "Next in Review
    /// Queue" goes on in: a row of Home in the chosen view (the first view when the row is not
    /// among its rows), and a suggestion of the switcher in the first view.
    pub(crate) fn open_review_queue_row_from(&mut self, key: &QueueItemKey, origin: RowOrigin) {
        if self.open_pull_request_is_busy() {
            return;
        }
        let in_view = self
            .queue
            .shown
            .iter()
            .any(|shown| shown.row.item.key == *key);
        let view = match origin {
            RowOrigin::Home if in_view => self.queue.views.get(self.queue.view_index()),
            RowOrigin::Home | RowOrigin::Prompt => self.queue.views.first(),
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
        self.switcher.picked = None;
        self.open_pr.error = None;
        self.open_pr.unmatched = None;
        self.queue.opening = Some((view, key.clone()));
        self.ask(None);
        self.find_repository_for(reference);
    }

    /// Another review is on screen. When it is the pull request of the row being opened from
    /// the queue, that row is what "Next in Review Queue" goes on from. A pull request that was
    /// fetched and is not shown after all, because text was kept, changes nothing.
    pub(crate) fn queue_review_shown(&mut self) {
        if self.is_fetching_pull_request() || self.is_opening_repository() {
            // The row is still on its way: this is another review.
            return;
        }
        let Some(review) = PullRequestKey::from_target(&self.config.target) else {
            self.queue_opening_ended();
            return;
        };
        let Some((view, key)) = self.queue.opening.take() else {
            return;
        };
        if key.number == review.number() {
            self.queue.opened = Some(OpenedFrom {
                view,
                key,
                review,
                clone: self.config.repo_path.clone(),
            });
        }
    }

    /// Whether the review that is resolved now is the pull request of the row being opened from
    /// Home.
    pub(crate) fn shows_row_being_opened(&self) -> bool {
        let review = self
            .workspace
            .as_ref()
            .and_then(|ws| PullRequestKey::from_target(&ws.target));
        matches!(
            (&self.queue.opening, review),
            (Some((_, key)), Some(review)) if key.number == review.number()
        )
    }

    /// Opening a pull request ended without a review: no row of the queue is being opened.
    pub(crate) fn queue_opening_ended(&mut self) {
        self.queue.opening = None;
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

    /// Resolves the place among the views of the view the last row was opened from, if it is still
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
                "The Review Queue is off: Repositories on Home (Q) has the button that turns it on."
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
                self.choose_view_quietly(index);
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
        if let Some(at) = self.queue.shown.iter().position(|r| r.row.item.key == next) {
            self.select_home_row_in_view(at);
        }
        self.open_review_queue_row_from(&next, RowOrigin::Home);
    }

    // ----- Snoozing -----------------------------------------------------------------------

    /// `z` on a row, or Snooze in its details: asks how long to snooze it.
    pub fn ask_snooze_review_queue_row(&mut self, key: &QueueItemKey) {
        if !self
            .queue
            .shown
            .iter()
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
        self.home_choice_stands();
        let _ = self.save_queue_snoozes();
        self.queue_rows_changed();
    }

    /// The question's Cancel, or `Esc`: nothing is snoozed.
    pub fn cancel_review_queue_snooze(&mut self) {
        self.queue.snooze = None;
    }

    /// `u` on a row, or Bring back in its details: the snoozed row is back in its views.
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

    // ----- The "Open pull request" prompt -------------------------------------------------

    /// Works the prompt's suggestions out again when what is typed changed: the rows of the
    /// first view, filtered by the words typed. A text that is no query suggests nothing.
    pub(crate) fn sync_open_pr_suggestions(&mut self) -> bool {
        if !self.open_pr.open || !self.review_queue_enabled() {
            let had = !self.queue.suggestions.is_empty();
            self.queue.suggestions.clear();
            self.queue.suggestions_version += u64::from(had);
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
        self.queue.suggestions_version += 1;
        self.queue.suggest_text = Some(typed);
        true
    }

    /// How many suggestions the switcher lists.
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
        if !ui.has_usable_filter() {
            self.status_message = Some(SAVE_FILTER_FIRST.to_string());
            ui.save_view = None;
            ui.save_view_from = None;
            return;
        }
        let mut form = ViewForm::default();
        form.begin_save_filter(&view.query, &ui.filter.text);
        ui.save_view_from = Some(query.clone());
        ui.save_view = Some(form);
        ui.save_view_name = rune::TextEdit::default();
        // The name is typed at once: Home's keys do not get the letters.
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
        self.queue.save_view_writing = false;
        self.queue.save_view_name = rune::TextEdit::default();
    }

    /// Save on the Save as view card: the view is added to the views of `config.toml` as it is
    /// saved, with nothing else changed. The card waits for the answer
    /// ([`Self::queue_view_saved`], [`Self::queue_view_not_saved`]).
    pub fn save_queue_view(&mut self) {
        self.save_view_name_changed();
        if self.queue.save_view_writing {
            return;
        }
        let Some(form) = self.queue.save_view.clone() else {
            return;
        };
        self.queue.save_view_writing = true;
        self.write_saved_view(form, self.queue.save_view_from.clone());
    }

    /// The view is in the settings. It is chosen and the filter, which it now holds, is cleared,
    /// so the rows are the ones that were on screen; when the card was closed meanwhile, the
    /// view is only added.
    pub(crate) fn queue_view_saved(&mut self, saved: &SavedViews, from: Option<ViewQuery>) {
        let waited = self.queue.save_view_writing;
        if waited {
            self.cancel_save_queue_view();
            self.set_review_queue_filter("");
        }
        let next_views = self.app_config.review_queue.usable_views();
        // Save as view adds the view at the end of the list.
        let name = saved.views.last().map(|view| view.name.trim().to_string());
        let at = name.and_then(|name| {
            next_views
                .iter()
                .rposition(|(view, _)| view.name.trim() == name)
        });
        // Copy before `sync_queue_views` (`retain_views`), so an externally removed `from` view
        // is not dropped before its listing is copied.
        let copied = match (&from, at.and_then(|at| next_views.get(at))) {
            (Some(from), Some((_, to))) => self.queue.queue.copy_search_listing(from, to),
            _ => false,
        };
        let dropped = self.sync_queue_views_returning_dropped();
        if copied || dropped {
            self.save_queue_snapshot();
        }
        if let Some(at) = at.filter(|_| waited) {
            // The rows are the ones that were on screen: the selection stays.
            self.choose_review_queue_view(at, false);
        }
        self.status_message = Some(saved.message.clone());
    }

    /// The view was refused, or could not be written: the card stays with the reason. A card
    /// that was closed meanwhile stays closed.
    pub(crate) fn queue_view_not_saved(&mut self, mut form: ViewForm, why: Option<String>) {
        if !std::mem::take(&mut self.queue.save_view_writing) {
            if let Some(why) = why {
                self.say_failed(why);
            }
            return;
        }
        if let Some(sentence) = why {
            form.fail(sentence);
        }
        // The name as it is typed by now.
        form.draft.name = self.queue.save_view_name.text.clone();
        self.queue.save_view = Some(form);
    }

    /// How many rows the view `name` lists now, as Home counts them.
    pub(crate) fn queue_view_count(&self, name: &str) -> Option<usize> {
        let at = self
            .queue
            .views
            .iter()
            .position(|(view, _)| view.name.trim() == name.trim())?;
        self.queue.counts.get(at).copied().flatten()
    }

    /// Edit views: Settings, at the Review Queue's views.
    pub fn edit_queue_views(&mut self) {
        self.open_settings_at(crate::settings::SettingsSection::QueueViews);
        // Past the queue's switch and refresh, which lead the page, to the views.
        self.settings.scroll_to = Some(crate::settings::views::VIEWS_NOTE_KEY.to_string());
    }

    // ----- Settings -----------------------------------------------------------------------

    /// The card's Turn on: the same as the switch in Settings.
    pub fn turn_on_review_queue(&mut self) {
        if self.review_queue_enabled() {
            return;
        }
        self.status_message = Some("Turned the Review Queue on.".to_string());
        self.change_setting(
            glintdiff_core::settings_changes::SettingId::ReviewQueueEnabled,
            |c| c.review_queue.enabled = true,
        );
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
            self.queue_details_dropped();
            self.queue_rows_changed();
            self.delete_queue_files();
        } else if enabled && self.shows_home() {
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
        if self.shows_home() {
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
        // The view Home opens on as it starts, whatever the settings of whoever renders.
        self.app_config.review_queue.home_view.clear();
        self.queue = QueueUi::default();
        self.sync_queue_views();
        self.queue.loaded = true;
        fill(&mut self.queue.queue);
        self.queue_rows_changed();
    }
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

/// The height of a row: two lines and their padding. Every row has it, with or
/// without its second line, so no row moves when what it says arrives.
pub(crate) fn row_height(theme: &GuiTheme) -> f32 {
    theme.fonts.ui.line_height + theme.fonts.small.line_height + 2.0 * 6.0 + 2.0
}

/// The space before and after what a row says, and between its facts.
const ROW_INSET: f32 = 12.0;
const FACTS_GAP: f32 = 10.0;
/// What a long name of an author keeps beside the facts, in letters as wide as they are high.
const AUTHOR_LEAST: f32 = 9.0;

/// How wide a row of the queue is on Home; without end before the first frame.
pub(crate) fn home_rows_width(s: &AppState) -> f32 {
    let places = if s.home.places_shown() {
        PLACES_WIDTH
    } else {
        0.0
    };
    let details = if s.home.narrow() {
        0.0
    } else {
        SPLITTER_WIDTH + s.pane_line_width(PaneLine::HomeDetails)
    };
    s.home.page_width() - places - details
}

/// One pull request. First its title with its repository and number, and when it changed; then
/// who wrote it, its size, checks and threads, and what this machine knows about it. Why the
/// reviewer is on it is in the details.
pub(crate) fn queue_row(
    s: &AppState,
    index: usize,
    on: bool,
    height: f32,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let Some(shown) = s.queue.shown.get(index) else {
        return el().h(height);
    };
    let item = &shown.row.item;
    let key = item.key.clone();
    let small = theme.small(kit);

    let mut first = row().w_full().gap(8.0).center_y();
    first = first.child(
        icon(
            &crate::frame_ui::PULL_REQUEST_ICON,
            theme.fonts.ui.line_height,
        )
        .color(if item.is_draft {
            theme.muted
        } else {
            theme.good
        })
        .a11y_hidden(),
    );
    if shown.uncertain {
        first = first.child(
            text("?")
                .help("A fact this view asks about is not known yet: the row may not belong")
                .font(theme.mono_small(kit))
                .color(theme.warn),
        );
    }
    first = first
        .child(
            text(clipped_line(&item.title, 200))
                .truncate()
                .min_w(0.0)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(item.key.label())
                .truncate_middle()
                .min_w(0.0)
                .font(theme.ui(kit))
                .color(theme.muted),
        )
        .child(el().grow(1.0))
        .child(
            text(s.clock.short(item.updated_at))
                .font(small)
                .color(theme.muted),
        );

    let author = clipped_line(&item.author.login, 40);
    let draft = if item.is_draft { "draft" } else { "" };
    let badge = ci_badge(&item.ci);
    let checks = match badge {
        "" => String::new(),
        badge => format!("{badge} {}", ci_text(&item.ci)),
    };
    let checks_color = match badge {
        "✓" => theme.good,
        "✗" => theme.crit,
        "?" => theme.muted,
        _ => theme.warn,
    };
    let threads = match item.threads {
        Known::Unknown => "threads not known yet".to_string(),
        Known::Known(_) => threads_text(&item.threads),
    };
    // What the clone knows and how long the row is snoozed; a pull request that moved on
    // since it was opened here says so first, in the accent colour.
    let known = second_line(
        &shown.row,
        s.pull_request_files_done(&shown.row),
        s.queue.queue.snooze_of(&key),
        &s.clock,
    )
    .map(|line| one_line(&line))
    .unwrap_or_default();
    let (changed, known) = match known.strip_prefix(CHANGED_SINCE_OPENED) {
        Some(rest) => (CHANGED_SINCE_OPENED, rest.trim_start_matches([' ', '·'])),
        None => ("", known.as_str()),
    };
    let size = size_text(item.size.as_ref());
    // Half a number reads as another one: what has no room whole is left out, and the details
    // have it. The first of these stay the longest.
    let taken = |words: &str| match words {
        "" => 0.0,
        words => rune::text::advance(words, small).ceil() + FACTS_GAP,
    };
    // A long name of the author is shortened before a fact is left out.
    let name = taken(&author).min(AUTHOR_LEAST * theme.fonts.small.size);
    let mut left = home_rows_width(s) - 2.0 * ROW_INSET + FACTS_GAP - name - taken(draft);
    let mut full = false;
    let mut whole = |words, may_end_early| {
        let mut shown: &str = words;
        // What this machine knows is several facts, the most telling one first.
        while !full && may_end_early && taken(shown) > left {
            shown = shown.rsplit_once(" · ").map_or("", |(start, _)| start);
        }
        left -= taken(shown);
        full |= left < 0.0;
        let shown = if full { "" } else { shown };
        full |= shown != words;
        shown
    };
    let checks = whole(&checks, false);
    let threads = whole(&threads, false);
    let changed = whole(changed, false);
    let known = whole(known, true);
    let size = whole(&size, false);
    let fact = |words: &str, color: rune::Color| {
        (!words.is_empty()).then(|| text(words.to_string()).font(small).color(color))
    };
    let facts = row()
        .w_full()
        .h(theme.fonts.small.line_height)
        .gap(FACTS_GAP)
        .center_y()
        .child(
            text(author)
                .truncate()
                .shrink()
                .min_w(0.0)
                .font(small)
                .color(theme.muted),
        )
        .children(fact(draft, theme.muted))
        .children(fact(size, theme.muted))
        .children(fact(checks, checks_color))
        .children(fact(threads, theme.muted))
        .children(fact(changed, theme.accent))
        .children(fact(known, theme.ink_secondary));

    let opens = key.clone();
    let left = key.clone();
    col()
        .key(home_row_key(&key))
        .role("button")
        .label(format!("{}, {}", item.key.label(), one_line(&item.title)))
        .help("Shows its details; a double click opens it (Enter)")
        .checked(on)
        .w_full()
        .h(height)
        .px(ROW_INSET)
        .py(6.0)
        .gap(2.0)
        .fill(if on { theme.selected_bg } else { theme.bg })
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .cursor(rune::Cursor::Pointer)
        // Only chooses it, also in a narrow window, where the details take the rows' place by
        // `→` or the Details button: were they to take it on the first press, the second of a
        // double click would land on them.
        .on_pointer_move_local(move |st: &mut AppState, at, tx| st.rest_on_home_row(index, at, tx))
        .on_hover_change(move |st: &mut AppState, inside, _| {
            if !inside {
                st.leave_home_row(&left);
            }
        })
        .on_press(move |st: &mut AppState| {
            st.quiet_row_card();
            if let Some(at) = st.queue.shown.iter().position(|r| r.row.item.key == key) {
                st.select_home_row(at);
            }
        })
        .on_double_press(move |st: &mut AppState| st.open_review_queue_row(&opens))
        .child(first)
        .child(facts)
}

/// Mounts the question how long to snooze a row, while it is asked: a dialog over Home, so
/// nothing in the list moves while it shows. Its keys are Home's (`home_key`).
pub fn mount_snooze_question(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(pending) = &s.queue.snooze else {
        return;
    };
    if !s.shows_home() {
        return;
    }
    let scrim = crate::dialog_ui::scrim("queue-snooze-scrim", theme);
    let layer = col()
        .key("queue-snooze-layer")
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

/// A suggestion in words: which pull request it is, its title, and what this machine has of it.
pub(crate) fn suggestion_words(s: &AppState, shown: &ShownRow) -> (String, String, Option<String>) {
    let item = &shown.row.item;
    (
        item.key.label(),
        clipped_line(&item.title, 200),
        local_line(&shown.row, s.pull_request_files_done(&shown.row)),
    )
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
            tx.focus_when_shown(crate::home_ui::HOME_KEY, false);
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
                .key("queue-save-view-query")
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
                .key("queue-save-view-check")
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
                .key("queue-save-view-problem")
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }
    card.child(
        row()
            .gap(8.0)
            .child(queue_button(
                "queue-save-view-save",
                "Save",
                "Save the view to the settings file",
                theme,
                kit,
                |st| st.save_queue_view(),
            ))
            .child(queue_button(
                "queue-save-view-cancel",
                "Cancel",
                "Close without saving a view",
                theme,
                kit,
                |st| st.cancel_save_queue_view(),
            )),
    )
}
