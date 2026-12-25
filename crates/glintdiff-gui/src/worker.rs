//! The GUI's side of the background worker in `glintdiff_core::worker`: what is asked of it,
//! what is still on its way, and how each answer changes what is shown.
//!
//! Repository work (resolving the review, listing changes and files, reading and diffing a
//! file, highlighting it, finding definitions) and the provider calls run on the worker thread.
//! A handler only sends a request and returns; the answer is applied by [`AppState::poll_worker`]
//! at the start of a later frame, which the worker asks for through Rune's waker.
//!
//! Until an answer arrives the main pane keeps what it shows. The selection
//! (`AppState::selected_path`) moves at once, so the pane can lag behind it:
//! [`AppState::pending_load`] names the file on its way, and [`AppState::shows_selected_file`]
//! says whether an action on "the file in the pane" would act on the selected one.
//!
//! Answers that were overtaken are dropped by sequence number: a newer selection, a newer
//! navigation, or a reload of the review, which invalidates everything asked before it.

use std::time::{Duration, Instant};

use glintdiff_core::comment_location::{self, Anchor};
use glintdiff_core::git::{DiffTarget, FileChangeStat};
use glintdiff_core::nav::{DefinitionMatch, PeekSnippet};
use glintdiff_core::overview::HostState;
use glintdiff_core::providers::PublishReviewRequest;
use glintdiff_core::refs::BrowseRef;
use glintdiff_core::shown_file::{ShownChange, ShownFile, mark_refusal};
use glintdiff_core::stats_fill::{
    FIRST_STATS_BATCH, StatsProgress, keep_known_stats, later_batch_size,
};
use glintdiff_core::store::{DiffSide, ReviewComment};
use glintdiff_core::whole_files::WholeFiles;
use glintdiff_core::worker::{self, WorkerFrontend, WorkerNotify, WorkerRecvError, WorkerTask};
use glintdiff_core::workspace_view::WorkspaceView;
use rune::Tx;

use crate::focus_ui::HUNKS_IN_DIFF_VIEW;
use crate::frame_ui::WindowTab;
use crate::places::MainPlace;
use crate::syntax::highlight_document;
use crate::{AppState, DefinitionPickerState, MainViewMode, first_changed_line_cursor};

/// The GUI as a frontend of the shared worker.
#[derive(Debug)]
pub enum Gui {}

/// The GUI has no job of its own for the worker.
#[derive(Debug)]
pub enum NoJob {}

impl WorkerFrontend for Gui {
    /// GUI syntax highlighting runs incrementally on its own dedicated background thread
    /// (`syntax_run::HighlightRun`) rather than blocking file loads on the shared worker.
    type Syntax = ();
    type Job = NoJob;
    type JobDone = NoJob;

    const THREAD_NAME: &'static str = "glintdiff-gui-worker";
    const PEEK_CONTEXT: (u32, u32) = (5, 16);

    fn highlight(_path: &str, _text: &str) -> Self::Syntax {}

    fn run(job: NoJob) -> NoJob {
        match job {}
    }
}

/// Requests dispatched from the GUI to the background worker.
pub type WorkerReq = worker::WorkerReq<Gui>;
/// Completed work sent back from the background worker.
pub type WorkerResp = worker::WorkerResp<Gui>;
/// Handle to the background worker thread.
pub type WorkerHandle = worker::WorkerHandle<Gui>;

/// How long a frame may wait for the answer to a request made in that frame. An answer that
/// arrives in this time is drawn by the frame that follows the input, so a quick load shows
/// neither a loading state nor the previous file once more. It is a fraction of one frame at
/// 60 Hz, and it is spent at most once per request.
pub const SAME_FRAME_WAIT: Duration = Duration::from_millis(4);

/// A file on its way into the main pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingLoad {
    /// Repo-relative path of the file.
    pub path: String,
    /// The view it opens in.
    pub view: MainViewMode,
    /// The request that is on its way, or `None` while a reload of the review holds it back.
    seq: Option<u64>,
    /// The rendered preview stays open: this is the file and view the preview shows.
    preview_kept: bool,
    /// The line cursor is a line of this file and stays (a diff's new side opened as source).
    cursor_carries: bool,
    /// The commit whose version of the file to read, for a blame peeled back to a parent.
    rev: Option<String>,
    /// The line it opens at, for a version of the file that was on screen in another one.
    line: Option<u32>,
    /// The source of a file on Changes that was no change of the review when it was asked for
    /// ([`MainPlace::unchanged`]).
    unchanged: bool,
}

impl PendingLoad {
    /// The commit whose version of the file it is.
    pub(crate) fn version(&self) -> Option<&str> {
        self.rev.as_deref()
    }
}

/// What is known of the changes of the review on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ChangeList {
    /// They were asked for when the repository was opened. A file that is opened until they
    /// arrive is asked for once they are there: what is loaded for it depends on them.
    Awaited,
    /// They have been listed at least once.
    #[default]
    Listed,
    /// They could not be listed. Changed has nothing to show and keeps its place; the
    /// other two sides do not need them.
    Failed,
}

/// What a reload of the review ends with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AfterReload {
    /// `r`: the same review, read again.
    Reloaded,
    /// Another diff target, or another review.
    Switched,
    /// A pull request that was just fetched: `notice` says what was fetched.
    PullRequest { notice: String },
    /// After a reload that failed: the worker resolves the review on screen once more, so
    /// that it works on what is shown. Says nothing when it succeeds.
    Restore,
}

/// A reload of the review the worker has not answered yet.
#[derive(Clone, Debug)]
struct PendingReload {
    seq: u64,
    /// The target that is resolved now, to go back to when the new one does not resolve.
    previous: DiffTarget,
    /// The new target is another review (a pull request, or the branch again).
    switches_review: bool,
    then: AfterReload,
}

/// A line to go to once its file is in the pane.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingJump {
    path: String,
    line: u32,
    side: DiffSide,
    /// A jump to this review comment: `line` and `side` are found in the diff of `path` once
    /// it is in the pane, and the comment's card is what is scrolled into view.
    comment: Option<i64>,
    /// A jump to this pull request thread, by the host's id: its place is found in the diff of
    /// `path` once it is in the pane (`review_threads::place_in_diff`), and its card is what
    /// is scrolled into view.
    thread: Option<String>,
    /// The column to put the cursor on, when the target has one (a search match does).
    column: Option<usize>,
    /// The line is one of the diff of a changed file, also when the file is open in Source
    /// view: a comment and a pull request thread are shown there only. A Source view that
    /// arrives in its place ends the jump.
    in_diff: bool,
    /// The view handoff: when the line is outside the diff, move to the nearest changed line
    /// instead of expanding the whole file.
    nearest: bool,
}

/// The worker and everything that is on its way to or from it.
pub struct Background {
    worker: Option<WorkerHandle>,
    /// Each request is answered before the call that made it returns. That is how headless
    /// renders, scenes and startup work: what is drawn next is the result, not a loading
    /// state. The window turns it off ([`AppState::load_in_background`]).
    wait: bool,
    /// Requests sent and not answered yet.
    outstanding: usize,
    reload_seq: u64,
    file_seq: u64,
    nav_seq: u64,
    reload: Option<PendingReload>,
    load: Option<PendingLoad>,
    /// A load was dropped because its tab was left ([`AppState::drop_load`]), and no file has
    /// arrived since: what the pane holds can be from before what was asked for.
    load_dropped: bool,
    jump: Option<PendingJump>,
    /// The list of all repository files was asked for (or is wanted once a reload is done).
    repo_files_requested: bool,
    /// The target the listing on its way is of.
    pub repo_files_request_target: Option<DiffTarget>,
    syncing: bool,
    publishing: bool,
    /// Whether the changes of the review on screen are known.
    changes: ChangeList,
    /// Which change list the stats being asked for belong to, and the rows of it whose
    /// stats could not be computed.
    stats: StatsProgress,
    /// The files the reviewer asked to see whole ("Load anyway"). Asked by every request for
    /// a file ([`AppState::request_load`]); kept in memory for the review on screen.
    pub(crate) whole_files: WholeFiles,
    /// Until when the frame that sent a request may wait for its answer.
    same_frame_until: Option<Instant>,
    /// Answers stay where they are until a test lets the next one in
    /// ([`AppState::release_answer`]).
    #[cfg(test)]
    held: bool,
    #[cfg(test)]
    released: bool,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            worker: None,
            wait: true,
            outstanding: 0,
            reload_seq: 0,
            file_seq: 0,
            nav_seq: 0,
            reload: None,
            load: None,
            load_dropped: false,
            jump: None,
            repo_files_requested: false,
            repo_files_request_target: None,
            syncing: false,
            publishing: false,
            changes: ChangeList::default(),
            stats: StatsProgress::default(),
            whole_files: WholeFiles::default(),
            same_frame_until: None,
            #[cfg(test)]
            held: false,
            #[cfg(test)]
            released: false,
        }
    }
}

impl Background {
    /// Whether each request is answered before the call that made it returns.
    pub(crate) fn waits(&self) -> bool {
        self.wait
    }

    pub(crate) fn set_wait(&mut self, wait: bool) {
        self.wait = wait;
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        // An idle worker stops at once, so waiting for it costs nothing. One that is busy is
        // left to finish on its own: closing the window must not wait for a large diff.
        if self.outstanding > 0
            && let Some(worker) = self.worker.take()
        {
            worker.detach();
        }
    }
}

impl Background {
    /// Starts a repository search on its own threads, replacing (and stopping) one still on
    /// its way: no file load waits behind it.
    pub fn start_search(
        &mut self,
        repo: glintdiff_core::git::GitRepository,
        context: glintdiff_core::git::RepoContext,
        target: DiffTarget,
        side: DiffSide,
        request: glintdiff_core::search::SearchRequest,
        seq: u64,
    ) {
        if let Some(worker) = &self.worker {
            worker.start_search(repo, context, target, side, request, seq);
        }
    }

    /// Every event of the search on its way, with its run's number.
    pub fn poll_search(&self) -> Vec<(u64, glintdiff_core::search::SearchEvent)> {
        self.worker
            .as_ref()
            .map(|worker| worker.poll_search())
            .unwrap_or_default()
    }

    /// Stops the search on its way, if any.
    pub fn cancel_search(&self) {
        if let Some(worker) = &self.worker {
            worker.cancel_search();
        }
    }
}

impl AppState {
    /// Starts the worker for the repository of `config`. Called once the repository is known
    /// to open.
    pub(crate) fn start_worker(&mut self) {
        let worker = WorkerHandle::spawn(
            self.config.repo_path.clone(),
            self.config.cli_base.clone(),
            self.config.target.clone(),
            self.app_config.issue_links.clone(),
        );
        // The worker of a repository opened in a running window wakes it like the first one.
        if let Some(waker) = self.repository.waker() {
            worker.set_notify(waker);
        }
        self.background.worker = Some(worker);
    }

    /// From now on requests are answered in the background: the call that makes one returns
    /// at once and the answer is applied by [`Self::poll_worker`]. Until then (startup,
    /// headless renders, scenes) every request is answered before its call returns.
    pub fn load_in_background(mut self) -> Self {
        self.background.wait = false;
        self
    }

    /// Has the worker ask for a frame when it has answered, so [`Self::poll_worker`] runs.
    pub fn set_worker_waker(&mut self, waker: WorkerNotify) {
        if let Some(worker) = &self.background.worker {
            worker.set_notify(waker.clone());
        }
        self.set_syntax_waker(waker.clone());
        self.set_repositories_waker(waker.clone());
        self.set_queue_waker(waker.clone());
        self.set_crash_waker(waker.clone());
        // Kept for the worker of a repository that is opened later, and for the threads
        // that look at the repositories of Home.
        self.repository.set_waker(waker);
    }

    /// Whether there is a worker to ask: a repository is open and its worker runs.
    pub(crate) fn has_worker(&self) -> bool {
        self.workspace.is_some() && self.background.worker.is_some()
    }

    /// The file on its way into the main pane, if the pane does not show the selection yet.
    pub fn pending_load(&self) -> Option<&PendingLoad> {
        self.background.load.as_ref()
    }

    /// Asks for the change list of a start, or of a repository that was just opened. A state
    /// that waits for its answers has the list, the first file and the stats when this
    /// returns; a window's call returns at once and the answers are applied by
    /// [`Self::poll_worker`].
    pub(crate) fn list_changes_at_start(&mut self) {
        self.background.changes = ChangeList::Awaited;
        self.refresh_entries();
    }

    /// For the `starting` scene: the window as its first frame has it, before the change list
    /// has arrived. A scene only shows that state; the start itself is not replayed.
    pub(crate) fn show_as_starting(&mut self) {
        self.entries.clear();
        self.answer_places_changed();
        self.summary = Default::default();
        self.selected_path = None;
        self.focused = None;
        self.source_view = None;
        self.clear_syntax();
        self.background.changes = ChangeList::Awaited;
        self.nav_rows_changed();
        self.main_file_changed();
        self.sync_symbol_list();
    }

