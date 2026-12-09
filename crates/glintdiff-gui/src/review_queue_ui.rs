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

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use glintdiff_core::config::AppConfig;
use glintdiff_core::providers::github_queue::queue_providers;
use glintdiff_core::pull_request::{PullRequestKey, PullRequestRef};
use glintdiff_core::review_queue::local::LocalScan;
use glintdiff_core::review_queue::query::ViewQuery;
use glintdiff_core::review_queue::run::{ProviderSlots, QueueEvent, QueueRequest, ReviewQueueRun};
use glintdiff_core::review_queue::text::{
    CHANGED_SINCE_OPENED, ci_badge, clipped_line, local_line, next_sentence, nothing_next_sentence,
    one_line, second_line, size_text, snoozed_sentence, threads_text, unsnoozed_sentence, why_text,
};

use glintdiff_core::review_queue::view_settings::{
    EDIT_VIEWS, QueryCheck, SAVE_AS_VIEW, SAVE_FILTER_FIRST, ViewForm, save_views,
};
use glintdiff_core::review_queue::{
    AccountStatus, QueueItemKey, QueueRow, QueueView, ReviewQueue, SnoozeUntil, Snoozes,
};
use glintdiff_core::worker::WorkerNotify;
use rune::{El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::start_ui::{START_PAGE_KEY, StartRow};
use crate::theme::GuiTheme;

/// Rune key of the Review Queue section on Home.
pub const QUEUE_SECTION_KEY: &str = "start-queue";
/// Rune key of the card Home shows while the queue is off.
pub const QUEUE_OFF_KEY: &str = "start-queue-off";
/// Rune key of the card's button that turns the queue on.
pub const QUEUE_TURN_ON_KEY: &str = "start-queue-turn-on";
/// Rune key of the filter line's text field.
pub const QUEUE_FILTER_KEY: &str = "start-queue-filter";
/// Rune key of the button that saves the chosen view and the filter as a view.
pub const QUEUE_SAVE_VIEW_KEY: &str = "start-queue-save-view";
/// Rune key of the button that shows the views in Settings.
pub const QUEUE_EDIT_VIEWS_KEY: &str = "start-queue-edit-views";
/// Rune key of the card that asks for the name of the view Save as view keeps.
pub const QUEUE_SAVE_VIEW_CARD_KEY: &str = "start-queue-save-view-card";
/// Rune key of the name input of that card.
pub const QUEUE_SAVE_VIEW_NAME_KEY: &str = "start-queue-save-view-name";
/// Rune key of what Save as view says about the filter line when it cannot start.
pub const QUEUE_SAVE_VIEW_NOTICE_KEY: &str = "start-queue-save-view-notice";
/// Rune key of what the filter line says when what was typed does not parse.
pub const QUEUE_FILTER_ERROR_KEY: &str = "start-queue-filter-error";
/// Rune key of the refresh button.
pub const QUEUE_REFRESH_KEY: &str = "start-queue-refresh";
/// Rune key of the status line.
pub const QUEUE_STATUS_KEY: &str = "start-queue-status";
/// Rune key of the scroll view the rows are in.
pub const QUEUE_SCROLL_KEY: &str = "start-queue-scroll";
/// Rune key of the list of rows, built by index.
pub const QUEUE_ROWS_KEY: &str = "start-queue-rows";
/// Rune key of what the section says in place of rows.
pub const QUEUE_EMPTY_KEY: &str = "start-queue-empty";
/// Rune key of the question how long to snooze a row.
pub const QUEUE_SNOOZE_KEY: &str = "start-queue-snooze";
/// Rune key of the question's "Until it changes".
pub const QUEUE_SNOOZE_CHANGED_KEY: &str = "start-queue-snooze-changed";
/// Rune key of the question's "Until tomorrow".
pub const QUEUE_SNOOZE_TOMORROW_KEY: &str = "start-queue-snooze-tomorrow";
/// Rune key of the question's Cancel.
pub const QUEUE_SNOOZE_CANCEL_KEY: &str = "start-queue-snooze-cancel";

/// How many rows the list shows before it scrolls.
const VISIBLE_ROWS: usize = 6;

/// Rune key of the tab of the view at `index`.
pub fn queue_view_key(index: usize) -> String {
    format!("start-queue-view-{index}")
}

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
    /// The view it was opened from, as its place among the tabs.
    pub view: usize,
    pub key: QueueItemKey,
    /// The review it was opened as, and the repository it was fetched in.
    pub review: PullRequestKey,
    pub clone: PathBuf,
}

