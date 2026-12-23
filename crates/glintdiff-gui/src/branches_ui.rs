//! The branches and tags of the repository and the pull requests fetched into it, as the
//! switcher lists them, with lazily counted ahead/behind; and Browse-at-Ref: reading the files
//! of a commit, a branch or a tag with nothing checked out.
//!
//! The entries, their words and their order come from `glintdiff_core::refs`. This module holds
//! the listing and the counts that are on their way; `switcher_ui` draws the rows and has what
//! can be done with one.

use glintdiff_core::git::DiffTarget;
use glintdiff_core::refs::{self, AheadBehind, BrowseRef, RefList};

use crate::frame_ui::WindowTab;
use crate::{AppState, WorkspaceView};

/// What is known of them: the listing and the counts that are still on their way.
pub struct BranchUi {
    pub refs: RefList,
    pub loading: bool,
    pub error: Option<String>,
    /// The number of the listing, so an older answer changes nothing.
    pub seq: u64,
    /// The number of the ahead/behind answer on its way, so an overtaken one is dropped.
    pub counts_seq: u64,
    pub counts_in_flight: bool,
    pub counts_error: Option<String>,
    /// The keys of the batch on its way, so an answer says which rows it was about.
    pub pending_keys: Vec<String>,
    /// The default branch the counts are against, once the worker named it.
    pub base: Option<String>,
    /// Changes whenever the rows do, so the virtual list is built again.
    pub version: u64,
    /// The time the rows are read against, kept when the listing arrives so a frame never
    /// reads a clock.
    pub now: i64,
}

impl Default for BranchUi {
    fn default() -> Self {
        Self::new()
    }
}

impl BranchUi {
    pub fn new() -> Self {
        Self {
            refs: RefList::default(),
            loading: false,
            error: None,
            seq: 0,
            counts_seq: 0,
            counts_in_flight: false,
            counts_error: None,
            pending_keys: Vec::new(),
            base: None,
            version: 0,
            now: 0,
        }
    }
}

impl AppState {
    /// Asks the worker for the branches and tags, dropping the previous listing.
    pub fn request_branches(&mut self) {
        self.branches.seq += 1;
        self.branches.loading = true;
        self.branches.refs = RefList::default();
        self.branches.counts_seq += 1;
        self.branches.counts_in_flight = false;
        self.branches.counts_error = None;
        self.branches.pending_keys.clear();
        self.branches.base = None;
        self.branches.version += 1;
        self.send_worker(crate::worker::WorkerReq::ListRefs {
            seq: self.branches.seq,
        });
    }

    /// Applies a listing and asks for the counts of the rows in view.
    pub fn apply_branches_loaded(&mut self, seq: u64, refs: RefList, error: Option<String>) {
        if seq != self.branches.seq {
            return;
        }
        self.branches.loading = false;
        self.branches.refs = refs;
        self.branches.error = error;
        self.branches.now = chrono::Utc::now().timestamp();
        self.branches.counts_seq += 1;
        self.branches.counts_in_flight = false;
        self.branches.counts_error = None;
        self.branches.pending_keys.clear();
        self.branches.base = None;
        self.branches.version += 1;
        self.request_branch_counts();
    }

    /// Applies ahead/behind counts in place; no row moves.
    pub fn apply_branch_counts(
        &mut self,
        seq: u64,
        base: Option<String>,
        counts: Vec<(String, AheadBehind)>,
        error: Option<String>,
    ) {
        if seq != self.branches.counts_seq {
            return;
        }
        let requested = std::mem::take(&mut self.branches.pending_keys);
        self.branches.counts_in_flight = false;
        match base {
            Some(base) => self.branches.base = Some(base),
            // There is no default branch to compare with: no later batch can find one.
            None => self.branches.refs.mark_all_counts_unavailable(),
        }
        if let Some(error) = error {
            self.branches.counts_error = Some(error);
        }
        self.branches.refs.apply_counts(&counts);
        let missing: Vec<String> = requested
            .into_iter()
            .filter(|key| !counts.iter().any(|(counted, _)| counted == key))
            .collect();
        self.branches.refs.mark_counts_unavailable(&missing);
        self.request_branch_counts();
    }

    /// Asks for the next batch of counts while the switcher, which shows them, is open: the
    /// rows in view first, then the rest.
    pub fn request_branch_counts(&mut self) {
        if !self.open_pr.open || self.branches.counts_in_flight {
            return;
        }
        let tips = self.switcher_tips();
        if tips.is_empty() {
            return;
        }
        self.branches.counts_seq += 1;
        self.branches.counts_in_flight = true;
        self.branches.pending_keys = tips.iter().map(|tip| tip.key.clone()).collect();
        self.send_worker(crate::worker::WorkerReq::AheadBehind {
            seq: self.branches.counts_seq,
            tips,
        });
    }

    /// Whether Repo View is reading a ref that is not the checked-out working tree.
    pub fn is_read_only_browse(&self) -> bool {
        self.view() == WorkspaceView::Repo
            && glintdiff_core::refs::is_read_only_browse(self.browse_ref())
    }

    /// The ref Repo View browses, when it is not the working tree.
    pub fn browse_ref(&self) -> Option<&BrowseRef> {
        self.views.memory().browse_ref.as_ref()
    }