    /// For the `stats-pending` scene: the change list as it arrives, before the line counts
    /// of its files. A file that has been reviewed comes with its counts, because its status
    /// is worked out from them; so does a submodule pointer, which has none to wait for.
    pub(crate) fn show_stats_as_pending(&mut self) {
        let mut pending = 0;
        let listed_with_stats = |e: &glintdiff_core::ReviewedFileEntry| {
            e.stat.is_submodule()
                || matches!(
                    e.status,
                    glintdiff_core::store::DerivedStatus::Reviewed
                        | glintdiff_core::store::DerivedStatus::Stale
                )
        };
        for entry in self.entries.iter_mut().filter(|e| !listed_with_stats(e)) {
            entry.stat.stats_pending = true;
            entry.stat.additions = 0;
            entry.stat.deletions = 0;
            entry.stat.net_diff_hash.clear();
            pending += 1;
        }
        self.summary.pending_stats = pending;
        let known = || self.entries.iter().filter(|e| !e.stat.stats_pending);
        self.summary.total_additions = known().map(|e| e.stat.additions).sum();
        self.summary.total_deletions = known().map(|e| e.stat.deletions).sum();
        // The order by size of change is path order while counts are missing.
        self.nav_rows_changed();
    }

    /// Whether the order by size of change can be shown: every row has line counts, or will
    /// not get any for this list.
    pub(crate) fn counts_settled(&self) -> bool {
        self.background.stats.counts_settled(&self.entries)
    }

    /// The change list of this start has not arrived yet.
    pub fn is_listing_changes(&self) -> bool {
        self.background.changes == ChangeList::Awaited
    }