/// The Review Queue of the window.
#[derive(Default)]
pub struct QueueUi {
    /// Builds the providers of a run. `None`: this state never asks a host (see the module
    /// documentation).
    providers: Option<QueueProviders>,
    /// Where the snapshot is kept: a window's only.
    snapshot_file: Option<PathBuf>,
    /// Where the snoozes are kept: a window's only.
    snooze_file: Option<PathBuf>,
    /// The question how long to snooze a row, while it waits for an answer.
    pub(crate) snooze: Option<PendingSnooze>,
    /// The row being opened from the queue, and the view it is opened from.
    pub(crate) opening: Option<(usize, QueueItemKey)>,
    /// The row last opened from the queue.
    pub(crate) opened: Option<OpenedFrom>,
    pub(crate) queue: ReviewQueue,
    /// The snapshot was read, or there is none to read.
    loaded: bool,
    /// The snapshot being read on a thread of its own.
    loading: Option<mpsc::Receiver<ReviewQueue>>,
    /// The run that asks the hosts, while it has not finished.
    run: Option<ReviewQueueRun>,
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
    shown: Vec<ShownRow>,
    /// How many rows each view has, as its tab says; worked out with the rows.
    counts: Vec<Option<usize>>,
    /// The accounts of the chosen view as its header says; worked out with the rows.
    accounts: Vec<AccountStatus>,
    /// A refresh was asked for before the snapshot was read: it is forced once it has been.
    pending_force: bool,
    /// The rows of the first view that the "Open pull request" prompt suggests.
    suggestions: Vec<ShownRow>,
    /// The prompt's text the suggestions were worked out for.
    suggest_text: Option<String>,
    /// Counts the times the rows were worked out, for the list's version.
    revision: u64,
    /// How many runs that ask the hosts were started.
    pub(crate) runs_started: usize,
    /// Save as view: the view being named, while its card is open.
    pub(crate) save_view: Option<ViewForm>,
    /// The name input of that card.
    pub save_view_name: rune::TextEdit,
    /// Why Save as view could not start: the filter line is empty or cannot be read.
    pub(crate) save_view_notice: Option<&'static str>,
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