    /// The target Repo View's tree, Source view, symbols, previews and blame read: the
    /// reviewed target, or the branch, tag or commit being browsed.
    pub fn repo_target(&self) -> DiffTarget {
        if self.view() != WorkspaceView::Repo {
            return self.config.target.clone();
        }
        match self.browse_ref() {
            Some(browse) => browse.target(),
            None => self.config.target.clone(),
        }
    }

    /// The base a comparison can resolve: the ref of a checked-out review, else the commit the
    /// app's cascade landed on.
    pub fn review_base(&self) -> String {
        let Some(ws) = &self.workspace else {
            return self.config.target.label();
        };
        if self.config.target.is_checked_out() {
            ws.context.base_ref.clone()
        } else {
            ws.context
                .base_oid
                .clone()
                .unwrap_or_else(|| ws.context.base_ref.clone())
        }
    }

    /// Browses `browse` in Repo View, or returns to the working tree with `None`. The file the
    /// reader was in is kept when it exists there; another file opens when it does not.
    pub fn set_browse_ref(&mut self, browse: Option<BrowseRef>) {
        // The files of a ref are read on All files.
        self.leave_commits_for_files();
        // Code Mode works on the working tree only: its agent is stopped before the ref is
        // shown, and going back does not start it again.
        if browse.is_some() {
            self.leave_code_mode();
        }
        let keep = self.place_in_tree(browse.as_ref().map(|browse| browse.rev.as_str()));
        let browsing = browse.is_some();
        self.views.memory_mut().browse_ref = browse;
        self.source_view = None;
        self.clear_syntax();
        self.source_rev = None;
        self.source_identifiers.clear();
        self.source_gutter = None;
        self.blame.ready();
        // Whatever was asked of the tree that is being left is dropped: its answer would be
        // another target's file, definition or dossier.
        self.forget_load();
        self.forget_file_dossier();
        self.file_info.clear();
        self.repo_files.clear();
        self.answer_places_changed();
        // The classified listing belongs to the tree the app just left, and the filters are
        // applied to it: a stale one would show the working tree's files while browsing.
        self.repo_file_info.clear();
        self.repo_files_loaded = false;
        self.code.time = None;
        self.code.time_again = None;
        self.code.now = None;
        self.open_in_tree(keep);
        // Where Code was belongs to the tree that is being left as well.
        self.frame.code_place = None;
        self.returning_to = None;
        if browsing {
            self.main_view_mode = crate::MainViewMode::Source;
            self.nav_scope = crate::NavScope::AllFiles;
        } else {
            // The banner goes and the pane can be empty for a moment.
            self.keyboard_to(self.focused_pane());
        }
        self.main_rows_changed();
        self.nav_rows_changed();
        // Always asked again: an answer for the tree that was shown may be on its way.
        self.request_repo_files();
    }

    /// Forgets a ref Repo View remembered, from any view. The pane's content belongs to that
    /// ref, so it is dropped too: the next file is read from the review.
    pub fn forget_browse_ref(&mut self) {
        if self
            .views
            .memory_of(WorkspaceView::Repo)
            .browse_ref
            .is_none()
        {
            // Nothing remembered: the pane and the listing are the review's and are kept.
            return;
        }
        self.views.memory_of_mut(WorkspaceView::Repo).browse_ref = None;
        self.code.time = None;
        self.code.time_again = None;
        self.code.now = None;
        self.source_view = None;
        self.clear_syntax();
        self.source_rev = None;
        self.source_identifiers.clear();
        self.source_gutter = None;
        self.file_info.clear();
        self.repo_files.clear();
        self.answer_places_changed();
        self.repo_file_info.clear();
        self.repo_files_loaded = false;
        self.pending_repo_handoff = None;
        self.main_rows_changed();
        self.nav_rows_changed();
    }

    /// Esc from Browse-at-Ref, or the banner's button: the working tree again.
    pub fn return_to_working_tree(&mut self) {
        self.set_browse_ref(None);
        self.status_message = Some("Back to the working tree.".to_string());
    }

    /// Reads the files of the branch or tag `name` (a full name) as they are at its tip, asking
    /// first when text would be lost.
    pub fn browse_listed_ref(&mut self, name: &str) {
        let refs = &self.branches.refs.rows;
        let entry = refs.iter().find(|entry| entry.full_name == name);
        match entry.and_then(BrowseRef::of_entry) {
            Some(browse) => self.request_browse(browse),
            None => {
                self.status_message = Some("This row has no commit to browse yet.".to_string());
            }
        }
    }

    /// Shows the comparison once the worker has resolved it, asking first when text would be
    /// lost. It is a piece of work of its own: it opens at its changes, or where it was left.
    /// The one that is on screen already shows its changes.
    pub(crate) fn compare_in_review(&mut self, target: DiffTarget, notice: String) {
        if target.same_review(&self.config.target) && !self.is_switching_review() {
            self.show_tab(WindowTab::Changes, None);
            self.set_target(target.clone());
        } else {
            self.request_target_switch(target.clone());
        }
        // Not while the question is open, nor over the reason it could not be resolved.
        if self.config.target == target {
            self.status_message = Some(notice);
        }
    }
}

/// Rows for the headless scenes: the sample refs of a repository, read at the sample clock.
#[doc(hidden)]
pub fn sample_ui() -> BranchUi {
    let mut ui = BranchUi::new();
    ui.refs = refs::sample_refs();
    ui.now = refs::SAMPLE_NOW;
    ui.base = Some("main".to_string());
    ui
}