    /// What the navigator says when it has no changed file to show.
    pub fn no_changes_text(&self) -> &'static str {
        if self.is_listing_changes() {
            "Listing changes..."
        } else if self.background.changes == ChangeList::Failed {
            "The changes could not be listed."
        } else if self.entries.is_empty() {
            "No changed files."
        } else {
            "No changed files match filter."
        }
    }

    /// The paths whose stats are asked for first: the files whose navigator rows are in
    /// view, or the first rows of the list before it has been laid out.
    fn stats_wanted_first(&self) -> Vec<String> {
        self.nav_paths_in_view()
            .into_iter()
            .take(FIRST_STATS_BATCH)
            .map(str::to_string)
            .collect()
    }

    /// Asks the worker for the stats the change list is still missing: at most `limit` rows,
    /// those the navigator shows first. Returns whether anything was asked for.
    fn request_stats(&mut self, limit: usize) -> bool {
        // Not for a list that is about to be replaced: the reload that is on its way would
        // wait behind work nobody will look at.
        if self.summary.pending_stats == 0 || !self.has_worker() || self.background.reload.is_some()
        {
            return false;
        }
        let first = self.stats_wanted_first();
        let first: Vec<&str> = first.iter().map(String::as_str).collect();
        let stats = self
            .background
            .stats
            .next_batch(&self.entries, &first, limit);
        if stats.is_empty() {
            return false;
        }
        let seq = self.background.stats.seq();
        // A batch of stats is not worth holding a frame for: it does not arm the short wait
        // that lets a quick file load be drawn by the frame that asked for it.
        let same_frame_until = self.background.same_frame_until;
        self.send_worker(WorkerReq::CompleteStats { seq, stats });
        self.background.same_frame_until = same_frame_until;
        true
    }

    /// Whether the worker still owes an answer.
    pub fn is_loading(&self) -> bool {
        self.background.outstanding > 0
    }

    /// The list of all repository files is on its way.
    pub fn is_listing_repo_files(&self) -> bool {
        self.background.repo_files_requested && !self.repo_files_loaded
    }

    /// The review is being resolved again (`r`, or a switch of the target) and the answer is
    /// not there yet.
    pub fn is_reloading(&self) -> bool {
        self.background.reload.is_some()
    }

    /// The review is being resolved again and the answer is of another review.
    pub(crate) fn is_switching_review(&self) -> bool {
        self.background
            .reload
            .as_ref()
            .is_some_and(|r| r.switches_review)
    }

    /// The changes of the review on screen have been listed at least once.
    pub(crate) fn changes_are_listed(&self) -> bool {
        self.background.changes == ChangeList::Listed
    }

    /// A sync of the pull request and its issues is running.
    pub fn is_syncing_external(&self) -> bool {
        self.background.syncing
    }

    /// Marks a sync and a publish as on their way without sending anything, for the scenes
    /// and tests of the activity indicator: a real one would ask a host.
    #[doc(hidden)]
    pub fn mark_external_work_for_scene(&mut self, syncing: bool, publishing: bool) {
        self.background.syncing = syncing;
        self.background.publishing = publishing;
    }

    /// A review is being published and has not been answered yet.
    pub fn is_publishing(&self) -> bool {
        self.background.publishing
    }

    /// A fetched pull request is being resolved; the review switches to it when that is done.
    pub(crate) fn is_switching_to_pull_request(&self) -> bool {
        self.background
            .reload
            .as_ref()
            .is_some_and(|r| matches!(r.then, AfterReload::PullRequest { .. }))
    }

    /// For the `loading` scene: the state right after `path` was selected, and held there.
    /// Nothing is asked of the worker, so no answer ends it.
    pub(crate) fn hold_pending_load(&mut self, path: &str) {
        self.selected_path = Some(path.to_string());
        self.background.load = Some(PendingLoad {
            path: path.to_string(),
            view: MainViewMode::Diff,
            seq: None,
            preview_kept: false,
            cursor_carries: false,
            rev: None,
            line: None,
            unchanged: false,
        });
    }

    /// The load that is on its way ends with `message` and no file, for the scenes.
    pub(crate) fn fail_pending_load(&mut self, message: &str) {
        let seq = self.background.file_seq;
        if let Some(load) = &mut self.background.load {
            load.seq = Some(seq);
            self.apply_worker_error(seq, WorkerTask::File, message.to_string());
        }
    }

    /// The commit whose version of the file the pane shows: of its source, or the one whose
    /// change of the file it is.
    pub(crate) fn pane_rev(&self) -> Option<&str> {
        match self.main_view_mode {
            MainViewMode::Diff => self.focused_rev.as_deref(),
            MainViewMode::Source => self.source_rev.as_deref(),
        }
    }

    pub(crate) fn take_load_dropped(&mut self) -> bool {
        std::mem::take(&mut self.background.load_dropped)
    }

    pub(crate) fn set_load_dropped(&mut self, dropped: bool) {
        self.background.load_dropped = dropped;
    }

    /// The path of the file the main pane shows.
    pub fn shown_path(&self) -> Option<&str> {
        match self.main_view_mode {
            MainViewMode::Source => self.source_view.as_ref().map(|sv| sv.path.as_str()),
            MainViewMode::Diff => self.focused.as_ref().map(|f| f.stat.path.as_str()),
        }
    }

    /// Whether the main pane shows the selected file. It does not while another file is on
    /// its way, or after one failed to load.
    pub fn shows_selected_file(&self) -> bool {
        self.selected_path.as_deref() == self.shown_path()
    }

    /// Whether the main pane shows the selected file and nothing is about to replace it: what
    /// [`Self::acts_on_shown_file`] asks, for a view that only shows whether it would act.
    pub(crate) fn shown_file_is_current(&self) -> bool {
        self.background.load.is_none()
            && self.background.reload.is_none()
            && self.shows_selected_file()
    }

    /// For an action on the file in the main pane (marking it reviewed, commenting on it,
    /// expanding its context, navigating from it): whether that file is the selected one and
    /// nothing is about to replace it. When another file, another version of this one or
    /// another review is on its way, the action must not run: it would act on, or store
    /// something against, content the reviewer has already left. The status bar says why
    /// nothing happened.
    pub(crate) fn acts_on_shown_file(&mut self) -> bool {
        let reason = match (&self.background.load, &self.selected_path) {
            (Some(load), _) => format!("Still loading {}.", load.path),
            _ if self.background.reload.is_some() => "The review is being reloaded.".to_string(),
            _ if self.shows_selected_file() => return true,
            (None, Some(path)) => format!("{path} is not loaded."),
            (None, None) => "No file is selected.".to_string(),
        };
        self.status_message = Some(reason);
        false
    }

    /// The change of the file in the main pane, of the version on screen: what a mark of it is
    /// stored for. `None` when what is shown is no change of the review.
    pub(crate) fn shown_change(&self) -> Option<ShownChange<'_>> {
        if self.focused_rev.is_some() {
            return None;
        }
        match self.main_view_mode {
            MainViewMode::Diff => self.focused.as_ref().map(|focused| focused.change()),
            MainViewMode::Source => self.source_view.as_ref()?.change(),
        }
    }

    /// [`Self::acts_on_shown_file`] for an action on a hunk of the diff in `focused`, which the
    /// Source view does not show, also not of the same file.
    pub(crate) fn acts_on_focused_diff(&mut self) -> bool {
        if !self.acts_on_shown_file() {
            return false;
        }
        let focused = self.focused.as_ref().map(|f| f.stat.path.as_str());
        if self.main_view_mode == MainViewMode::Diff && focused == self.selected_path.as_deref() {
            return true;
        }
        let changed = |path: &String| self.entries.iter().any(|entry| entry.stat.path == *path);
        self.status_message = Some(match &self.selected_path {
            Some(path) if !changed(path) => mark_refusal(path, false, false),
            _ => HUNKS_IN_DIFF_VIEW.to_string(),
        });
        false
    }

    /// Loads the file at `path` again in the view the pane is in, after something about it was
    /// stored: its text stays the version on screen.
    pub(crate) fn load_again(&mut self, path: &str) {
        match (self.main_view_mode, self.focused_rev.clone()) {
            (MainViewMode::Diff, Some(rev)) => self.load_commit_file(path, &rev),
            (MainViewMode::Diff, None) => self.select_file(path),
            (MainViewMode::Source, _) => {
                let preview_kept = self.preview_kept(path, MainViewMode::Source);
                self.request_load(PendingLoad {
                    path: path.to_string(),
                    view: MainViewMode::Source,
                    seq: None,
                    preview_kept,
                    cursor_carries: true,
                    rev: self.source_rev.clone(),
                    line: None,
                    unchanged: false,
                });
            }
        }
    }

    /// Loads the diff of `path` again, of the review or of the commit that is read, with what
    /// is to show of it by now.
    pub(crate) fn load_shown_diff(&mut self, path: &str) {
        let rev = self.focused_rev.clone();
        match rev.or_else(|| self.pending_load()?.rev.clone()) {
            Some(rev) if self.reads_commit() => self.load_commit_file(path, &rev),
            _ => self.select_file(path),
        }
    }

    pub(crate) fn send_worker(&mut self, req: WorkerReq) {
        let Some(worker) = &self.background.worker else {
            return;
        };
        // Only an idle worker can answer within the frame. One that is busy with an earlier
        // request gets to this one after it, and waiting for that would only hold up input.
        let idle = self.background.outstanding == 0;
        worker.send(req);
        self.background.outstanding += 1;
        if self.background.wait {
            self.settle();
        } else if idle {
            self.background.same_frame_until = Some(Instant::now() + SAME_FRAME_WAIT);
        }
    }

    /// Waits until the worker has answered everything it was asked, applying each answer.
    /// An answer may ask for more (a jump that needs more context), which is waited for too.
    pub fn settle(&mut self) {
        while self.background.outstanding > 0 {
            let Some(worker) = &self.background.worker else {
                self.background.outstanding = 0;
                break;
            };
            match worker.recv() {
                Some(resp) => self.apply_worker_resp(resp),
                None => self.worker_stopped(None),
            }
        }
    }

    /// Waits for one answer and applies it. For tests that need to look at the state between
    /// two answers; returns whether there was one.
    #[cfg(test)]
    pub(crate) fn apply_next_answer(&mut self) -> bool {
        let Some(resp) = self.background.worker.as_ref().and_then(|w| w.recv()) else {
            return false;
        };
        self.apply_worker_resp(resp);
        true
    }

    /// From here on a poll applies an answer only after [`Self::release_answer`], one each
    /// time, so that a test decides what the reader does in between. It holds for every
    /// repository that is opened after this one as well.
    #[cfg(test)]
    pub(crate) fn hold_answers(&mut self) {
        self.background.wait = false;
        self.background.held = true;
    }

    #[cfg(test)]
    pub(crate) fn holds_answers(&self) -> bool {
        self.background.held
    }

    /// The next poll waits for the next answer and applies it: the repository that is being
    /// opened, else the next one of the worker. Returns whether there is one.
    #[cfg(test)]
    pub(crate) fn release_answer(&mut self) -> bool {
        self.background.released = self.repository_is_next() || self.background.outstanding > 0;
        self.background.released
    }

    /// The next answer to let in is the one that opens a repository.
    #[cfg(test)]
    pub(crate) fn repository_is_next(&self) -> bool {
        self.is_opening_repository() && !self.repository_waits_for_dialog()
    }

    #[cfg(test)]
    pub(crate) fn takes_answer(&mut self) -> bool {
        std::mem::take(&mut self.background.released)
    }

    /// Waits for one answer without applying it, for tests of what happens before it is.
    #[cfg(test)]
    pub(crate) fn next_answer(&self) -> Option<WorkerResp> {
        self.background.worker.as_ref()?.recv()
    }

    /// Replaces the worker with one started on `repo`, for tests of a worker that cannot run.
    #[cfg(test)]
    pub(crate) fn replace_worker(&mut self, repo: std::path::PathBuf) {
        let links = self.app_config.issue_links.clone();
        self.background.worker = Some(WorkerHandle::spawn(
            repo,
            None,
            self.config.target.clone(),
            links,
        ));
    }

    /// Whether a repository listing is wanted or on its way.
    #[cfg(test)]
    pub(crate) fn repo_files_requested(&self) -> bool {
        self.background.repo_files_requested
    }

    /// Requests sent and not answered yet.
    #[cfg(test)]
    pub(crate) fn outstanding_requests(&self) -> usize {
        self.background.outstanding
    }

    /// Applies the answers that have arrived. Returns whether there were any.
    ///
    /// Right after a request to an idle worker it first gives the worker [`SAME_FRAME_WAIT`]
    /// to answer, once, so that a quick answer is drawn by the frame that follows the input.
    pub fn poll_worker(&mut self) -> bool {
        #[cfg(test)]
        if self.background.held {
            let next = !self.repository_is_next() && self.takes_answer();
            return next && self.background.outstanding > 0 && self.apply_next_answer();
        }
        let mut changed = false;
        // Looked at before the answers are taken: what a worker sent before it ended is then
        // in the queue below.
        let stopped = self
            .background
            .worker
            .as_ref()
            .is_some_and(|w| w.has_stopped());
        if let Some(until) = self.background.same_frame_until.take() {
            while self.background.outstanding > 0 {
                let Some(left) = until.checked_duration_since(Instant::now()) else {
                    break;
                };
                let Some(worker) = &self.background.worker else {
                    break;
                };
                match worker.recv_timeout(left) {
                    Ok(resp) => {
                        self.apply_worker_resp(resp);
                        changed = true;
                    }
                    Err(WorkerRecvError::Timeout) => break,
                    Err(WorkerRecvError::Stopped) => {
                        self.worker_stopped(None);
                        changed = true;
                    }
                }
            }
            // An answer that asked for more does not get a second wait in the same frame.
            self.background.same_frame_until = None;
        }
        while let Some(resp) = self.background.worker.as_ref().and_then(|w| w.try_recv()) {
            self.apply_worker_resp(resp);
            changed = true;
        }
        // A load that was dropped is not answered.
        self.look_once_loaded();
        // The repository search on its way runs on threads of its own; its events arrive
        // between the worker's answers.
        for (seq, event) in self.background.poll_search() {
            self.apply_search_event(seq, event);
            changed = true;
        }
        if stopped && self.background.worker.is_some() {
            self.worker_stopped(None);
            changed = true;
        }
        changed
    }

    /// The worker thread has ended (it could not open the repository, or it failed): nothing
    /// it was asked will be answered, and nothing can be asked of it again. What is on screen
    /// stays, and so does everything that does not need the repository.
    pub(crate) fn worker_stopped(&mut self, reason: Option<String>) {
        if let Some(pending) = self.background.reload.take() {
            self.config.target = pending.previous;
        }
        self.background.worker = None;
        self.background.outstanding = 0;
        self.background.reload = None;
        // A list that has not arrived will not arrive.
        if self.is_listing_changes() {
            self.background.changes = ChangeList::Failed;
        }
        self.background.load = None;
        self.background.jump = None;
        self.look_after_load = None;
        self.clear_repo_files_request();
        self.background.syncing = false;
        self.background.publishing = false;
        self.changes.finish.not_answered();
        // An action on a GitHub thread that was on its way will not be answered.
        self.thread_actions.stopped();
        self.pull_request_switch_stopped();
        self.say_failed(match reason {
            Some(reason) => format!("Repository work stopped: {reason}"),
            None => "Repository work stopped unexpectedly. Restart GlintDiff to load files again."
                .to_string(),
        });
    }

    // ----- Requests -----------------------------------------------------------------------

    /// Asks for the change list, the comments and the cached pull request context again,
    /// without resolving the refs again: after a review state or a comment was stored.
    pub fn refresh_entries(&mut self) {
        if !self.has_worker() {
            return;
        }
        self.background.reload_seq += 1;
        let seq = self.background.reload_seq;
        let target = self.config.target.clone();
        match &mut self.background.reload {
            // A reload is on its way and may have listed before what was just stored: it is
            // asked for again, and its first answer is dropped as overtaken.
            Some(pending) => {
                pending.seq = seq;
                let cli_base = self.config.cli_base.clone();
                self.send_worker(WorkerReq::Reload {
                    seq,
                    cli_base,
                    target,
                });
            }
            None => self.send_worker(WorkerReq::RefreshEntries { seq, target }),
        }
    }

    /// Forgets the jump that was on its way: another review is about to be resolved, and a
    /// line of the one being left says nothing about it.
    pub(crate) fn clear_pending_jump(&mut self) {
        self.background.jump = None;
    }

    /// Asks the worker to resolve `config.target` and list its changes. Everything asked
    /// before is overtaken, and nothing else is asked until the answer is there: it would be
    /// answered against a review the pane does not show yet.
    pub(crate) fn request_reload(&mut self, then: AfterReload) {
        if let Some(w) = &self.watcher {
            w.clear();
        }
        // The review that did not resolve leaves the pane on the text it shows.
        if then != AfterReload::Restore {
            self.dirty_banner = false;
            self.reading.ask_to_reread();
        }
        let Some(ws) = self.workspace.as_ref().filter(|_| self.has_worker()) else {
            match &self.workspace {
                // The worker has stopped: the review on screen is the one that stays.
                Some(ws) => {
                    self.reading.reread_failed();
                    self.config.target = ws.target.clone();
                    self.base_not_resolved();
                    self.open_pr.fetching = None;
                    self.queue_opening_ended();
                    self.say_failed(
                        "Repository work has stopped. Restart GlintDiff to switch or reload.",
                    );
                }
                // Nothing is open to switch: the target is the one a repository would open
                // with.
                None if then == AfterReload::Switched => self.say_target_switched(),
                None => {}
            }
            return;
        };
        // The target that is resolved now, also when an earlier switch is still on its way.
        let previous = ws.target.clone();
        let switches_review = !self.config.target.same_review(&previous);
        let b = &mut self.background;
        b.reload_seq += 1;
        b.file_seq += 1;
        b.nav_seq += 1;
        // A file that is on its way is asked for again when the reload is answered: its
        // answer would be of the review as it was. (When the reload ends in another review,
        // it is dropped then: nothing of the other review's files applies to this one.)
        if let Some(load) = &mut b.load {
            load.seq = None;
        }
        let seq = b.reload_seq;
        b.reload = Some(PendingReload {
            seq,
            previous,
            switches_review,
            then,
        });
        let (cli_base, target) = (self.config.cli_base.clone(), self.config.target.clone());
        self.send_worker(WorkerReq::Reload {
            seq,
            cli_base,
            target,
        });
    }

    /// The version of the file the pane holds, as it was loaded last: `None` for another
    /// commit's version, and while another ref or set of changes is shown than it was read for.
    pub fn shown_version(&self) -> Option<ShownFile> {
        let (view, target) = self.shown_as.as_ref()?;
        if self.pane_rev().is_some() || *target != self.repo_target() {
            return None;
        }
        match view {
            MainViewMode::Diff => self.focused.as_ref().and_then(ShownFile::of_diff),
            MainViewMode::Source => self.source_view.as_ref().and_then(ShownFile::of_source),
        }
    }

    /// What the banner says when the file in the pane changed while the agent was at work.
    /// `None` on a tab that shows no file: nothing is being read there.
    pub fn changed_file_notice(&self) -> Option<String> {
        // What one commit changed in a file never gets old, whatever happens to the file.
        if !self.tab_shows_file() || self.reads_commit() {
            return None;
        }
        self.reading.notice(self.shown_path()?)
    }

    /// Asks the worker whether the file in the pane has changed under the reader; `agent` is
    /// the one at work, if the change can be from then.
    pub(crate) fn look_at_shown_file(&mut self, agent: Option<&'static str>) {
        self.file_of_now_can_have_moved();
        // A file on its way is looked at once it is there; it may have been read before the
        // change. The look asked for first says whether the agent was at work.
        // So is one that is put aside, once it is back.
        if self.background.load.is_some()
            || self.background.reload.is_some()
            || self.parked.is_some()
        {
            self.look_after_load.get_or_insert(agent);
            return;
        }
        let target = self.repo_target();
        if !self.has_worker() || !target.includes_working_tree() {
            return;
        }
        if let Some(shown) = self.shown_version() {
            self.send_worker(WorkerReq::CompareShown {
                seq: self.background.file_seq,
                target,
                shown,
                agent,
            });
        }
    }

    /// Takes note of what a load of the file at `path` said about its version.
    fn file_version_loaded(&mut self, seq: u64, path: &str, behind: bool) {
        let agent = self.agent_at_work();
        self.reading
            .loaded(seq, path, behind, agent, &self.code_assistant);
        self.dirty_banner |= behind;
    }

    /// Takes the look at the file in the pane that waited for a load, once no load is on its way
    /// any more, also when the load failed or was dropped: it is of whatever the pane shows then.
    pub(crate) fn look_once_loaded(&mut self) {
        if self.background.load.is_none()
            && self.parked.is_none()
            && self.background.reload.is_none()
            && let Some(agent) = self.look_after_load.take()
        {
            self.look_at_shown_file(agent);
        }
    }

    /// The row to load the diff of `path` with: the list's, or the one in the pane while its
    /// text is still being read and the file is no change any more.
    fn row_to_load(&self, path: &str) -> Option<FileChangeStat> {
        let listed = self.entries.iter().find(|e| e.stat.path == path);
        listed.map(|entry| entry.stat.clone()).or_else(|| {
            // On the way back from another tab the pane is not in the diff yet.
            let comes_back = self
                .returning_to
                .as_ref()
                .is_some_and(|place| place.view == MainViewMode::Diff && place.path == path);
            let in_diff = self.main_view_mode == MainViewMode::Diff || comes_back;
            let still_read = self.still_read_change(path).filter(|_| in_diff);
            still_read.cloned()
        })
    }

    /// The row of a file that is no change any more, while the version the pane holds of it is
    /// still being read: its diff stays until the reviewer rereads.
    pub(crate) fn still_read_change(&self, path: &str) -> Option<&FileChangeStat> {
        let held = self.dirty_banner && self.reading.hold(path, self.shown_version()).is_some();
        let focused = self.focused.as_ref().filter(|f| f.stat.path == path);
        focused.filter(|_| held).map(|f| &f.stat)
    }

    /// Asks for `load`, replacing whatever file was on its way.
    ///
    /// Every request for a file is built here, and here is where it is said whether the file
    /// is read past the load limit: only one the reviewer asked for whole
    /// ([`Self::load_whole`]), whatever the load is for.
    fn request_load(&mut self, mut load: PendingLoad) {
        // Switching to another file or view immediately cancels any in-flight background
        // highlighting for the file being left while keeping its already-cached colors visible
        // until the replacement arrives.
        if self.shown_path() != Some(load.path.as_str()) || self.main_view_mode != load.view {
            self.cancel_syntax();
        }
        // Another file was asked for than the one that was being returned to.
        if self
            .returning_to
            .as_ref()
            .is_some_and(|place| place.path != load.path || place.view != load.view)
        {
            self.returning_to = None;
        }
        self.forget_line_asked();
        if self.tab() == WindowTab::Code {
            self.file_goes_on(&load.path, load.rev.as_deref());
            if load.view == MainViewMode::Diff {
                // The commits of a file are above its text.
                self.code.time = None;
                self.code.now = None;
            }
        }
        load.unchanged = load.view == MainViewMode::Source
            && load.rev.is_none()
            && self.view() == WorkspaceView::Review
            && !self.is_change(&load.path);
        let b = &mut self.background;
        b.file_seq += 1;
        // A definition that was being looked up belongs to the file the reviewer just left.
        b.nav_seq += 1;
        // Nor does a version whose line is worked out go where a jump into another one led.
        if (b.jump.as_ref()).is_some_and(|jump| jump.path != load.path || load.line.is_some()) {
            b.jump = None;
        }
        // What a commit changed does not depend on what the review changes.
        let of_commit = load.view == MainViewMode::Diff && load.rev.is_some();
        if b.reload.is_some() || (b.changes == ChangeList::Awaited && !of_commit) {
            // Asked for when the reload is answered, or the changes are listed.
            load.seq = None;
            b.load = Some(load);
            return;
        }
        let seq = b.file_seq;
        load.seq = Some(seq);
        let target = self.config.target.clone();
        let allow_large = self.background.whole_files.allows(&load.path);
        let shown = self.reading.hold(
            &load.path,
            self.shown_version().filter(|_| load.rev.is_none()),
        );
        let req = match load.view {
            MainViewMode::Diff if load.rev.is_some() => WorkerReq::LoadCommitFile {
                seq,
                path: load.path.clone(),
                rev: load.rev.clone().unwrap_or_default(),
                row: self.commit_row_to_load(&load),
                diff_opts: self.diff_opts.clone(),
                allow_large,
            },
            MainViewMode::Diff => {
                let Some(stat) = self.row_to_load(&load.path) else {
                    self.background.load = None;
                    return;
                };
                WorkerReq::LoadFile {
                    seq,
                    shown,
                    stat: Box::new(stat),
                    target,
                    diff_opts: self.diff_opts.clone(),
                    allow_large,
                }
            }
            MainViewMode::Source if load.rev.is_some() => WorkerReq::LoadFileVersion {
                seq,
                path: load.path.clone(),
                rev: load.rev.clone().unwrap_or_default(),
                target: self.repo_target(),
                allow_large,
            },
            MainViewMode::Source => WorkerReq::LoadSource {
                seq,
                shown,
                path: load.path.clone(),
                target: self.repo_target(),
                allow_large,
                rev: None,
                changed: self
                    .entries
                    .iter()
                    .find(|entry| entry.stat.path == load.path)
                    .map(|entry| Box::new(entry.stat.clone())),
                gutter: self.view() == WorkspaceView::Repo,
                diff_opts: self.diff_opts.clone(),
            },
        };
        self.background.load = Some(load);
        self.send_worker(req);
    }

    /// Selects `path`. The navigator's cursor is on the selected file again when that is
    /// another file than before: a cursor left on a heading would have the next `j` or `k`
    /// start from the heading and not from the file that was just opened some other way.
    fn set_selected_path(&mut self, path: &str) {
        if self.selected_path.as_deref() != Some(path) {
            self.nav_cursor = None;
        }
        self.selected_path = Some(path.to_string());
    }

    /// Selects a changed file and asks for its diff. The selection moves at once; the pane
    /// keeps what it shows until the diff is there.
    pub fn select_file(&mut self, path: &str) {
        if !self.has_worker()
            || self.row_to_load(path).is_none()
            || self.goes_back_from_unread(path, MainViewMode::Diff, None)
        {
            return;
        }
        let preview_kept = self.preview_kept(path, MainViewMode::Diff);
        self.set_selected_path(path);
        self.request_load(PendingLoad {
            path: path.to_string(),
            view: MainViewMode::Diff,
            seq: None,
            preview_kept,
            cursor_carries: false,
            rev: None,
            line: None,
            unchanged: false,
        });
    }

    /// Asks for what the commit `rev` changed in the file at `path`.
    pub(crate) fn load_commit_file(&mut self, path: &str, rev: &str) {
        if !self.has_worker() {
            return;
        }
        if self.goes_back_from_unread(path, MainViewMode::Diff, Some(rev)) {
            return;
        }
        let kept = self.focused_rev.as_deref() == Some(rev);
        let preview_kept = kept && self.preview_kept(path, MainViewMode::Diff);
        self.set_selected_path(path);
        self.request_load(PendingLoad {
            path: path.to_string(),
            view: MainViewMode::Diff,
            seq: None,
            preview_kept,
            cursor_carries: false,
            rev: Some(rev.to_string()),
            line: None,
            unchanged: false,
        });
    }

    /// The row of the file a commit changed, when the commit is open and its row has its
    /// counts; the worker finds it otherwise.
    fn commit_row_to_load(&self, load: &PendingLoad) -> Option<Box<FileChangeStat>> {
        let detail = &self.history.inspector.as_ref()?.detail;
        let of_open = load.rev.as_deref() == Some(detail.oid.as_str());
        let row = detail.files.iter().find(|row| row.path == load.path);
        let row = row.filter(|row| of_open && !row.stats_pending);
        row.map(|row| Box::new(row.clone()))
    }

    /// Opens `path` as it is at `rev`, the version "Blame parent commit" peels back to, with
    /// the cursor on `line`. The file is read from the object database: the working tree holds
    /// another version.
    pub fn open_repo_file_at_rev(&mut self, path: &str, rev: &str, line: u32) {
        self.load_version(path, Some(rev), line);
    }

    /// Loads the version of `path` that the commit `rev` has, or the one of now, at `line`.
    pub(crate) fn load_version(&mut self, path: &str, rev: Option<&str>, line: u32) {
        if !self.has_worker() {
            return;
        }
        let preview_kept = self.preview_kept(path, MainViewMode::Source);
        self.set_selected_path(path);
        self.request_load(PendingLoad {
            path: path.to_string(),
            view: MainViewMode::Source,
            seq: None,
            preview_kept,
            cursor_carries: false,
            rev: rev.map(str::to_string),
            line: Some(line),
            unchanged: false,
        });
    }

    /// Whether a version of the file is on its way into the pane.
    pub(crate) fn version_comes(&self) -> bool {
        let load = self.background.load.as_ref();
        load.is_some_and(|load| load.line.is_some())
    }

    /// The line the version on its way into the pane opens at has been worked out. Returns
    /// whether there is one.
    pub(crate) fn version_opens_at(&mut self, line: u32) -> bool {
        let load = self.background.load.as_mut();
        let load = load.filter(|load| load.line.is_some());
        load.map(|load| load.line = Some(line)).is_some()
    }

    /// The version of the file in the pane once more, as it is on disk by now or as the same
    /// older commit has it.
    fn read_source_again(&mut self, path: &str) {
        if self.source_rev.is_some() && self.shown_path() == Some(path) {
            self.load_again(path);
        } else if self.view() == WorkspaceView::Review {
            // Also of a file that is no change any more: the reader stays where they are.
            self.load_source(path);
        } else {
            self.open_repo_file(path, true);
        }
    }

    /// Opens any repository file (changed or unchanged). Changed files default to `Diff` view
    /// unless `prefer_source` is true; unchanged files always open in read-only `Source` view,
    /// on All files, which says that they are not part of the review.
    pub fn open_repo_file(&mut self, path: &str, prefer_source: bool) {
        let changed = self.entries.iter().find(|e| e.stat.path == path);
        if self.view() == WorkspaceView::Repo {
            if prefer_source
                && changed
                    .is_some_and(|e| e.stat.kind == glintdiff_core::git::FileChangeKind::Deleted)
            {
                self.status_message = Some(format!(
                    "{path} was deleted in this review: press 2 for the changed files to see the change."
                ));
                return;
            }
            if let Some(entry) = self
                .entries
                .iter()
                .find(|entry| entry.stat.old_path.as_deref() == Some(path))
            {
                self.status_message = Some(format!(
                    "{path} was renamed in this review: {} is the file now.",
                    entry.stat.path
                ));
                return;
            }
        }
        let is_changed = changed.is_some();
        if is_changed && !prefer_source {
            self.select_file(path);
            return;
        }
        if self.view() == WorkspaceView::Review && self.is_no_change(path) {
            if let Some(here) = self.current_jump_location() {
                self.jump_history.push(here);
            }
            self.leave_review_for_files();
        }
        self.load_source(path);
    }

    /// A file the review does not change is asked for from the review: All files comes on
    /// screen for it, and Changed keeps its place.
    fn leave_review_for_files(&mut self) {
        self.change_tab(WindowTab::Code, None);
        self.returning_to = None;
        self.pending_repo_handoff = None;
        self.keyboard_to(crate::FocusPane::Diff);
    }

    /// Loads the source of `path` into the main pane, also of a file that is not there any
    /// more: the pane then says so.
    pub(crate) fn load_source(&mut self, path: &str) {
        if !self.has_worker() || self.goes_back_from_unread(path, MainViewMode::Source, None) {
            return;
        }
        let preview_kept = self.preview_kept(path, MainViewMode::Source);
        // The line cursor carries over from the diff of the same file, where a line of the new
        // side is the same line of the source. Anything else is no position in this file.
        let cursor_carries = self.shown_path() == Some(path)
            && matches!(self.active_diff_cursor, Some((DiffSide::New, _, _)));
        self.set_selected_path(path);
        self.request_load(PendingLoad {
            path: path.to_string(),
            view: MainViewMode::Source,
            seq: None,
            preview_kept,
            cursor_carries,
            rev: None,
            line: None,
            unchanged: false,
        });
    }

    /// "Load anyway": the reviewer asks for all of the file at `path`, which `view` shows cut
    /// off at the load limit. It is asked for again in that view, and it is read whole from
    /// here on, whenever it is loaded again in this review.
    pub fn load_whole(&mut self, path: &str, view: MainViewMode) {
        self.background.whole_files.ask(path);
        match view {
            MainViewMode::Source => self.read_source_again(path),
            MainViewMode::Diff => self.load_again(path),
        }
    }

    /// Forgets the repository listing that was wanted or on its way: the target it was of
    /// goes with it, or `ensure_repo_files_loaded` would think it is still on its way.
    pub(crate) fn clear_repo_files_request(&mut self) {
        self.background.repo_files_requested = false;
        self.background.repo_files_request_target = None;
    }

    /// Drops the file load on its way, and any jump that waited for it: whatever asked for
    /// them belongs to another target.
    pub(crate) fn forget_load(&mut self) {
        self.forget_line_asked();
        self.background.file_seq += 1;
        self.background.nav_seq += 1;
        self.background.load = None;
        self.background.jump = None;
    }

    /// The tab whose file is on its way is left. The pane keeps what it shows, which is not what
    /// was asked for: [`Self::pane_holds`] says no until a file arrives.
    pub(crate) fn drop_load(&mut self) {
        self.forget_line_asked();
        self.returning_to = None;
        self.background.jump = None;
        if self.background.load.take().is_some() {
            self.background.load_dropped = true;
            self.resume_syntax_if_interrupted();
        }
    }

    /// Where the reader will be in the file on its way into the pane, when that is another
    /// place than the one the pane shows.
    pub(crate) fn place_on_its_way(&self) -> Option<MainPlace> {
        let load = self.background.load.as_ref()?;
        let jump = self.background.jump.as_ref();
        let jump = jump.filter(|jump| jump.path == load.path && jump.line > 0);
        let shown = self.shown_path() == Some(load.path.as_str())
            && self.main_view_mode == load.view
            && self.pane_rev() == load.rev.as_deref();
        // One that is asked for again opens at a line of its own.
        if shown && jump.is_none() && load.line.is_none() {
            return None;
        }
        let kept = self.cursor_line().filter(|_| load.cursor_carries);
        // Which line of the version it is can still be on its way as well.
        let opens_at = load.line.filter(|_| !self.line_is_asked());
        let opens_at = opens_at.map(|line| (DiffSide::New, line));
        let (side, line) = jump
            .map(|jump| (jump.side, jump.line))
            .or(opens_at)
            .or(kept.filter(|_| load.line.is_none()))
            .unwrap_or((DiffSide::New, 0));
        Some(MainPlace {
            path: load.path.clone(),
            view: load.view,
            side,
            line,
            top: None,
            preview: None,
            rev: load.rev.clone(),
            unchanged: load.unchanged,
            expanded_gaps: self.diff_opts.expanded_gaps.clone(),
            expand_all_context: self.diff_opts.expand_all_context,
        })
    }

    /// Lazily enumerates all repository files once (cached until next reload). The list
    /// arrives later; until then `repo_files` is empty.
    pub fn ensure_repo_files_loaded(&mut self) {
        if !self.has_worker() {
            return;
        }
        let target = self.repo_target();
        if self.repo_files_loaded && self.repo_files_target.as_ref() == Some(&target) {
            return;
        }
        if self.background.repo_files_request_target.as_ref() == Some(&target) {
            return;
        }
        self.request_repo_files();
    }

    /// Asks for the repository listing again, whatever is on its way: a browse change makes
    /// the held listing, and any answer to it, belong to another target.
    pub(crate) fn request_repo_files(&mut self) {
        if !self.has_worker() {
            return;
        }
        self.repo_files_seq += 1;
        self.repo_files_loaded = false;
        self.repo_files_target = None;
        let target = self.repo_target();
        self.background.repo_files_requested = true;
        self.background.repo_files_request_target = Some(target.clone());
        if self.background.reload.is_some() {
            // Asked for when the reload is answered.
            return;
        }
        self.send_worker(WorkerReq::ListRepoFiles {
            seq: self.repo_files_seq,
            target,
        });
    }

    /// Syncs GitHub PR metadata and linked Atlassian issues into SQLite cache.
    pub fn sync_external(&mut self) {
        if !self.has_worker() {
            return;
        }
        if self.refuses_review_of_files() {
            return;
        }
        if self.view() == WorkspaceView::Review {
            self.show_tab(WindowTab::Overview, None);
        }
        if self.background.syncing {
            return;
        }
        self.background.syncing = true;
        // The status bar says the sync is on its way for as long as it is.
        self.status_message = None;
        let config = Box::new(self.app_config.clone());
        self.send_worker(WorkerReq::SyncExternal { config });
    }

    /// Has the links of the review made again, after the patterns they come from changed. Asks
    /// no host.
    pub(crate) fn use_issue_links(&mut self) {
        let config = Box::new(self.app_config.issue_links.clone());
        self.send_worker(WorkerReq::UseIssueLinks { config });
    }

    /// Sends a review to the host on the worker's thread. Whoever calls it has the reviewer's
    /// word for exactly this request ([`Self::send_review`]).
    pub(crate) fn start_publishing(&mut self, request: PublishReviewRequest) {
        self.background.publishing = true;
        // The status bar says the review is being published until the worker answers.
        self.status_message = None;
        self.send_worker(WorkerReq::PublishReview {
            config: Box::new(self.app_config.clone()),
            request: Box::new(request),
        });
    }

    /// Runs `tree-sitter` definition resolution at `(line, col, side)` inside the focused file.
    /// The answer opens the peek, jumps, or offers the candidates.
    pub fn trigger_code_nav(
        &mut self,
        line: u32,
        col: Option<usize>,
        side: DiffSide,
        peek_only: bool,
        tx: Option<&mut Tx>,
    ) {
        if !self.has_worker() {
            return;
        }
        if !self.acts_on_shown_file() {
            return;
        }
        // The text of a file resolves against itself; a diff against its focused file, which
        // must be the file in the pane.
        let in_repo = self.reads_text_of_files();
        if in_repo {
            if self.source_view.as_ref().map(|view| view.path.as_str())
                != self.selected_path.as_deref()
            {
                self.status_message =
                    Some("Go to definition starts from the file in the pane.".to_string());
                return;
            }
        } else if self.focused.as_ref().map(|f| f.stat.path.as_str())
            != self.selected_path.as_deref()
        {
            self.status_message =
                Some("Go to definition starts from a file this review changes.".to_string());
            return;
        }
        let Some(document) = self.nav_target() else {
            return;
        };
        self.background.nav_seq += 1;
        let seq = self.background.nav_seq;
        let changed_stats = self.entries.iter().map(|e| e.stat.clone()).collect();
        let target = self.repo_target();
        self.send_worker(WorkerReq::ResolveDefinition {
            seq,
            document,
            changed_stats,
            target,
            line,
            col,
            side,
            peek_only,
        });
        self.flush_pending_scroll(tx);
    }

    /// Opens the read-only syntax-highlighted peek modal for `target`.
    pub fn open_peek_snippet(&mut self, target: &DefinitionMatch) {
        if !self.has_worker() || self.reload_blocks_navigation() {
            return;
        }
        let Some(document) = self.nav_target() else {
            return;
        };
        self.background.nav_seq += 1;
        let seq = self.background.nav_seq;
        let target_mode = self.repo_target();
        self.send_worker(WorkerReq::LoadPeekSnippet {
            seq,
            document,
            target_mode,
            definition: Box::new(target.clone()),
        });
    }

    /// While the review is being reloaded a definition cannot be looked up: the worker is
    /// already on the review that is not shown yet.
    fn reload_blocks_navigation(&mut self) -> bool {
        if self.background.reload.is_none() {
            return false;
        }
        self.status_message = Some("The review is being reloaded.".to_string());
        true
    }

    fn show_peek_snippet(&mut self, snippet: PeekSnippet) {
        let joined = snippet.lines.join("\n");
        self.peek_highlights = if snippet.truncated {
            Vec::new()
        } else {
            // A screenful of lines: not worth a round trip to the worker.
            highlight_document(&snippet.path, &joined)
        };
        self.peek_snippet = Some(snippet);
    }

    // ----- Jumps --------------------------------------------------------------------------

    /// Navigates directly to `(path, line, side)`, highlighting the line and scrolling it into
    /// view. In a changed file that is its diff, with collapsed context expanded when the line
    /// is inside it; a file open in Source view, or one that is not in the diff, is its source.
    ///
    /// When the file has to be loaded first, the jump is finished when it arrives.
    pub fn navigate_to_target(
        &mut self,
        path: String,
        line: u32,
        side: DiffSide,
        record_history: bool,
        tx: Option<&mut Tx>,
    ) {
        self.navigate_to_target_at(path, line, None, side, record_history, tx);
    }

    /// [`Self::navigate_to_target`] for a target with a column, such as a search match: the
    /// cursor lands on that column, also after the file is loaded.
    pub(crate) fn navigate_to_target_at(
        &mut self,
        path: String,
        line: u32,
        column: Option<usize>,
        side: DiffSide,
        record_history: bool,
        tx: Option<&mut Tx>,
    ) {
        let jump = PendingJump {
            path,
            line,
            column,
            side,
            comment: None,
            thread: None,
            in_diff: false,
            nearest: false,
        };
        self.start_jump(jump, record_history, tx);
    }

    /// Goes to a match of a search, or to the line another tab was at. Both are of the file as
    /// the item that is open has it: another commit's version in the pane gives way to it.
    pub(crate) fn navigate_to_line_now(
        &mut self,
        path: String,
        line: u32,
        column: Option<usize>,
        record_history: bool,
        tx: Option<&mut Tx>,
    ) {
        let jump = PendingJump {
            path,
            line,
            column,
            side: DiffSide::New,
            comment: None,
            thread: None,
            in_diff: false,
            nearest: false,
        };
        self.start_jump_in(jump, true, record_history, tx);
    }

    /// Goes to a line an answer of the assistant names. The assistant reads what is open, so it
    /// is a line of the file as it is now, also while Code shows an older version.
    pub(crate) fn go_to_cited_line(&mut self, path: String, line: u32, tx: &mut Tx) {
        self.navigate_to_line_now(path, line, None, true, Some(tx));
    }

    /// Whether the source in the pane is the file as the tab on screen reads it: not as an older
    /// commit has it, and not left there by a tab that shows another tree.
    fn source_is_of_this_tree(&self) -> bool {
        let target = self.shown_as.as_ref().map(|(_, target)| target);
        self.source_rev.is_none() && target == Some(&self.repo_target())
    }

    /// A jump that opens a changed file as its diff, also when its Source view is on screen.
    /// `nearest` is for the Review ↔ Repo handoff, which lands on the nearest line the diff
    /// shows; a jump history position keeps its exact line and expands context when it has to.
    pub(crate) fn navigate_to_diff_target(
        &mut self,
        path: String,
        line: u32,
        side: DiffSide,
        record_history: bool,
        nearest: bool,
        tx: Option<&mut Tx>,
    ) {
        let jump = PendingJump {
            path,
            line,
            column: None,
            side,
            comment: None,
            thread: None,
            in_diff: true,
            nearest,
        };
        self.start_jump(jump, record_history, tx);
    }

    /// Goes to review comment `id` of the changed file `path`, through the jump that
    /// [`Self::navigate_to_target`] makes: the diff of the file, the cursor on the comment's
    /// line (the first changed line of its hunk) and the comment's card in view. A comment on
    /// the file as a whole shows its card at the top of the diff. When the line or the hunk
    /// is not in the diff any more, the status line says so and the cursor does not move.
    pub(crate) fn navigate_to_comment(&mut self, path: String, id: i64, tx: Option<&mut Tx>) {
        let jump = PendingJump {
            path,
            line: 0,
            column: None,
            side: DiffSide::New,
            comment: Some(id),
            thread: None,
            in_diff: true,
            nearest: false,
        };
        self.start_jump(jump, true, tx);
    }

    /// Goes to pull request thread `id` on the changed file `path`: the diff of the file, the
    /// cursor on the thread's line when it has one there and the thread's card in view. A
    /// thread that has no line in the diff shows its card at the top of the file, saying why.
    pub(crate) fn navigate_to_thread(&mut self, path: String, id: String, tx: Option<&mut Tx>) {
        let jump = PendingJump {
            path,
            line: 0,
            column: None,
            side: DiffSide::New,
            comment: None,
            thread: Some(id),
            in_diff: true,
            nearest: false,
        };
        self.start_jump(jump, true, tx);
    }

    /// Goes to a line of the file whose change in one commit is in the pane, in that same diff.
    pub(crate) fn go_to_line_in_commit(
        &mut self,
        path: String,
        side: DiffSide,
        line: u32,
        tx: Option<&mut Tx>,
    ) {
        // The list can still be of a file the reader has left.
        if !self.acts_on_shown_file() {
            return;
        }
        if let Some(here) = self.current_jump_location() {
            self.jump_history.push(here);
        }
        self.returning_to = None;
        self.continue_diff_jump(PendingJump {
            path,
            line,
            column: None,
            side,
            comment: None,
            thread: None,
            in_diff: true,
            nearest: false,
        });
        self.flush_pending_scroll(tx);
    }

    fn start_jump(&mut self, jump: PendingJump, record_history: bool, tx: Option<&mut Tx>) {
        self.start_jump_in(jump, false, record_history, tx);
    }

    /// [`Self::start_jump`]; `of_now` says that the line is one of the file as it is now, not
    /// of whichever version is in the pane.
    fn start_jump_in(
        &mut self,
        jump: PendingJump,
        of_now: bool,
        record_history: bool,
        tx: Option<&mut Tx>,
    ) {
        if record_history && let Some(cur) = self.current_jump_location() {
            self.jump_history.push(cur);
        }
        self.show_file_tab();
        self.returning_to = None;
        self.background.jump = None;
        let side = jump.side;
        let path = jump.path.as_str();
        let of_now = of_now || self.leaves_review_for(path);

        // Repo View reads one text: a definition opens its file there, at the line, changed or
        // not. Nothing switches to a diff.
        if self.view() == WorkspaceView::Repo {
            let other_version = of_now && (self.source_rev.is_some() || self.reads_old_version());
            if self.source_view_shows(path) && !other_version {
                self.finish_source_jump(&jump);
            } else {
                self.background.jump = Some(jump.clone());
                self.open_repo_file(path, true);
            }
            self.flush_pending_scroll(tx);
            return;
        }

        let is_changed = self.entries.iter().any(|e| e.stat.path == path);
        // A comment or a thread is shown in the diff of its file, never in the Source view.
        let to_diff = jump.in_diff && is_changed;
        if !to_diff
            && self.source_view_shows(path)
            && self.source_is_of_this_tree()
            && (side == DiffSide::New || !is_changed)
        {
            // The file is open in Source view: the target is a line of that view, and the
            // view stays. Every line of the file is there, so there is nothing to expand. A
            // line of the old side is not in it (the Source view is the new version) and
            // goes to the diff.
            self.finish_source_jump(&jump);
        } else if !is_changed {
            // A file that is not in the diff is read in Source view: its symbols and the jump
            // history lead here. When it cannot be read, the status bar says so and nothing
            // moves.
            self.background.jump = Some(jump.clone());
            self.open_repo_file(path, true);
        } else if self.diff_shows(path) {
            self.continue_diff_jump(jump);
        } else {
            if self.selected_path.as_deref() != Some(path) {
                self.diff_opts.expanded_gaps.clear();
                self.diff_opts.expand_all_context = false;
            }
            self.background.jump = Some(jump.clone());
            // A diff of this file that is already on its way finishes the jump when it arrives.
            let on_its_way = self.selected_path.as_deref() == Some(path)
                && self
                    .background
                    .load
                    .as_ref()
                    .is_some_and(|load| load.path == path && load.view == MainViewMode::Diff);
            if !on_its_way {
                self.select_file(path);
            }
        }
        self.flush_pending_scroll(tx);
    }

    /// A jump from the review to a file it does not change goes on on All files, unless the
    /// pane has that file: it was a change when it was opened. Returns whether it does.
    fn leaves_review_for(&mut self, path: &str) -> bool {
        let leaves = self.view() == WorkspaceView::Review
            && self.is_no_change(path)
            && self.shown_path() != Some(path);
        if leaves {
            self.leave_review_for_files();
        }
        leaves
    }

    /// Whether the file held for `view` is the one that arrived last, so that it can show again
    /// without being read. The diff and the source of a file are held side by side: a reload, a
    /// comment or a mark reads only the one that shows, and the other one is from before it.
    pub(crate) fn pane_holds(&self, view: MainViewMode) -> bool {
        let arrived_last = self.shown_as.as_ref().is_none_or(|(last, _)| *last == view);
        arrived_last && !self.background.load_dropped
    }

    /// Whether the main pane shows the diff of `path` and nothing else is on its way.
    fn diff_shows(&self, path: &str) -> bool {
        self.main_view_mode == MainViewMode::Diff
            && self.pane_holds(MainViewMode::Diff)
            && self.selected_path.as_deref() == Some(path)
            && self.shown_path() == Some(path)
            && self.background.load.is_none()
    }

    /// The diff of the jump's file is in the pane: go to the line, or load the file with its
    /// whole context first when the line is inside collapsed context.
    ///
    /// A jump to a comment first finds the comment's line in the diff: the first line of its
    /// range, or the first changed line of its hunk. A line that is not there even with the
    /// whole file shown, or a hunk the diff does not have, is said in the status line, and
    /// nothing moves.
    fn continue_diff_jump(&mut self, mut jump: PendingJump) {
        if let Some(id) = jump.thread.clone() {
            let Some(thread) = self.pr_threads().iter().find(|t| t.id == id).cloned() else {
                self.status_message =
                    Some("That thread is not in this pull request any more.".into());
                return;
            };
            let place = self
                .focused
                .as_ref()
                .map(|f| glintdiff_core::review_threads::place_in_diff(&thread, &f.diff));
            use glintdiff_core::review_threads::{ThreadPlace, Unplaced};
            match place {
                Some(ThreadPlace::Line { side, line }) => (jump.side, jump.line) = (side, line),
                // The line may be inside collapsed context: look again with the whole file.
                Some(ThreadPlace::Unplaced(Unplaced::LineNotInDiff))
                    if !self.diff_opts.expand_all_context =>
                {
                    self.diff_opts.expand_all_context = true;
                    let path = jump.path.clone();
                    self.background.jump = Some(jump);
                    self.select_file(&path);
                    return;
                }
                other => {
                    // Its card is above the hunks; the cursor stays where it is.
                    self.pending_scroll_key = self.diff_thread_key(&id);
                    self.pending_scroll_then = None;
                    self.status_message = Some(match other {
                        Some(ThreadPlace::Unplaced(why)) => why.sentence().to_string(),
                        _ => comment_location::thread_without_line_message(&jump.path),
                    });
                    return;
                }
            }
        }
        if let Some(id) = jump.comment {
            let Some(comment) = self.comment_in_pane(id) else {
                self.status_message = Some("That comment is not in this review any more.".into());
                return;
            };
            match Anchor::of(&comment) {
                Anchor::Branch => {
                    self.status_message = Some(comment_location::BRANCH_COMMENT_MESSAGE.into());
                    return;
                }
                Anchor::File { path } => {
                    // Its card is above the hunks; the cursor stays where it is.
                    self.pending_scroll_key = self.diff_comment_key(id);
                    self.pending_scroll_then = None;
                    self.status_message = Some(format!("The comment on {path} as a whole."));
                    return;
                }
                Anchor::Hunk { path, .. } => {
                    let found = self
                        .focused
                        .as_ref()
                        .and_then(|f| comment_location::line_in_diff(&comment, &f.diff));
                    match found {
                        Some((side, line)) => (jump.side, jump.line) = (side, line),
                        // The whole file is one hunk whose hash is another: the hunk is
                        // looked for in the diff with its usual context.
                        None if self.diff_opts.expand_all_context => {
                            self.diff_opts.expand_all_context = false;
                            self.diff_opts.expanded_gaps.clear();
                            let path = jump.path.clone();
                            self.background.jump = Some(jump);
                            self.select_file(&path);
                            return;
                        }
                        None => {
                            self.status_message =
                                Some(comment_location::missing_hunk_message(path));
                            return;
                        }
                    }
                }
                Anchor::Lines {
                    path, start: line, ..
                } if self.workspace.as_ref().is_some_and(|ws| {
                    let head = ws.context.head_oid.as_deref();
                    ws.context.part.has_no_line_of(&comment, head)
                }) =>
                {
                    let said = comment_location::line_not_shown_message(path, line);
                    self.status_message = Some(said);
                    return;
                }
                Anchor::Lines {
                    side, start: line, ..
                } => (jump.side, jump.line) = (side, line),
            }
        }
        let line_visible = self
            .focused
            .as_ref()
            .is_some_and(|f| crate::diff_contains_line(&f.diff, jump.side, jump.line));
        if jump.nearest
            && !line_visible
            && let Some(focused) = &self.focused
            && let Some(line) = nearest_changed_line(&focused.diff, jump.line)
        {
            jump.line = line;
            jump.side = DiffSide::New;
        }
        let line_visible = self
            .focused
            .as_ref()
            .is_some_and(|f| crate::diff_contains_line(&f.diff, jump.side, jump.line));
        if jump.nearest && !line_visible {
            self.status_message = Some(comment_location::missing_line_message(
                &jump.path, jump.side, jump.line,
            ));
            return;
        }
        if !line_visible && !self.diff_opts.expand_all_context {
            self.diff_opts.expand_all_context = true;
            let path = jump.path.clone();
            self.background.jump = Some(jump);
            match self.focused_rev.clone() {
                Some(rev) => self.load_commit_file(&path, &rev),
                None => self.select_file(&path),
            }
            return;
        }
        if !line_visible {
            // The whole file is shown and the line is not in it: the file is shorter now.
            self.status_message = Some(comment_location::missing_line_message(
                &jump.path, jump.side, jump.line,
            ));
            return;
        }
        self.highlighted_line = Some((jump.path.clone(), jump.line, jump.side));
        self.active_diff_cursor = Some((jump.side, jump.line, jump.column));
        self.pending_scroll_key = Some(self.diff_line_key(jump.side, jump.line));
        self.pending_scroll_then = match (&jump.comment, &jump.thread) {
            (Some(id), _) => self.diff_comment_key(*id),
            (None, Some(id)) => self.diff_thread_key(id),
            (None, None) => None,
        };
        self.status_message = Some(match (&jump.comment, &jump.thread) {
            (Some(_), _) => format!("The comment on {}:{}", jump.path, jump.line),
            (None, Some(_)) => format!("The GitHub thread on {}:{}", jump.path, jump.line),
            (None, None) => format!("Jumped to {}:{}", jump.path, jump.line),
        });
    }

    /// Comment `id` as the file in the pane has it, else as the review's list has it.
    fn comment_in_pane(&self, id: i64) -> Option<ReviewComment> {
        self.focused
            .iter()
            .flat_map(|f| f.comments.iter())
            .chain(self.all_comments.iter())
            .find(|c| c.id == id)
            .cloned()
    }

    /// Where the cursor is once a diff arrived: on the line it was on (`kept`, when this is
    /// another version of the diff it was in), on the nearest line when that one is not
    /// shown any more, and on the first change of a diff it was not in.
    fn diff_cursor_after_load(
        &self,
        kept: Option<(DiffSide, u32, Option<usize>)>,
    ) -> Option<(DiffSide, u32, Option<usize>)> {
        let focused = self.focused.as_ref()?;
        if let Some((side, line, column)) = kept
            && let Some(nearest) = self.diff_rows().nearest_line(side, line)
        {
            return Some((side, nearest, column.filter(|_| nearest == line)));
        }
        first_changed_line_cursor(focused)
    }

    /// Where the cursor is once the source of a file arrived: on the line it was on (`kept`,
    /// a line of this file), else on the first line.
    fn source_cursor_after_load(
        &self,
        kept: Option<(DiffSide, u32, Option<usize>)>,
    ) -> Option<(DiffSide, u32, Option<usize>)> {
        let count = self.source_lines().len() as u32;
        if count == 0 {
            return None;
        }
        Some(match kept {
            Some((_, line, column)) if (1..=count).contains(&line) => (DiffSide::New, line, column),
            Some((_, line, _)) => (DiffSide::New, line.clamp(1, count), None),
            None => (DiffSide::New, 1, None),
        })
    }

    /// The Source view of the jump's file is in the pane: go to the line, or say it is not
    /// there (a file cut off at the load limit may have it further on).
    fn finish_source_jump(&mut self, jump: &PendingJump) {
        let count = self.source_lines().len() as u32;
        let cut = self.source_view.as_ref().is_some_and(|s| s.blob.truncated);
        if !(1..=count).contains(&jump.line) && !cut {
            self.status_message = Some(comment_location::missing_line_message(
                &jump.path,
                DiffSide::New,
                jump.line,
            ));
            return;
        }
        self.highlighted_line = Some((jump.path.clone(), jump.line, DiffSide::New));
        self.active_diff_cursor = Some((DiffSide::New, jump.line, jump.column));
        self.pending_scroll_key = Some(self.source_line_key(jump.line));
        self.status_message = Some(format!("Jumped to {}:{}", jump.path, jump.line));
    }

    /// A file arrived in the pane: finishes the jump that was waiting for it.
    fn continue_jump_after_load(&mut self, loaded: &str) {
        let Some(jump) = self.background.jump.take() else {
            return;
        };
        if jump.path != loaded {
            return;
        }
        let is_changed = self.entries.iter().any(|e| e.stat.path == loaded);
        match self.main_view_mode {
            // The Source view of a file whose diff the jump needs: nothing to go to there.
            MainViewMode::Source if jump.in_diff && is_changed => {}
            MainViewMode::Source if jump.side == DiffSide::New || !is_changed => {
                self.finish_source_jump(&jump);
            }
            MainViewMode::Source => {}
            MainViewMode::Diff => self.continue_diff_jump(jump),
        }
    }

    /// Scrolls to where a jump ended, when it ended inside the handler that started it.
    /// Otherwise the next frame does (`poll_state`).
    fn flush_pending_scroll(&mut self, tx: Option<&mut Tx>) {
        if let Some(tx) = tx {
            self.apply_pending_scroll(tx);
        }
    }

    /// `load` ended with `message` and no file: the pane says so in place of the file it shows.
    /// `place` is where in the file the reader was going back to.
    fn pane_of_unread(&mut self, load: &PendingLoad, message: String, place: Option<MainPlace>) {
        let left = self.main_place();
        let place = place.filter(|place| place.path == load.path);
        let asked = place.unwrap_or_else(|| MainPlace {
            view: load.view,
            rev: load.rev.clone(),
            unchanged: load.unchanged,
            ..MainPlace::in_source(load.path.clone(), 0)
        });
        self.file_not_read(asked, message, left);
    }

    /// Whether the file on its way is opened at a line somebody went to.
    pub(crate) fn jump_is_on_its_way(&self) -> bool {
        self.background.jump.is_some()
    }

    // ----- Answers ------------------------------------------------------------------------

    /// The load `seq` answers, when it is still the one the pane waits for.
    fn take_load(&mut self, seq: u64) -> Option<PendingLoad> {
        if self.background.load.as_ref()?.seq? != seq {
            return None;
        }
        self.background.load.take()
    }

    pub(crate) fn apply_worker_resp(&mut self, resp: WorkerResp) {
        self.apply_answer(resp);
        self.look_once_loaded();
    }

    fn apply_answer(&mut self, resp: WorkerResp) {
        // The worker reports that it could not start without having been asked anything.
        if !matches!(
            resp,
            WorkerResp::Error {
                task: WorkerTask::Open,
                ..
            }
        ) {
            self.background.outstanding = self.background.outstanding.saturating_sub(1);
        }
        match resp {
            WorkerResp::Reloaded {
                seq,
                context,
                session,
                entries,
                summary,
                all_comments,
                external,
            } => {
                if seq != self.background.reload_seq {
                    return;
                }
                let pending = self.background.reload.take();
                if let Some(pending) = pending.as_ref().filter(|p| p.switches_review) {
                    // Everything of the review left behind is still there.
                    let for_pull_request = matches!(pending.then, AfterReload::PullRequest { .. });
                    self.leave_item(for_pull_request);
                }
                // Another review (a pull request, the branch again, another branch checked
                // out under the app): nothing the reviewer asked to see whole in the one it
                // left holds here, and neither do its threads, their dialog and its replies.
                let another = matches!(&self.workspace, Some(ws) if ws.session.id != session.id);
                self.overview
                    .list_arrived(another || pending.as_ref().is_some_and(|p| p.switches_review));
                if another {
                    self.background.whole_files.review_changed();
                    self.unread = None;
                    self.threads_review_changed();
                }
                if let Some(ws) = &mut self.workspace {
                    // The worker resolved the review; this workspace follows it.
                    if pending.is_some() || ws.context != *context || ws.session.id != session.id {
                        ws.adopt(*context, *session, self.config.target.clone());
                    }
                    if let Ok(proposals) = ws.store.list_comment_proposals(ws.session.id, true) {
                        self.set_suggestions(proposals);
                    }
                }
                // Rows that are the same change as before keep showing their line counts
                // while the stats are computed again; they do not blink to a placeholder.
                let (mut entries, mut summary) = (entries, summary);
                keep_known_stats(&self.entries, &mut entries, &mut summary);
                // A file that is no change of the review any more is cut off again, should
                // it come back, until it is asked for.
                self.background
                    .whole_files
                    .change_list_replaced(&self.entries, &entries);
                self.entries = entries;
                self.answer_places_changed();
                self.nav_rows_changed();
                self.summary = summary;
                // From here on answers to requests for the list before are dropped.
                self.background.stats.new_list();
                self.all_comments = all_comments;
                self.set_external(*external);
                // The file in the pane is read again only when the reviewer asked for it, or
                // for other changes.
                if self.reading.list_arrived(self.background.file_seq + 1) {
                    self.search_is_of_files_before();
                }
                let first_list = !self.changes_are_listed();
                self.background.changes = ChangeList::Listed;
                match pending {
                    Some(pending) => self.finish_reload(pending, first_list),
                    None if first_list => self.show_after_first_list(),
                    None => {}
                }
                if self.view() == WorkspaceView::Repo {
                    // Repo View never shows the first changed file as a diff, and the listing
                    // is asked for once the reload that was on its way has finished.
                    self.ensure_repo_files_loaded();
                }
                // The stats the list came without, after the file: the rows in view first.
                self.request_stats(FIRST_STATS_BATCH);
                // `r` reads the history again only when the review's head moved; otherwise
                // the pages that are loaded are still the ones the reader was in.
                if self.tab() == WindowTab::History {
                    self.refresh_commit_log();
                    self.read_failed_commit_again();
                }
                self.ask_for_overview();
                self.refresh_file_time();
                self.file_dossier.requested = None;
                self.file_dossier.dossier = None;
                self.request_dossier_if_wanted();
                self.rebuild_file_info();
                // The worktrees are local; they come after the first file and its stats so the
                // badge never delays the diff. A later reload keeps the list it has.
                if self.worktrees_seq == 0 {
                    self.request_worktrees();
                }
            }
            WorkerResp::StatsCompleted { seq, stats, error } => {
                // In place, and only when the answer is for the list on screen: no row
                // moves, and none changes its status or its group.
                let Some(applied) =
                    self.background
                        .stats
                        .apply(seq, &mut self.entries, &mut self.summary, stats)
                else {
                    return;
                };
                if let Some(error) = error {
                    // The rows that could not be read keep their placeholder and are not
                    // asked for again; the rows after them still are.
                    self.say_failed(format!(
                        "Could not count the changes of every file: {error}"
                    ));
                }
                if applied.filled > 0 {
                    // The rows of the navigator read their counts when they are drawn.
                    self.nav_values_changed();
                }
                let asked = applied.ask_again
                    && self.request_stats(later_batch_size(self.summary.pending_stats));
                if !asked {
                    // Every row has its counts, or will not get any: the order by size of
                    // change is settled now, once. No other order depends on them.
                    self.nav_rows_changed();
                }
                // The File Info rows show the change and review facts that may have moved.
                self.rebuild_file_info();
            }
            WorkerResp::FileLoaded {
                seq,
                focused,
                old_syntax: _,
                new_syntax: _,
                behind,
            } => {
                let Some(load) = self.take_load(seq) else {
                    return;
                };
                // A diff is of the review, or what one commit changed; never the older version
                // of a source a blame peeled back to.
                self.source_rev = None;
                let of_another = self.focused_rev != load.rev;
                self.focused_rev = load.rev.clone();
                self.old_identifiers.clear();
                self.new_identifiers.clear();
                // Another file, or the diff of the file whose source was shown, starts at
                // its top. The same diff computed again keeps the reader's row.
                let same_file = self.main_view_mode == MainViewMode::Diff
                    && !of_another
                    && self.focused.as_ref().map(|f| f.stat.path.as_str())
                        == Some(focused.stat.path.as_str());
                // And the reader's line: the cursor stays on it through another version of
                // the same diff, and starts on the first change of another file.
                let kept_cursor = self.active_diff_cursor.filter(|_| same_file);
                self.focused = Some(*focused);
                self.unread = None;
                if same_file {
                    self.main_rows_changed();
                } else {
                    self.main_file_changed();
                }
                self.active_diff_cursor = self.diff_cursor_after_load(kept_cursor);
                self.main_view_mode = MainViewMode::Diff;
                self.shown_as = Some((MainViewMode::Diff, self.config.target.clone()));
                self.background.load_dropped = false;
                if load.rev.is_none() {
                    self.file_version_loaded(seq, &load.path, behind);
                }
                if self.nav_modifier_held {
                    self.ensure_focused_identifiers();
                }
                self.rebuild_file_info();
                self.sync_symbol_list();
                self.sync_preview_after_load(load.preview_kept);
                self.continue_jump_after_load(&load.path);
                self.arrive_at_place(&load.path);
                self.start_syntax_for_focused(same_file);
                self.request_dossier_if_wanted();
            }
            WorkerResp::SourceLoaded {
                seq,
                source,
                syntax: _,
                gutter,
                behind,
            } => {
                let Some(load) = self.take_load(seq) else {
                    return;
                };
                // The version is the one this answer carries, not the one asked for: a failed
                // load leaves the pane on the version it showed.
                self.source_rev = load.rev.clone();
                self.source_gutter = gutter.map(|gutter| *gutter);
                // Parsed lazily, only while `⌘` is held.
                self.source_identifiers = Vec::new();
                let same_file = self.main_view_mode == MainViewMode::Source
                    && self.source_view.as_ref().map(|sv| sv.path.as_str())
                        == Some(source.path.as_str());
                self.source_view = Some(*source);
                self.unread = None;
                self.rebuild_file_info();
                if same_file {
                    self.main_rows_changed();
                    if self.find.is_some() {
                        // The same file read again: the bar finds its matches in the new text.
                        self.recompute_find();
                    }
                } else {
                    // The bar found its matches in the file that left the pane.
                    self.close_find();
                    self.main_file_changed();
                }
                // `⌘`/`Ctrl`+click keeps working on the file that just arrived.
                if self.nav_modifier_held && self.view() == WorkspaceView::Repo {
                    self.ensure_source_identifiers();
                }
                self.main_view_mode = MainViewMode::Source;
                self.shown_as = Some((MainViewMode::Source, self.repo_target()));
                self.background.load_dropped = false;
                self.file_version_loaded(seq, &load.path, behind);
                let opens_at = load.line.map(|line| (DiffSide::New, line, None));
                self.active_diff_cursor = self.source_cursor_after_load(opens_at.or_else(|| {
                    self.active_diff_cursor
                        .filter(|_| same_file || load.cursor_carries)
                }));
                if load.line.is_some()
                    && let Some((_, line, _)) = self.active_diff_cursor
                {
                    self.pending_scroll_key = Some(self.source_line_key(line));
                }
                self.sync_symbol_list();
                self.sync_preview_after_load(load.preview_kept);
                self.continue_jump_after_load(&load.path);
                self.arrive_at_place(&load.path);
                self.version_arrived();
                self.reopen_file_time();
                self.start_syntax_for_source(same_file);
                self.request_dossier_if_wanted();
                self.blame_after_source_loaded();
            }
            WorkerResp::LineFound { seq, path, line } => self.line_found(seq, path, line),
            WorkerResp::ShownCompared {
                seq,
                path,
                changed,
                agent,
            } => {
                // A file asked for since then says itself which version it is.
                if seq == self.background.file_seq && self.shown_path() == Some(path.as_str()) {
                    self.reading
                        .compared(&path, changed, agent, &self.code_assistant);
                    self.dirty_banner |= changed;
                }
            }
            WorkerResp::RepoFilesLoaded {
                seq,
                files,
                truncated,
            } => {
                if seq != self.repo_files_seq {
                    // Another listing was asked for while this one was on its way.
                    return;
                }
                if self.background.reload.is_some() {
                    // Listed for the review that is being left: asked for again when the
                    // reload is answered.
                    return;
                }
                self.repo_files_target = self.background.repo_files_request_target.take();
                let handoff_missing = self
                    .pending_repo_handoff
                    .as_ref()
                    .is_some_and(|(path, _)| !files.iter().any(|listed| &listed.path == path));
                self.repo_files = files.iter().map(|info| info.path.clone()).collect();
                self.answer_places_changed();
                self.repo_file_info = files;
                // The files at a commit open at one of them, whatever the reader was in.
                let first_browse_file = (self.is_read_only_browse()
                    && (self.pending_repo_handoff.is_none() || handoff_missing)
                    && self.source_view.is_none()
                    && self.pending_load().is_none())
                .then(|| self.repo_files.first().cloned())
                .flatten();
                self.repo_files_truncated = truncated;
                if let Some(path) = first_browse_file {
                    self.pending_repo_handoff = Some((path, 1));
                }
                if let Some(notice) = glintdiff_core::workspace_view::repo_files_notice(
                    truncated,
                    glintdiff_core::git::MAX_REPO_FILES,
                ) {
                    self.status_message = Some(notice);
                }
                self.nav_rows_changed();
                self.repo_files_loaded = true;
                self.clear_repo_files_request();
                self.repo_files_arrived();
                self.keeping_lines_asked(|s| s.resolve_repo_handoff(None));
            }
            WorkerResp::ExternalSynced { report } => {
                self.background.syncing = false;
                let pr_part = match &report.context.pull_request {
                    Some(pr) => format!("PR #{} ({} checks)", pr.number, pr.checks.len()),
                    None => "no PR".to_string(),
                };
                let issue_part = format!("{} issue(s)", report.context.issues.len());
                let warn = report
                    .warnings
                    .first()
                    .map(|w| format!(" · {w}"))
                    .unwrap_or_default();
                let failed =
                    matches!(report.host, HostState::Failed(_)) || !report.failures.is_empty();
                self.keep_sync(&report);
                self.set_external(report.context);
                let said = format!("Synced {pr_part}, {issue_part}{warn}");
                self.say_outcome(if failed { Err(said) } else { Ok(said) });
            }
            WorkerResp::OverviewLoaded { seq, facts } => self.overview_arrived(seq, *facts),
            WorkerResp::ExportSaved { message } => self.status_message = Some(message),
            WorkerResp::ReviewPublished { message } => {
                self.background.publishing = false;
                self.review_sent();
                let mut said = format!("Published PR review: {message}");
                // A pull request opened from the queue: the key that goes on is named, and
                // nothing opens until it is pressed.
                if let Some(view) = self.next_in_queue_view() {
                    said.push_str(" · ");
                    said.push_str(&glintdiff_core::review_queue::text::published_next_hint(
                        view,
                    ));
                }
                self.status_message = Some(said);
                // The comments that went out are locked now: read them again, so their cards
                // say so and offer no Edit.
                self.refresh_entries();
                if self.parked.is_some() {
                    self.parked_is_old();
                } else if let Some(path) = self.selected_path.clone() {
                    self.select_file(&path);
                }
            }
            WorkerResp::PublishRefused { why } => {
                self.background.publishing = false;
                self.review_refused(&why);
            }
            WorkerResp::ThreadActed {
                thread_id,
                action,
                outcome,
            } => {
                // The dialog and a reply being written are left as they are.
                let finished = self.thread_actions.finish(&thread_id, action, outcome);
                if let Some(report) = finished.report {
                    self.keep_sync(&report);
                    self.set_external(report.context);
                }
                self.say_outcome(match finished.failed {
                    true => Err(finished.message),
                    false => Ok(finished.message),
                });
            }
            WorkerResp::LinksLoaded { external } => {
                // A review on its way brings its own, made with the same patterns.
                if self.background.reload.is_none() {
                    self.set_external(*external);
                }
            }
            WorkerResp::WorktreesLoaded {
                seq,
                worktrees,
                error,
            } => self.apply_worktrees(seq, worktrees, error),
            WorkerResp::RefsLoaded { seq, refs, error } => {
                self.apply_branches_loaded(seq, refs, error)
            }
            WorkerResp::AheadBehindLoaded {
                seq,
                base,
                counts,
                error,
            } => self.apply_branch_counts(seq, base, counts, error),
            WorkerResp::DefinitionResolved {
                seq,
                query_name,
                mut matches,
                peek_only,
                initial_snippet,
            } => {
                if seq != self.background.nav_seq {
                    return;
                }
                if matches.is_empty() {
                    self.status_message = Some(if query_name.is_empty() {
                        "No navigable identifier on this line".to_string()
                    } else {
                        format!("No definition found for `{query_name}`")
                    });
                } else if matches.len() == 1 {
                    let target = matches.remove(0);
                    if !peek_only {
                        self.navigate_to_target(target.path, target.line, target.side, true, None);
                    } else if let Some(snippet) = initial_snippet {
                        self.show_peek_snippet(*snippet);
                    } else {
                        // The worker could not read it with the definition; asking for it
                        // alone says why.
                        self.open_peek_snippet(&target);
                    }
                } else {
                    self.def_picker = Some(DefinitionPickerState {
                        query_name,
                        matches,
                        selected: 0,
                        peek_only,
                    });
                }
            }
            WorkerResp::PeekSnippetLoaded { seq, snippet } => {
                if seq == self.background.nav_seq {
                    self.show_peek_snippet(*snippet);
                }
            }
            WorkerResp::CommitLogLoaded { .. }
            | WorkerResp::CommitDetailLoaded { .. }
            | WorkerResp::FileHistoryLoaded { .. }
            | WorkerResp::FileDossierLoaded { .. } => self.apply_history_resp(resp),
            WorkerResp::JobDone(job) => match job {},
            WorkerResp::Error { seq, task, message } => self.apply_worker_error(seq, task, message),
        }
    }

    pub(crate) fn apply_worker_error(&mut self, seq: u64, task: WorkerTask, message: String) {
        match task {
            WorkerTask::Open => self.worker_stopped(Some(message)),
            WorkerTask::Reload => {
                if seq != self.background.reload_seq {
                    return;
                }
                match self.background.reload.take() {
                    Some(pending) => self.reload_failed(pending, &message),
                    None => {
                        self.first_list_failed();
                        self.say_failed(format!("Load error: {message}"));
                    }
                }
            }
            WorkerTask::File => {
                let Some(load) = self.take_load(seq) else {
                    return;
                };
                self.background.jump = None;
                let place = self.returning_to.take();
                if self.shown_path() != Some(load.path.as_str()) {
                    self.pane_of_unread(&load, message, place);
                    return;
                }
                self.say_failed(format!("Failed to load {}: {message}", load.path));
                // The pane is in Diff view with what was loaded before: the list follows it.
                self.main_view_mode = MainViewMode::Diff;
                self.sync_symbol_list();
                self.resume_syntax_if_interrupted();
            }
            WorkerTask::Source => {
                let Some(load) = self.take_load(seq) else {
                    return;
                };
                self.background.jump = None;
                let place = self.returning_to.take();
                self.version_not_read();
                if load.rev.is_none() && self.shown_path() != Some(load.path.as_str()) {
                    self.pane_of_unread(&load, message, place);
                    return;
                }
                self.say_failed(format!("Failed to read {}: {message}", load.path));
                self.resume_syntax_if_interrupted();
            }
            WorkerTask::RepoFiles => {
                if seq != self.repo_files_seq {
                    // A listing that was replaced while on its way does not report, and does
                    // not clear the request that replaced it.
                    return;
                }
                self.clear_repo_files_request();
                self.say_failed(format!("Repo file list error: {message}"));
            }
            WorkerTask::Sync => {
                self.background.syncing = false;
                self.sync_failed(&message);
                self.say_failed(format!("External sync failed: {message}"));
            }
            WorkerTask::Publish => {
                self.background.publishing = false;
                self.review_not_sent(&format!("Publish failed: {message}"));
            }
            WorkerTask::Definition => {
                if seq == self.background.nav_seq {
                    self.say_failed(format!("Navigation error: {message}"));
                }
            }
            WorkerTask::Peek => {
                if seq == self.background.nav_seq {
                    self.say_failed(format!("Peek failed: {message}"));
                }
            }
            WorkerTask::CommitLog => {
                if self.commit_log_failed(seq) {
                    self.say_failed(format!("Commits: {message}"));
                }
            }
            WorkerTask::CommitDetail => {
                if seq == self.history.inspector_seq {
                    self.open_commit_failed();
                    self.say_failed(format!("Commit: {message}"));
                }
            }
            WorkerTask::FileHistory => {
                if self.file_time_failed(seq) {
                    self.say_failed(format!("File history: {message}"));
                }
            }
            WorkerTask::FileDossier => {
                if seq == self.file_dossier.seq {
                    self.file_dossier.loading = false;
                    self.file_dossier.error = Some(message);
                }
            }
        }
    }

    /// The review is resolved and its change list is in: shows it, and asks for what was held
    /// back while it was on its way.
    ///
    /// `first_list` says that the changes of this review had not been listed before.
    fn finish_reload(&mut self, pending: PendingReload, first_list: bool) {
        if pending.switches_review {
            // Everything that belongs to the review left behind is dropped, also the file in
            // the pane: it is not a file of this review.
            self.selected_path = None;
            self.main_view_mode = MainViewMode::Diff;
            self.parked = None;
            self.focused = None;
            self.focused_rev = None;
            self.source_view = None;
            self.clear_syntax();
            self.main_file_changed();
            self.jump_history = Default::default();
            self.comment_cursor = None;
            self.def_picker = None;
            self.peek_snippet = None;
            self.composer_open = false;
            self.publish_open = false;
            self.changes.for_another_review();
            self.active_diff_cursor = None;
            self.highlighted_line = None;
            // Nor is where the reader was in it.
            self.frame = self.frame.for_another_review();
            self.returning_to = None;
            self.place_scroll = None;
            self.pending_repo_handoff = None;
            self.code.asked.clear();
            self.forget_history();
            self.forget_file_dossier();
            // The files listed are of the tree that was left.
            self.repo_files.clear();
            self.repo_file_info.clear();
            self.answer_places_changed();
            // What was on its way was too. The commits ask for theirs as they come on screen.
            self.background.load = None;
            self.background.jump = None;
            // It is another piece of work: its views as it was left, or its changes.
            self.show_arriving_item();
            // Nor is a file the reviewer asked to see whole there asked for here, also when
            // the two reviews share a session.
            self.background.whole_files.review_changed();
            self.unread = None;
            self.threads_review_changed();
            // The conversation and its drafts belong to the review; a running turn is dropped.
            if let Some(ws) = &self.workspace {
                let runners = glintdiff_core::assistant::runner::AssistantRunners::load(
                    ws,
                    &self.app_config.assistant,
                );
                let proposals = ws.store.list_comment_proposals(ws.session.id, true);
                self.load_assistant_runners(runners);
                if let Ok(proposals) = proposals {
                    self.set_suggestions(proposals);
                }
            }
        }

        self.base_resolved();
        let restored = pending.then == AfterReload::Restore;
        if matches!(
            pending.then,
            AfterReload::Switched | AfterReload::PullRequest { .. }
        ) {
            // Expanded context belongs to the target that was left; the file asked for below
            // is loaded without it.
            self.diff_opts.expanded_gaps.clear();
            self.diff_opts.expand_all_context = false;
        }

        // The file to show: the one that was asked for while the reload was on its way, else
        // the selected one again, else the first of the list.
        // A file that was asked for meanwhile and that the review does not change any more.
        let held = self.background.load.as_ref();
        let gone = held
            .filter(|load| !pending.switches_review && load.view == MainViewMode::Diff)
            .filter(|load| load.rev.is_none())
            .map(|load| load.path.clone())
            .filter(|path| self.row_to_load(path).is_none());
        if pending.switches_review {
            self.arrive();
        } else if first_list {
            self.show_after_first_list();
        } else if self.parked.is_some() {
            // The diff of a commit is in the pane, which no reload changes.
            if !restored {
                self.parked_is_old();
            }
            self.ask_for_held_file();
        } else if !self.ask_for_held_file() && !(restored && self.shows_selected_file()) {
            // Back on the review that never left the screen the pane is left as it is.
            self.show_selected_again();
        }
        // Covers the branches above that left no file focused.
        self.sync_symbol_list();

        // After the file, so the pane does not wait for a listing of the whole repository.
        if self.repo_files_loaded || self.background.repo_files_requested {
            self.repo_files_loaded = false;
            self.repo_files_target = None;
            self.clear_repo_files_request();
            self.ensure_repo_files_loaded();
        }
        // A ref can be moved by another program while the review is open.
        if self.open_pr.open {
            self.request_branches();
        }

        if pending.switches_review || matches!(pending.then, AfterReload::PullRequest { .. }) {
            self.queue_review_shown();
        }

        match pending.then {
            AfterReload::Reloaded => {
                self.status_message = Some(match gone {
                    Some(path) => {
                        format!("Reloaded repository. {path} is not in the review any more.")
                    }
                    None => "Reloaded repository.".to_string(),
                });
            }
            AfterReload::Switched => self.say_target_switched(),
            AfterReload::PullRequest { notice } => {
                self.open_pr = Default::default();
                self.pull_request_is_current();
                self.status_message = Some(notice);
            }
            // The status bar keeps saying why the review did not change.
            AfterReload::Restore => {}
        }
        self.say_review_not_sent();
        if pending.switches_review {
            // The dialog it was asked for in has closed by now.
            self.keyboard_to_kept_pane();
        }
    }

    /// Asks for the file that was opened while the answer it waited for was on its way. Returns
    /// whether there is one: a diff of a file that is no change is none.
    fn ask_for_held_file(&mut self) -> bool {
        let Some(load) = self.background.load.take() else {
            return false;
        };
        let of_review = load.view == MainViewMode::Diff && load.rev.is_none();
        if of_review && self.row_to_load(&load.path).is_none() {
            return false;
        }
        if load.unchanged && self.is_change(&load.path) {
            let jump = self.background.jump.take();
            match jump.filter(|jump| jump.path == load.path) {
                Some(jump) => self.start_jump(
                    PendingJump {
                        in_diff: true,
                        ..jump
                    },
                    false,
                    None,
                ),
                None => self.select_file(&load.path),
            }
            return true;
        }
        self.keeping_lines_asked(|s| s.request_load(load));
        true
    }

    /// Whether the review changes the file at `path`, as far as its changes are listed.
    pub(crate) fn is_change(&self, path: &str) -> bool {
        self.entries.iter().any(|entry| entry.stat.path == path)
    }

    /// Whether the review is known to leave the file at `path` alone. While its changes are
    /// being listed nothing is known: a file opened until then stays on Changed, which shows
    /// its diff once the list has it.
    pub(crate) fn is_no_change(&self, path: &str) -> bool {
        !self.is_listing_changes() && !self.is_change(path)
    }

    /// The changes of a review are known for the first time, or cannot be listed: the file
    /// opened in the meantime comes into the pane, the one that shows is read again, or the tab
    /// gets the file it was left at.
    fn show_after_first_list(&mut self) {
        if self.ask_for_held_file() {
            return;
        }
        if self.reads_commit() {
            // What one commit changed needs no list. The file under it was read without one.
            self.parked_is_old();
        } else if self.tab_shows_file() && self.shown_path().is_some() {
            self.show_selected_again();
        } else {
            self.arrive();
        }
    }

    /// The changes that were asked for when the repository was opened cannot be listed. What
    /// does not need them shows all the same.
    fn first_list_failed(&mut self) {
        if self.is_listing_changes() {
            self.background.changes = ChangeList::Failed;
            self.show_after_first_list();
        }
    }

    fn show_selected_again(&mut self) {
        self.keeping_lines_asked(Self::load_selected_again);
    }

    fn load_selected_again(&mut self) {
        match self.selected_path.clone() {
            Some(path) if self.main_view_mode == MainViewMode::Source => {
                let place = self.main_place().filter(|place| place.path == path);
                match place.filter(|place| place.unchanged && self.is_change(&path)) {
                    Some(place) => {
                        self.open_place(place);
                    }
                    None => self.read_source_again(&path),
                }
            }
            Some(path) if self.is_change(&path) => self.select_file(&path),
            // All files had its diff. It is no change any more: its text is what is left.
            Some(path) if self.view() == WorkspaceView::Repo => self.load_source(&path),
            // Without a file of its own All files stays empty.
            _ if self.view() == WorkspaceView::Repo => {}
            _ => self.show_first_file(),
        }
    }

    /// The first file of the list comes into the pane, or none when there is none.
    pub(crate) fn show_first_file(&mut self) {
        match self.first_visible_path() {
            Some(first) => self.select_file(&first),
            None => {
                self.focused = None;
                self.clear_syntax();
                self.main_file_changed();
                self.selected_path = None;
            }
        }
    }

    fn say_target_switched(&mut self) {
        if let Some(browse) = BrowseRef::of_target(&self.config.target) {
            self.status_message = Some(format!("{}.", browse.banner()));
            return;
        }
        let target = &self.config.target;
        let name = match &self.workspace {
            Some(ws) if target.is_checked_out() => {
                glintdiff_core::review_scope::scope_name(target, &ws.context)
            }
            _ => target.label(),
        };
        self.status_message = Some(format!("Reviewing: {name}"));
    }

    /// The new target did not resolve: the review stays as it was.
    ///
    /// The worker is asked to resolve the review on screen once more. A reload that failed
    /// may have overtaken one that resolved, which leaves the worker on a review that was
    /// never shown; and whatever was stored while the reload was on its way has not been
    /// listed. What was held back is asked for when that answer is there.
    fn reload_failed(&mut self, pending: PendingReload, message: &str) {
        self.base_not_resolved();
        self.keep_review_on_screen(pending.previous);
        let status = format!("Reload failed: {message}");
        if matches!(pending.then, AfterReload::PullRequest { .. }) {
            self.open_pr.fetching = None;
            self.open_pr.error = Some(status.clone());
            self.queue_opening_ended();
        }
        if pending.then == AfterReload::Restore {
            // The review on screen does not resolve any more either. Nothing else to go
            // back to: what was held back is asked for as it is.
            self.first_list_failed();
            self.ask_for_held_file();
            self.say_failed(status);
            if self.background.repo_files_requested {
                self.clear_repo_files_request();
                self.ensure_repo_files_loaded();
            }
            return;
        }
        self.request_reload(AfterReload::Restore);
        self.say_failed(status);
    }

    /// The review on screen stays the one it is: `target`. The pane goes on with the text it
    /// shows, and the banner with what it said of it.
    fn keep_review_on_screen(&mut self, target: DiffTarget) {
        self.config.target = target;
        self.reading.reread_failed();
        let parked = self.parked.as_ref();
        let path = parked.map_or_else(|| self.shown_path(), |parked| parked.path());
        self.dirty_banner |= path.is_some_and(|path| self.reading.is_behind(path));
    }

    /// The other review that is being resolved is not wanted any more. The worker may have
    /// resolved it already, so it is asked for the one on screen once more.
    pub(crate) fn call_off_review_switch(&mut self) {
        let switch = self.background.reload.take_if(|r| r.switches_review);
        if let Some(switch) = switch {
            self.keep_review_on_screen(switch.previous);
            self.request_reload(AfterReload::Restore);
        }
    }
}

/// The changed line nearest to `line` in `diff`, for the Review ↔ Repo handoff. Changed lines
/// come first; a diff with only context lines falls back to any line it shows.
fn nearest_changed_line(diff: &glintdiff_core::diff::FileDiff, line: u32) -> Option<u32> {
    let nearest = |changed_only: bool| {
        diff.hunks
            .iter()
            .flat_map(|hunk| hunk.lines.iter())
            .filter(|line| {
                !changed_only || line.kind != glintdiff_core::diff::DiffLineKind::Context
            })
            .filter_map(|line| line.new_line)
            .min_by_key(|candidate| candidate.abs_diff(line))
    };
    nearest(true).or_else(|| nearest(false))
}
