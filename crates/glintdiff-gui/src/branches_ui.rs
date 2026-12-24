//! The branches and tags of the repository and the pull requests fetched into it, as the
//! switcher lists them, with lazily counted ahead/behind; and whether what is open is the files
//! at a commit, a branch or a tag, read with nothing checked out. They are an item of their own
//! in the strip (`open_items.rs`), beside the review they were opened from.
//!
//! The entries, their words and their order come from `glintdiff_core::refs`. This module holds
//! the listing and the counts that are on their way; `switcher_ui` draws the rows and has what
//! can be done with one.

use glintdiff_core::git::DiffTarget;
use glintdiff_core::refs::{self, AheadBehind, BrowseRef, RefList};

use crate::AppState;
use crate::frame_ui::WindowTab;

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

    /// Applies a listing and asks for the counts of the rows on screen.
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

    /// Asks for the next batch of counts while the switcher, which shows them, is open.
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

    /// Whether what is open is the files at a commit, a branch or a tag, and no review.
    pub fn is_read_only_browse(&self) -> bool {
        let ws = self.workspace.as_ref();
        ws.is_some_and(|ws| BrowseRef::is_target(&ws.target))
    }

    /// The ref whose files are open, when that is what is open.
    pub fn browse_ref(&self) -> Option<BrowseRef> {
        BrowseRef::of_target(&self.workspace.as_ref()?.target)
    }

    /// The target the tree, the text of a file, its symbols, previews and blame are read at.
    pub fn repo_target(&self) -> DiffTarget {
        self.config.target.clone()
    }

    /// The base a comparison can resolve: the ref of a checked-out review, else the commit the
    /// app's cascade landed on. The files at a commit have none: it is the one of the review
    /// they were opened from.
    pub fn review_base(&self) -> String {
        let Some(ws) = &self.workspace else {
            return self.config.target.label();
        };
        if let Some(base) = self.base_beside_files() {
            return base;
        }
        if self.config.target.is_checked_out() {
            ws.context.base_ref.clone()
        } else {
            ws.context
                .base_oid
                .clone()
                .unwrap_or_else(|| ws.context.base_ref.clone())
        }
    }

    /// The files at a commit have no review of their own: says so to a reader who asks for it.
    /// Returns whether that is what is open.
    pub(crate) fn refuses_review_of_files(&mut self) -> bool {
        let Some(browse) = self.browse_ref() else {
            return false;
        };
        self.status_message = Some(format!(
            "These are the files at {}, with nothing to review. Esc goes back to the review.",
            browse.label
        ));
        true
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