    fn chosen(&self) -> Option<&ViewQuery> {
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
            if let Some(file) = &self.queue.snapshot_file {
                let _ = ReviewQueue::delete(file);
            }
            if let Some(file) = &self.queue.snooze_file {
                let _ = Snoozes::delete(file);
            }
        }
        if self.shows_start_page() {
            self.review_queue_home_shown();
        }
        self
    }

    /// For tests: the queue asks `providers` instead of the hosts, and keeps no snapshot
    /// unless [`Self::with_review_queue_snapshot`] named one first.
    pub fn with_review_queue_providers(mut self, providers: QueueProviders) -> Self {
        self.queue.providers = Some(providers);
        if self.shows_start_page() {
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
        self.queue.loading = None;
        self.queue.loaded = true;
        self.queue.queue = queue;
        self.queue_rows_changed();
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
        let views = self.app_config.review_queue.usable_views();
        if views == self.queue.views {
            return;
        }
        let keep: Vec<&ViewQuery> = views.iter().map(|(_, query)| query).collect();
        // A listing that was dropped must leave the snapshot too.
        let dropped = self.queue.queue.retain_views(&keep);
        self.queue.views = views;
        self.queue.view = self.queue.view_index();
        self.queue_rows_changed();
        if dropped {
            self.save_queue_snapshot();
        }
    }

    /// Attaches the window waker to runs that started before `setup`.
    pub(crate) fn set_queue_waker(&self, waker: WorkerNotify) {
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

    /// Reads the snapshot on a thread of its own. The refresh waits for it, because whether
    /// a view is stale depends on what it holds.
    fn load_queue_snapshot(&mut self) {
        if self.queue.loading.is_some() {
            return;
        }
        let Some(file) = self.queue.snapshot_file.clone() else {
            self.queue_snapshot_loaded(ReviewQueue::default());
            return;
        };
        let snooze_file = self.queue.snooze_file.clone();
        let (tx, rx) = mpsc::channel();
        let waker = self.repository.waker();
        let spawned = std::thread::Builder::new()
            .name("glintdiff-review-queue-snapshot".to_string())
            .spawn(move || {
                let mut queue = ReviewQueue::load(&file);
                if let Some(snooze_file) = snooze_file {
                    queue.set_snoozes(Snoozes::load(&snooze_file));
                }
                let _ = tx.send(queue);
                if let Some(waker) = waker {
                    waker();
                }
            });
        if spawned.is_err() {
            self.queue_snapshot_loaded(ReviewQueue::default());
            return;
        }
        if self.background.waits() {
            let queue = rx.recv().unwrap_or_default();
            self.queue_snapshot_loaded(queue);
        } else {
            self.queue.loading = Some(rx);
        }
    }

    fn queue_snapshot_loaded(&mut self, queue: ReviewQueue) {
        self.queue.loading = None;
        self.queue.loaded = true;
        self.queue.queue = queue;
        let views: Vec<&ViewQuery> = self.queue.views.iter().map(|(_, query)| query).collect();
        if self.queue.queue.retain_views(&views) {
            self.save_queue_snapshot();
        }
        self.queue_rows_changed();
        let force = std::mem::take(&mut self.queue.pending_force);
        if self.shows_start_page() && self.review_queue_enabled() {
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

    /// Asks for what the chosen view needs: when it is stale, or always with `force`.
    pub(crate) fn refresh_review_queue_view(&mut self, force: bool) {
        if !self.review_queue_enabled() || self.queue.providers.is_none() || !self.queue.loaded {
            return;
        }
        let Some(view) = self.queue.chosen().cloned() else {
            return;
        };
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

    /// Keeps the listings for the next start, off the UI thread. The snoozes are not written
    /// with them: only when something about them changed here, a snoozed pull request a
    /// refresh no longer lists, say.
    fn save_queue_snapshot(&mut self) {
        if !self.review_queue_enabled() {
            return;
        }
        if let Some(file) = self.queue.snapshot_file.clone() {
            let queue = self.queue.queue.clone();
            self.in_background("glintdiff-review-queue-save", move || {
                let _ = queue.save(&file);
            });
        }
        if self.queue.queue.has_snooze_changes() {
            self.save_queue_snoozes();
        }
    }

    /// Keeps what changed here about the snoozes, off the UI thread: the file is read again
    /// and only those changes are applied to it, so the snoozes another running GlintDiff kept
    /// stay. A state that waits for its answers takes those snoozes at once.
    fn save_queue_snoozes(&mut self) {
        if !self.review_queue_enabled() {
            return;
        }
        let Some(file) = self.queue.snooze_file.clone() else {
            return;
        };
        let now = self.clock.now();
        if self.background.waits() {
            let _ = self.queue.queue.save_snoozes(&file, now);
            return;
        }
        let changes = self.queue.queue.take_snooze_changes();
        if changes.is_empty() {
            return;
        }
        self.in_background("glintdiff-review-queue-snoozes", move || {
            let _ = changes.save(&file, now);
        });
    }

    /// Runs `work` on a thread of its own, or at once in a state that waits for its answers.
    fn in_background(&self, name: &str, work: impl FnOnce() + Send + 'static) {
        if self.background.waits() {
            work();
        } else {
            let _ = std::thread::Builder::new()
                .name(name.to_string())
                .spawn(work);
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

    /// Takes what the snapshot reader and the runs have sent. Returns whether anything shown
    /// changed.
    pub(crate) fn poll_review_queue(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.queue.loading {
            match rx.try_recv() {
                Ok(queue) => {
                    self.queue_snapshot_loaded(queue);
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.queue_snapshot_loaded(ReviewQueue::default());
                    changed = true;
                }
            }
        }
        if !self.shows_start_page() && (self.queue.run.is_some() || self.queue.local_run.is_some())
        {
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
        changed
    }

    // ----- Views and the filter -----------------------------------------------------------

    /// Chooses the view at `index` and asks for what it needs when it is stale.
    pub fn select_review_queue_view(&mut self, index: usize) {
        if index >= self.queue.views.len() || index == self.queue.view_index() {
            return;
        }
        self.queue.view = index;
        self.queue_rows_changed();
        self.refresh_review_queue_view(false);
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
    /// row that took its place, or on "Open pull request" when the view has no rows left.
    pub(crate) fn queue_rows_changed(&mut self) {
        if self.queue.queue.expire_snoozes(self.clock.now()) {
            self.save_queue_snoozes();
        }
        let anchor = self.start_anchor();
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
        self.restore_start_anchor(anchor);
    }

    /// What the start page's cursor is on, in terms that outlast the rows moving.
    fn start_anchor(&self) -> StartAnchor {
        match self.start_cursor() {
            StartRow::Queue(at) => match self.queue.shown.get(at) {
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
                StartRow::Queue(at.min(self.queue.shown.len().saturating_sub(1)))
            } else {
                StartRow::OpenPullRequest
            }
        };
        let row = match anchor {
            StartAnchor::Queue { key, at } => self
                .queue
                .shown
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

    /// Opens the pull request of a row the way "Open pull request" opens `owner/repo#N`: the
    /// clone that has its repository as a remote is opened and the pull request fetched
    /// there. With no clone the prompt offers "Choose its folder…".
    pub fn open_review_queue_row(&mut self, key: &QueueItemKey) {
        if self.open_pull_request_is_busy() {
            return;
        }
        // A row of the chosen view goes on in that view; a suggestion is of the first.
        let view = if self
            .queue
            .shown
            .iter()
            .any(|shown| shown.row.item.key == *key)
        {
            self.queue.view_index()
        } else {
            0
        };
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
        self.find_repository_for(reference);
    }

    /// A pull request was fetched for review: when it is the row being opened from the queue,
    /// it is what "Next in Review Queue" goes on from.
    pub(crate) fn queue_pull_request_fetched(&mut self, review: &PullRequestKey) {
        let Some((view, key)) = self.queue.opening.take() else {
            return;
        };
        if key.number == review.number() {
            self.queue.opened = Some(OpenedFrom {
                view,
                key,
                review: review.clone(),
                clone: self.config.repo_path.clone(),
            });
        }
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
            .then(|| self.queue.views.get(opened.view))
            .flatten()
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
        if let Some(opened) = &self.queue.opened
            && opened.view < self.queue.views.len()
            && opened.view != self.queue.view_index()
        {
            // Choosing the view asks no host: it shows what the queue holds.
            self.queue.view = opened.view;
            self.queue_rows_changed();
        } else if self.queue.queue.expire_snoozes(self.clock.now()) {
            self.save_queue_snoozes();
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
        if let Some(at) = self.queue.shown.iter().position(|r| r.row.item.key == next)
            && self.shows_start_page()
        {
            self.set_start_cursor(StartRow::Queue(at));
        }
        self.open_review_queue_row(&next);
    }

    // ----- Snoozing -----------------------------------------------------------------------

    /// `z` on a row, or its Snooze button: asks how long to snooze it.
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
        self.queue_rows_changed();
        self.save_queue_snoozes();
    }

    /// The question's Cancel, or `Esc`: nothing is snoozed.
    pub fn cancel_review_queue_snooze(&mut self) {
        self.queue.snooze = None;
    }

    /// `u` on a row, or its Bring back button: the snoozed row is back in its views.
    pub fn unsnooze_review_queue_row(&mut self, key: &QueueItemKey) {
        if self.queue.queue.unsnooze(key) {
            self.status_message = Some(unsnoozed_sentence(key));
            self.queue_rows_changed();
            self.save_queue_snoozes();
        } else {
            self.status_message = Some(format!(
                "{} is not snoozed: z snoozes it.",
                one_line(&key.label())
            ));
        }
    }

    /// Whether the chosen view lists snoozed rows: its rows offer Bring back, not Snooze.
    pub(crate) fn queue_view_shows_snoozed(&self) -> bool {
        self.queue.chosen().is_some_and(ViewQuery::shows_snoozed)
    }

    /// The row the start page's cursor is on, when it is on one of the queue.
    pub(crate) fn queue_row_at(&self, index: usize) -> Option<&ShownRow> {
        self.queue.shown.get(index)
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
        let ui = &mut self.queue;
        let Some((view, _)) = ui.views.get(ui.view) else {
            return;
        };
        if ui.filter.text.trim().is_empty() || ui.filter_error.is_some() {
            ui.save_view_notice = Some(SAVE_FILTER_FIRST);
            ui.save_view = None;
            return;
        }
        let mut form = ViewForm::default();
        form.begin_save_filter(&view.query, &ui.filter.text);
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
        // The card is open on the view it was asked from.
        let from = self.queue.chosen().cloned();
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
                self.sync_queue_views();
                // Save as view adds the view at the end of the list.
                let name = saved.views.last().map(|view| view.name.trim().to_string());
                let at = name.and_then(|name| {
                    self.queue
                        .views
                        .iter()
                        .rposition(|(view, _)| view.name.trim() == name)
                });
                // A custom search saved with its filter starts from the listing it was made
                // from, so it shows the rows that were on screen without asking the host.
                if let (Some(from), Some((_, to))) =
                    (&from, at.and_then(|at| self.queue.views.get(at)))
                    && self.queue.queue.copy_search_listing(from, to)
                {
                    self.save_queue_snapshot();
                }
                if let Some(at) = at {
                    self.select_review_queue_view(at);
                }
                self.status_message = Some(saved.message);
            }
            Ok(None) => self.queue.save_view = Some(form),
            Err(sentence) => {
                form.fail(sentence);
                self.queue.save_view = Some(form);
            }
        }
    }

    /// Edit views: Settings, at the Review Queue's views.
    pub fn edit_queue_views(&mut self) {
        self.open_settings();
        self.settings.section = crate::settings::SettingsSection::QueueViews;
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
                if self.shows_start_page() {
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
            self.queue.loading = None;
            self.queue.loaded = false;
            self.queue.queue = ReviewQueue::default();
            self.queue.snooze = None;
            self.queue_rows_changed();
            if let Some(file) = &self.queue.snapshot_file
                && let Err(e) = ReviewQueue::delete(file)
            {
                self.status_message = Some(format!(
                    "The Review Queue's saved list could not be deleted: {e}"
                ));
            }
            if let Some(file) = &self.queue.snooze_file
                && let Err(e) = Snoozes::delete(file)
            {
                self.status_message = Some(format!(
                    "The Review Queue's snoozes could not be deleted: {e}"
                ));
            }
        } else if enabled && self.shows_start_page() {
            self.review_queue_home_shown();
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

/// The height of a row: two lines and their padding. Every row has it, with or without its
/// second line, so no row moves when what it says arrives.
fn row_height(theme: &GuiTheme) -> f32 {
    theme.fonts.ui.line_height + theme.fonts.small.line_height + 2.0 * 6.0 + 2.0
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

/// The Review Queue section: the view tabs, the filter line, the status, and the rows.
pub fn render_queue_section(s: &AppState, cursor: StartRow, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.queue;
    let view = ui.chosen();

    // The heading, the account, the status line and the refresh button.
    let mut heading = row().w_full().gap(8.0).center_y().child(
        text("REVIEW QUEUE")
            .font(theme.section_heading(kit))
            .color(theme.muted),
    );
    let accounts = &ui.accounts;
    let logins: Vec<String> = accounts
        .iter()
        .filter_map(|account| account.login.as_deref())
        .map(|login| format!("@{}", one_line(login)))
        .collect();
    if !logins.is_empty() {
        heading = heading.child(
            text(logins.join(" · "))
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        );
    }
    let status = view
        .map(|view| ui.queue.status_line(view, &s.clock))
        .unwrap_or_default();
    heading = heading
        .child(el().grow(1.0))
        .child(
            text(status)
                .key(QUEUE_STATUS_KEY)
                .truncate()
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.muted),
        )
        .child(
            row()
                .key(QUEUE_REFRESH_KEY)
                .role("button")
                .label("Refresh the Review Queue")
                .help("Refresh (r)")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(theme.panel)
                .on_press(|st: &mut AppState| st.refresh_review_queue())
                .child(text("↻ Refresh").font(theme.small(kit)).color(theme.muted)),
        );

    // The view tabs, each with its count once its listing was fetched.
    let mut tabs = row().key("start-queue-views").w_full().gap(6.0).flex_wrap();
    let chosen = ui.view_index();
    for (index, (queue_view, _)) in ui.views.iter().enumerate() {
        let on = index == chosen;
        let count = ui.counts.get(index).copied().flatten();
        let name = clipped_line(&queue_view.name, 40);
        let label = match count {
            Some(count) => format!("{name} {count}"),
            None => name.clone(),
        };
        tabs = tabs.child(
            row()
                .key(queue_view_key(index))
                .role("tab")
                .label(label.clone())
                .checked(on)
                .help(if on {
                    "The view shown ([ and ] change it)".to_string()
                } else {
                    format!("Show {name} ([ and ] change the view)")
                })
                .px(9.0)
                .py(3.0)
                .gap(6.0)
                .radius(5.0)
                .center_y()
                .fill(if on { theme.selected_bg } else { theme.panel })
                .border(
                    1.0,
                    if on {
                        theme.accent
                    } else {
                        theme.border_subtle
                    },
                )
                .on_press(move |st: &mut AppState| st.select_review_queue_view(index))
                .child(text(name).font(theme.small(kit)).color(if on {
                    theme.accent
                } else {
                    theme.ink
                }))
                .child(
                    text(count.map(|count| count.to_string()).unwrap_or_default())
                        .font(theme.mono_small(kit))
                        .color(theme.muted),
                ),
        );
    }

    let filter = TextInput::new(&ui.filter)
        .label("Filter the Review Queue")
        .placeholder("Filter: words, author:, repo:, ci:failing, threads:unresolved… (f)")
        .width(None)
        .invalid(ui.filter_error.is_some())
        .on_edit(|st: &mut AppState| &mut st.queue.filter)
        .on_change(|st: &mut AppState, _| st.queue_filter_edited())
        .on_submit(|_: &mut AppState, tx: &mut Tx| tx.focus_when_shown(START_PAGE_KEY, false))
        .build(kit);

    let mut section = col()
        .key(QUEUE_SECTION_KEY)
        .w_full()
        .gap(8.0)
        .child(heading)
        .child(tabs)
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
                    SAVE_AS_VIEW,
                    "Keep the view with the filter as a view of its own",
                    theme,
                    kit,
                    |st| st.begin_save_queue_view(),
                ))
                .child(queue_button(
                    QUEUE_EDIT_VIEWS_KEY,
                    EDIT_VIEWS,
                    "Add, rename, reorder and remove views in Settings",
                    theme,
                    kit,
                    |st| st.edit_queue_views(),
                )),
        );
    if let Some(notice) = ui.save_view_notice {
        section = section.child(
            text(notice)
                .key(QUEUE_SAVE_VIEW_NOTICE_KEY)
                .wrap()
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }
    if let Some(form) = &ui.save_view {
        section = section.child(save_view_card(s, form, theme, kit));
    }
    if let Some(error) = &ui.filter_error {
        section = section.child(
            text(error.clone())
                .key(QUEUE_FILTER_ERROR_KEY)
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }

    // What went wrong for an account: above the rows it still has.
    for (index, account) in accounts.iter().enumerate() {
        if let Some(error) = &account.error {
            section = section.child(
                text(error.to_string())
                    .key(queue_error_key(index))
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.warn),
            );
        }
    }

    let count = ui.counts.get(chosen).copied().flatten();
    if ui.shown.is_empty() {
        let refreshing = accounts.iter().any(|account| account.refreshing) || ui.run.is_some();
        let says = match count {
            _ if refreshing => "Asking for the pull requests…",
            None if accounts.iter().any(|account| account.error.is_some()) => {
                "Nothing is listed yet."
            }
            // The view of snoozed rows asks no host: r would refresh nothing.
            None | Some(0) if view.is_some_and(ViewQuery::shows_snoozed) => {
                "No pull request is snoozed. z on a row snoozes it."
            }
            None => "Nothing is listed yet. Press r to refresh.",
            Some(0) => "No pull request waits in this view.",
            Some(_) => "No pull request in this view matches the filter.",
        };
        return section.child(
            text(says)
                .key(QUEUE_EMPTY_KEY)
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }

    let height = row_height(theme);
    let shown = ui.shown.len();
    let visible = shown.min(VISIBLE_ROWS) as f32;
    let selected = match cursor {
        StartRow::Queue(index) => Some(index),
        _ => None,
    };
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let list = col()
        .key(QUEUE_ROWS_KEY)
        .w_full()
        .gap(0.0)
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            shown,
            height,
            |st: &AppState, index| match st.queue.shown.get(index) {
                Some(shown) => Cow::Owned(queue_row_key(&shown.row.item.key)),
                None => Cow::Borrowed(""),
            },
            move |st: &AppState, index| {
                queue_row(
                    st,
                    index,
                    selected == Some(index),
                    height,
                    &row_theme,
                    &row_kit,
                )
            },
        )
        .virtual_rows_version((ui.revision, selected));
    section.child(
        kit.scroll_bar(
            col()
                .key(QUEUE_SCROLL_KEY)
                .w_full()
                .h(visible * height)
                .radius(8.0)
                .border(1.0, theme.border_subtle)
                .clip_rounded(8.0)
                .scroll(ScrollSpec::default())
                .child(list),
        ),
    )
}

/// One pull request: its repository and number, title, author, size, CI, threads, why the
/// reviewer is on it and when it changed; what the clone knows on a second line.
fn queue_row(s: &AppState, index: usize, on: bool, height: f32, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(shown) = s.queue.shown.get(index) else {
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
        )
        .child(
            text(format!("@{}", clipped_line(&item.author.login, 40)))
                .font(small)
                .color(theme.ink_secondary),
        );
    let size = size_text(item.size.as_ref());
    if !size.is_empty() {
        first = first.child(text(size).font(mono).color(theme.muted));
    }
    let ci = ci_badge(&item.ci);
    if !ci.is_empty() {
        first = first.child(text(ci).font(mono).color(match ci {
            "✓" => theme.good,
            "✗" => theme.crit,
            "?" => theme.muted,
            _ => theme.warn,
        }));
    }
    first = first.child(
        text(threads_text(&item.threads))
            .font(small)
            .color(theme.muted),
    );
    let why = why_text(item, &shown.viewer);
    if !why.is_empty() {
        first = first.child(text(why).font(small).color(theme.accent));
    }
    first = first.child(
        text(s.clock.short(item.updated_at))
            .font(small)
            .color(theme.muted),
    );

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
    // Snooze, or Bring back in a view of snoozed rows: a button of its own on the row.
    let bring_back = s.queue_view_shows_snoozed();
    let action_key = key.clone();
    second_row = second_row.child(
        row()
            .key(queue_row_snooze_key(&key))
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
                if let Some(at) = st
                    .queue
                    .shown
                    .iter()
                    .position(|r| r.row.item.key == action_key)
                {
                    st.set_start_cursor(StartRow::Queue(at));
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
    col()
        .key(queue_row_key(&key))
        .role("button")
        .label(format!(
            "Open {}, {}",
            item.key.label(),
            one_line(&item.title)
        ))
        .checked(on)
        .w_full()
        .h(height)
        .px(10.0)
        .py(6.0)
        .gap(2.0)
        .fill(if on { theme.selected_bg } else { theme.bg })
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .cursor(rune::Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            if let Some(at) = st.queue.shown.iter().position(|r| r.row.item.key == key) {
                st.set_start_cursor(StartRow::Queue(at));
            }
            st.open_review_queue_row(&key);
        })
        .child(first)
        .child(second_row)
}

/// Mounts the question how long to snooze a row, while it is asked: a dialog over Home, so
/// nothing in the list moves while it shows. Its keys are the start page's (`start_key`).
pub fn mount_snooze_question(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(pending) = &s.queue.snooze else {
        return;
    };
    if !s.shows_start_page() {
        return;
    }
    let scrim = el()
        .key("start-queue-snooze-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| st.cancel_review_queue_snooze());
    let layer = col()
        .key("start-queue-snooze-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .items_center()
        .child(snooze_question(pending, theme, kit));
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
        .on_press(|_: &mut AppState| {})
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
                        .label("Cancel")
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
                .on_press(move |st: &mut AppState| st.open_review_queue_row(&key))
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

/// What the scenes of the queue show, made up for the picture: no host is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueScene {
    /// Rows with facts known, unknown, and from the local clones.
    Rows,
    /// The hosts answered with nothing.
    Empty,
    /// The rows of an earlier refresh, and the request limit the last one ran into.
    RateLimited,
    /// No login was found: no rows, and what to do.
    SignedOut,
    /// What only this machine knows: core's sample, with a pull request that changed since
    /// it was opened here and two snoozed ones.
    LocalFirst,
}

/// Fills `queue` for `scene`, as runs that finished at `now` would have.
pub(crate) fn fill_scene_queue(
    queue: &mut ReviewQueue,
    scene: QueueScene,
    now: chrono::DateTime<chrono::Utc>,
) {
    use chrono::Duration as Minutes;
    use glintdiff_core::providers::error::{ProviderError, ProviderErrorKind};
    use glintdiff_core::review_queue::provider::QueueEnrichment;
    use glintdiff_core::review_queue::run::QueuePart;

    let host = "github.com".to_string();
    let login = "niklas".to_string();
    let needs_review = ViewQuery::parse("review-requested:@me").expect("a built-in view");
    let mine = ViewQuery::parse("author:@me").expect("a built-in view");
    let refresh_after = Duration::from_secs(60);
    let run = |queue: &mut ReviewQueue,
               view: &ViewQuery,
               at: chrono::DateTime<chrono::Utc>,
               events: Vec<QueueEvent>| {
        let Some(request) = queue.refresh_request(view, at, refresh_after, true) else {
            return;
        };
        for event in events {
            queue.apply(request.seq, event, at);
        }
        queue.apply(request.seq, QueueEvent::Finished, at);
    };
    let hosts = || QueueEvent::Hosts {
        hosts: vec![host.clone()],
    };

    if scene == QueueScene::LocalFirst {
        *queue = glintdiff_core::review_queue::sample::sample_queue(
            glintdiff_core::review_queue::sample::SampleQueue::LocalFirst,
        );
        return;
    }

    if scene == QueueScene::SignedOut {
        run(
            queue,
            &needs_review,
            now,
            vec![
                hosts(),
                QueueEvent::Failed {
                    host: host.clone(),
                    part: QueuePart::Providers,
                    error: ProviderError {
                        provider: "github".to_string(),
                        host: Some(host.clone()),
                        kind: ProviderErrorKind::Unauthenticated,
                        retry_at: None,
                        message: "GitHub authentication required: run `gh auth login` or set \
                                  GITHUB_TOKEN."
                            .to_string(),
                    },
                },
            ],
        );
        return;
    }

    let items = if scene == QueueScene::Empty {
        Vec::new()
    } else {
        scene_items(now)
    };
    let keys: Vec<QueueItemKey> = items.iter().map(|item| item.key.clone()).collect();
    let listed_at = if scene == QueueScene::RateLimited {
        now - Minutes::minutes(12)
    } else {
        now - Minutes::minutes(4)
    };
    let known = |unresolved: u32, ci: glintdiff_core::review_queue::CiRollup| QueueEnrichment {
        threads: glintdiff_core::review_queue::Known::Known(
            glintdiff_core::review_queue::ThreadCount {
                unresolved,
                total: unresolved + 1,
            },
        ),
        ci: glintdiff_core::review_queue::Known::Known(ci),
    };
    let enriched: Vec<(String, QueueEnrichment)> = items
        .iter()
        .filter_map(|item| match item.key.number {
            412 => Some((
                item.node_id.clone(),
                known(2, glintdiff_core::review_queue::CiRollup::Passing),
            )),
            398 => Some((
                item.node_id.clone(),
                known(0, glintdiff_core::review_queue::CiRollup::Failing),
            )),
            77 => Some((
                item.node_id.clone(),
                QueueEnrichment {
                    threads: glintdiff_core::review_queue::Known::Unknown,
                    ci: glintdiff_core::review_queue::Known::Known(
                        glintdiff_core::review_queue::CiRollup::Pending,
                    ),
                },
            )),
            _ => None,
        })
        .collect();
    let local: Vec<(QueueItemKey, glintdiff_core::review_queue::LocalFacts)> = keys
        .iter()
        .filter_map(|key| {
            let facts =
                |clone: Option<&str>, reviewed, drafts| glintdiff_core::review_queue::LocalFacts {
                    clone: clone.map(PathBuf::from),
                    remote: clone.map(|_| "origin".to_string()),
                    reviewed_files: reviewed,
                    flagged_files: 0,
                    open_comments: drafts,
                    unpublished_comments: drafts,
                    last_opened_head: None,
                };
            let facts = match key.number {
                412 => facts(Some("/home/dev/src/app"), 3, 2),
                398 => facts(Some("/home/dev/src/app"), 3, 0),
                77 => facts(None, 0, 0),
                _ => return None,
            };
            Some((key.clone(), facts))
        })
        .collect();
    run(
        queue,
        &needs_review,
        listed_at,
        vec![
            hosts(),
            QueueEvent::Viewer {
                host: host.clone(),
                login: login.clone(),
            },
            QueueEvent::Listed {
                host: host.clone(),
                login: login.clone(),
                search: None,
                items: items.clone(),
                truncated: false,
            },
            QueueEvent::Enriched {
                host: host.clone(),
                updates: enriched,
            },
            QueueEvent::Local { updates: local },
        ],
    );
    let mine_items = if scene == QueueScene::Empty {
        Vec::new()
    } else {
        scene_mine(now)
    };
    run(
        queue,
        &mine,
        listed_at,
        vec![
            hosts(),
            QueueEvent::Listed {
                host: host.clone(),
                login: login.clone(),
                search: Some(mine.text().trim().to_string()),
                items: mine_items,
                truncated: false,
            },
        ],
    );

    if scene == QueueScene::RateLimited {
        let until = now + Minutes::minutes(40);
        let clock = glintdiff_core::comment_time::Clock::fixed(now);
        run(
            queue,
            &needs_review,
            now,
            vec![
                hosts(),
                QueueEvent::Failed {
                    host: host.clone(),
                    part: QueuePart::List,
                    error: ProviderError {
                        provider: "github".to_string(),
                        host: Some(host.clone()),
                        kind: ProviderErrorKind::RateLimited,
                        retry_at: Some(until),
                        message: format!(
                            "GitHub's request limit is used up until {}. Try again then.",
                            clock.time_of_day(until)
                        ),
                    },
                },
            ],
        );
    }
}

/// The pull requests of the scenes that wait for the reviewer.
fn scene_items(now: chrono::DateTime<chrono::Utc>) -> Vec<glintdiff_core::review_queue::QueueItem> {
    use glintdiff_core::review_queue::{
        DiffSize, Involvement, QueueAuthor, QueueItem, RequestedReviewer, Reviewer,
    };
    let item = |repo: &str,
                number: u64,
                title: &str,
                author: &str,
                minutes_ago: i64,
                size: Option<(u32, u32, u32)>,
                requested: Reviewer| {
        let at = now - chrono::Duration::minutes(minutes_ago);
        QueueItem {
            key: QueueItemKey {
                host: "github.com".to_string(),
                repo_path: repo.to_string(),
                number,
            },
            node_id: format!("PR_{repo}_{number}"),
            url: format!("https://github.com/{repo}/pull/{number}"),
            title: title.to_string(),
            author: QueueAuthor {
                login: author.to_string(),
                is_bot: author.ends_with("[bot]") || author == "dependabot",
            },
            is_draft: false,
            created_at: at - chrono::Duration::days(1),
            updated_at: at,
            base_ref: "main".to_string(),
            head_oid: format!("{number:040x}"),
            labels: Vec::new(),
            assignees: Vec::new(),
            size: size.map(|(additions, deletions, changed_files)| DiffSize {
                additions,
                deletions,
                changed_files,
            }),
            review_decision: None,
            requested: vec![RequestedReviewer {
                who: requested,
                code_owner: false,
            }],
            involvement: Involvement {
                review_requested: true,
                reviewed: false,
            },
            my_review: None,
            threads: glintdiff_core::review_queue::Known::Unknown,
            ci: glintdiff_core::review_queue::Known::Unknown,
        }
    };
    let you = || Reviewer::User("niklas".to_string());
    let mut draft = item(
        "acme/web",
        1203,
        "New onboarding flow for teams",
        "lena",
        300,
        None,
        you(),
    );
    draft.is_draft = true;
    vec![
        item(
            "acme/app",
            412,
            "Fix token refresh race",
            "maria",
            35,
            Some((182, 40, 6)),
            you(),
        ),
        item(
            "acme/app",
            398,
            "Split billing worker",
            "jon",
            90,
            Some((940, 310, 31)),
            Reviewer::Team("acme/platform".to_string()),
        ),
        item(
            "acme/infra",
            77,
            "Bump base image",
            "dependabot",
            180,
            Some((4, 4, 1)),
            you(),
        ),
        draft,
    ]
}

/// The reviewer's own pull requests in the scenes, for the count of the Mine tab.
fn scene_mine(now: chrono::DateTime<chrono::Utc>) -> Vec<glintdiff_core::review_queue::QueueItem> {
    let mut items = scene_items(now);
    items.truncate(2);
    for item in &mut items {
        item.key.number += 1000;
        item.node_id = format!("{}_mine", item.node_id);
        item.author.login = "niklas".to_string();
        item.requested.clear();
        item.involvement.review_requested = false;
    }
    items
}

/// A small button of the section.
fn queue_button(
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
fn save_view_card(s: &AppState, form: &ViewForm, theme: &GuiTheme, kit: &Kit) -> El {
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
            tx.focus_when_shown(START_PAGE_KEY, false);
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
                .key("start-queue-save-view-query")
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
                .key("start-queue-save-view-check")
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
                .key("start-queue-save-view-problem")
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }
    card.child(
        row()
            .gap(8.0)
            .child(queue_button(
                "start-queue-save-view-save",
                "Save",
                "Save the view to the settings file",
                theme,
                kit,
                |st| st.save_queue_view(),
            ))
            .child(queue_button(
                "start-queue-save-view-cancel",
                "Cancel",
                "Close without saving a view",
                theme,
                kit,
                |st| st.cancel_save_queue_view(),
            )),
    )
}
