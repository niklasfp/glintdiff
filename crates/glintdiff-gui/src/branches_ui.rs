//! History's list on the left: the review that is open, the worktrees of the repository, the pull
//! requests fetched into it, its local and remote branches and its tags, under one filter, with
//! lazily counted ahead/behind. The commits of the row under the cursor are listed beside it.
//!
//! The rows, their words and their order come from `glintdiff_core::refs`. The row model is
//! [`crate::rows::BranchRows`], built by index and kept by [`crate::rows::RowCache`]; this
//! module decides only what the window draws and which worker request a key makes. What can be
//! done with a row (open it as an item, compare it, browse it) is asked for here and answered by
//! the switch and by Browse-at-Ref, which this module holds too.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use glintdiff_core::git::DiffTarget;
use glintdiff_core::pull_request::FetchedPullRequest;
use glintdiff_core::refs::{
    self, AHEAD_BEHIND_BATCH, AheadBehind, AheadBehindTip, BrowseRef, RefEntry, RefList,
    WorktreeInfo,
};
use rune::{Cursor, El, Key, KeyEvent, PointerPress, TextEdit, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::focus_ui::Move;
use crate::frame_ui::WindowTab;
use crate::history_ui::HistoryOf;
use crate::rows::{BranchRow, BranchRows};
use crate::theme::GuiTheme;
use crate::{AppState, FocusPane, WorkspaceView};

/// The key of the list's filter field.
pub const BRANCH_FILTER_KEY: &str = "branch-filter";
/// The key of the list.
pub const BRANCH_LIST_KEY: &str = "branch-list";

/// What the list holds: the listing, the filter, the cursor and the counts
/// that are still on their way.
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
    pub cursor: usize,
    /// The filter typed into the field.
    pub filter: TextEdit,
    /// The filter as it was applied (`Enter`, or leaving the field).
    pub filter_applied: String,
    /// Changes whenever the rows do, so the virtual list is built again.
    pub version: u64,
    /// The rows of the list the last frame showed.
    pub list_in_view: Range<usize>,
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
            cursor: 0,
            filter: TextEdit::default(),
            filter_applied: String::new(),
            version: 0,
            list_in_view: 0..0,
            now: 0,
        }
    }
}

impl AppState {
    /// Whether the History tab shows, which lists the branches and tags.
    pub fn branches_shown(&self) -> bool {
        self.tab() == WindowTab::History
    }

    /// What the review that is open is called in the list.
    pub(crate) fn history_item_label(&self) -> &'static str {
        let request = self.workspace.as_ref().and_then(|ws| ws.pull_request_key());
        if self.external.pull_request.is_some() || request.is_some() {
            "This pull request"
        } else if self.config.target.is_checked_out() {
            "This branch"
        } else {
            "This comparison"
        }
    }

    /// Whose commits a row stands for.
    pub(crate) fn history_of_row(&self, row: &BranchRow) -> Option<HistoryOf> {
        let refs = &self.branches.refs;
        Some(match row {
            BranchRow::Item => HistoryOf::Item,
            BranchRow::Worktree(at) => HistoryOf::Worktree(self.worktrees.get(*at)?.key()),
            BranchRow::PullRequest(at) => {
                HistoryOf::PullRequest(refs.pull_requests.get(*at)?.key.clone())
            }
            BranchRow::Ref(at) => HistoryOf::Ref(refs.rows.get(*at)?.full_name.clone()),
            BranchRow::Section(_) | BranchRow::Note(_) => return None,
        })
    }

    /// The row that stands for `of`.
    fn branch_row_of(&self, of: &HistoryOf) -> Option<usize> {
        let rows = self.branch_rows();
        (0..rows.len()).find(|at| {
            let row = rows.get(*at).and_then(|row| self.history_of_row(row));
            row.as_ref() == Some(of)
        })
    }

    /// The cursor goes to the row that stands for `of`, when it is listed.
    pub(crate) fn branch_cursor_to(&mut self, of: &HistoryOf) {
        self.branches.cursor = self.branch_row_of(of).unwrap_or(self.branches.cursor);
    }

    /// The Branches rows as they are now.
    pub fn branch_rows(&self) -> Rc<BranchRows> {
        self.branch_rows_versioned().0
    }

    /// The row under the cursor, when it is one a key acts on.
    pub fn branch_selected(&self) -> Option<BranchRow> {
        let rows = self.branch_rows();
        rows.get(self.branches.cursor)
            .filter(|_| rows.is_actionable(self.branches.cursor))
            .cloned()
    }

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
        self.branch_rows_changed();
        let of = self.history.of.clone();
        self.branch_cursor_to(&of);
        self.place_branch_cursor(None);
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

    /// Asks for the next batch of counts: the rows of the list in view first, then the rest.
    pub fn request_branch_counts(&mut self) {
        if !self.branches_shown() || self.branches.counts_in_flight {
            return;
        }
        let rows = self.branch_rows();
        let mut keys = Vec::new();
        let in_view = if self.branches.list_in_view.is_empty() {
            0..self.branches.cursor.saturating_add(20)
        } else {
            self.branches.list_in_view.clone()
        };
        for index in in_view {
            self.collect_branch_tip(rows.get(index), &mut keys);
        }
        for index in 0..rows.len() {
            self.collect_branch_tip(rows.get(index), &mut keys);
        }
        if keys.is_empty() {
            return;
        }
        keys.truncate(AHEAD_BEHIND_BATCH);
        self.branches.counts_seq += 1;
        self.branches.counts_in_flight = true;
        self.branches.pending_keys = keys.iter().map(|tip| tip.key.clone()).collect();
        self.send_worker(crate::worker::WorkerReq::AheadBehind {
            seq: self.branches.counts_seq,
            tips: keys,
        });
    }

    fn collect_branch_tip(&self, row: Option<&BranchRow>, keys: &mut Vec<AheadBehindTip>) {
        let refs = &self.branches.refs;
        let tip = match row {
            Some(BranchRow::Ref(at)) => refs
                .rows
                .get(*at)
                .filter(|entry| entry.ahead.is_none() && !entry.counts_unavailable)
                .and_then(AheadBehindTip::of),
            Some(BranchRow::PullRequest(at)) => refs
                .pull_requests
                .get(*at)
                .filter(|pr| pr.ahead.is_none() && !pr.counts_unavailable)
                .map(|pr| AheadBehindTip {
                    key: pr.key.head_ref(),
                    oid: pr.head_oid.clone(),
                }),
            _ => None,
        };
        let Some(tip) = tip else {
            return;
        };
        if !keys.iter().any(|known| known.key == tip.key) {
            keys.push(tip);
        }
    }

    /// Moves the cursor of the list, which shows the commits of the row it reaches.
    pub fn branch_move(&mut self, step: Move, tx: &mut Tx) {
        let rows = self.branch_rows();
        if rows.is_empty() {
            return;
        }
        let current = self.branches.cursor.min(rows.len().saturating_sub(1));
        let page = self.branches.list_in_view.len().max(1);
        let target = match step {
            Move::Top => 0,
            Move::Bottom => rows.len() - 1,
            Move::Activate | Move::Right => {
                self.branch_view_commits();
                return;
            }
            Move::Left => return,
            step => match step.rows(page) {
                Some(delta) => current
                    .saturating_add_signed(delta)
                    .min(rows.len().saturating_sub(1)),
                None => return,
            },
        };
        // A heading is stepped over, in the direction of the step.
        let up = target < current;
        let at = match up {
            true => (0..=target).rev().find(|row| rows.is_actionable(*row)),
            false => (target..rows.len()).find(|row| rows.is_actionable(*row)),
        };
        let Some(at) = at.filter(|at| *at != current) else {
            return;
        };
        self.branches.cursor = at;
        // The heading of the first row belongs to it.
        let heading = at > 0 && !rows.is_actionable(at - 1);
        let key = rows.key(if up && heading { at - 1 } else { at }, self);
        tx.scroll_into_view_in(crate::focus_ui::NAV_SCROLL_KEY, key);
        self.list_row_under_cursor();
        self.request_branch_counts();
    }

    /// Lists the commits of the row the cursor is on.
    fn list_row_under_cursor(&mut self) {
        let of = self
            .branch_selected()
            .and_then(|row| self.history_of_row(&row));
        if let Some(of) = of {
            self.show_history_of(of);
        }
    }

    /// Puts the cursor on the row whose key is `key`, else on the nearest actionable row.
    fn place_branch_cursor(&mut self, key: Option<String>) {
        let rows = self.branch_rows();
        self.branches.cursor = key
            .and_then(|key| rows.position_of(&key, self))
            .or_else(|| rows.nearest_actionable(self.branches.cursor))
            .unwrap_or(0);
    }

    /// `o`: shows the row as a piece of open work. A branch or tag is one as a comparison with
    /// the review's base, read from Git with nothing checked out.
    pub fn branch_open(&mut self) {
        match self.branch_selected() {
            Some(BranchRow::Item) => self.show_tab(WindowTab::Changes, None),
            Some(BranchRow::Worktree(index)) => {
                let worktree = self.worktrees.get(index).cloned();
                match worktree {
                    Some(worktree) if worktree.is_switchable() => {
                        if let Some(path) = worktree.path.clone() {
                            self.open_worktree_repository(path);
                        }
                    }
                    Some(worktree) if worktree.is_current => {
                        self.status_message = Some(format!(
                            "This is the worktree already open ({}).",
                            worktree.name
                        ));
                    }
                    Some(worktree) if worktree.is_prunable => {
                        self.status_message = Some(format!(
                            "{} is gone or its registration points nowhere: Git would prune it, \
                             so it cannot be opened.",
                            worktree.name
                        ));
                    }
                    Some(worktree) => {
                        self.status_message =
                            Some(format!("{} has no working tree to open.", worktree.name));
                    }
                    None => {}
                }
            }
            Some(BranchRow::PullRequest(_) | BranchRow::Ref(_)) => self.branch_compare(),
            _ => {}
        }
    }

    /// `b`: reads the files of the row's commit in Code, with nothing checked out.
    pub fn branch_browse(&mut self) {
        let row = self.branch_selected();
        let refs = &self.branches.refs;
        let browse = match &row {
            Some(BranchRow::Item) => {
                self.show_tab(WindowTab::Code, None);
                return;
            }
            Some(BranchRow::Worktree(at)) => self.worktrees.get(*at).and_then(|worktree| {
                let oid = worktree.head_oid.clone()?;
                Some(BrowseRef::new(oid, worktree.head_label()))
            }),
            Some(BranchRow::PullRequest(at)) => refs
                .pull_requests
                .get(*at)
                .map(|pr| BrowseRef::new(pr.head_oid.clone(), format!("#{}", pr.key.number()))),
            Some(BranchRow::Ref(at)) => refs.rows.get(*at).and_then(BrowseRef::of_entry),
            _ => return,
        };
        match browse {
            Some(browse) => self.request_browse(browse),
            None => {
                self.status_message = Some("This row has no commit to browse yet.".to_string());
            }
        }
    }

    /// `c`: compare the selected row with the review's base, in Review View.
    pub fn branch_compare(&mut self) {
        let base = self.review_base();
        match self.branch_selected() {
            Some(BranchRow::Item) => {
                self.status_message =
                    Some("This is the review that is open: Changes (2) shows it.".to_string());
            }
            Some(BranchRow::PullRequest(index)) => {
                let request = self.branches.refs.pull_requests.get(index);
                if let Some(target) = request.map(|pr| pr.key.target()) {
                    let name = target.label();
                    self.compare_in_review(target, format!("{name}, as it was fetched."));
                }
            }
            Some(BranchRow::Worktree(index)) => {
                let target = self
                    .worktrees
                    .get(index)
                    .filter(|worktree| worktree.is_comparable())
                    .and_then(|worktree| {
                        refs::comparison_target(&base, worktree)
                            .map(|target| (worktree.clone(), target))
                    });
                match target {
                    Some((worktree, target)) => {
                        self.compare_in_review(
                            target,
                            format!("Comparing {} with {}.", worktree.head_label(), base),
                        );
                    }
                    None => {
                        self.status_message = Some(
                            "Only another worktree's branch or commit can be compared.".to_string(),
                        );
                    }
                }
            }
            Some(BranchRow::Ref(index)) => {
                let target = self.branches.refs.rows.get(index).and_then(|entry| {
                    entry
                        .compare_target(&base)
                        .map(|target| (entry.short_name.clone(), target))
                });
                match target {
                    Some((name, target)) => {
                        self.compare_in_review(target, format!("Comparing {name} with {base}."));
                    }
                    None => {
                        self.status_message =
                            Some("This branch has no commit to compare yet.".to_string());
                    }
                }
            }
            _ => {}
        }
    }

    /// `v` or `Enter`: the keyboard goes to the commits of the row, which show beside it.
    pub fn branch_view_commits(&mut self) {
        self.list_row_under_cursor();
        self.keyboard_to(FocusPane::Diff);
    }

    /// A press on the row of `of`: its commits show.
    pub fn branch_row_pressed(&mut self, of: HistoryOf) {
        if let Some(at) = self.branch_row_of(&of) {
            self.branches.cursor = at;
            self.list_row_under_cursor();
        }
    }

    /// The filter field has the keyboard.
    pub fn focus_branch_filter(&mut self, tx: &mut Tx) {
        tx.focus_when_shown(BRANCH_FILTER_KEY, false);
    }

    /// Keeps the rows in step with the filter's field.
    pub fn sync_branch_filter(&mut self) {
        let text = self.branches.filter.text.clone();
        if text == self.branches.filter_applied {
            return;
        }
        let key = self
            .branch_selected()
            .and_then(|row| self.branch_row_key(&row));
        self.branches.filter_applied = text;
        self.branch_rows_changed();
        self.place_branch_cursor(key);
        self.request_branch_counts();
    }

    /// `Enter` or `Esc` in the filter: the list has the keyboard, and the commits are those of
    /// the row its cursor is on.
    pub fn apply_branch_filter(&mut self, tx: &mut Tx) {
        self.sync_branch_filter();
        self.list_row_under_cursor();
        tx.focus_when_shown(crate::focus_ui::NAV_PANE_KEY, false);
    }

    fn branch_row_key(&self, row: &BranchRow) -> Option<String> {
        match row {
            BranchRow::Item => Some("branch-item".to_string()),
            BranchRow::PullRequest(index) => {
                let request = self.branches.refs.pull_requests.get(*index);
                request.map(|pr| format!("branch-pr-{}", pr.key.head_ref()))
            }
            BranchRow::Worktree(index) => self
                .worktrees
                .get(*index)
                .map(|worktree| format!("branch-worktree-{}", worktree.key())),
            BranchRow::Ref(index) => self
                .branches
                .refs
                .rows
                .get(*index)
                .map(|entry| format!("branch-ref-{}", entry.full_name)),
            _ => None,
        }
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
            // From a file of Code the reader goes on in it, from History in the files.
            let from_code = self.tab() == WindowTab::Code;
            self.leave_history();
            self.main_view_mode = crate::MainViewMode::Source;
            if !from_code {
                self.keyboard_to(FocusPane::Files);
            }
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

/// Keys of the filter field: `Enter` applies it, `Esc` applies it and goes back to the list.
pub fn filter_key_preview(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.branches_shown() {
        return false;
    }
    match e.key {
        Key::Enter | Key::Escape => {
            s.apply_branch_filter(tx);
            true
        }
        _ => false,
    }
}

pub(crate) fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The list on the left of History: the filter, and the rows in view.
pub fn render_navigator(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let filter = TextInput::new(&s.branches.filter)
        .label("Branch filter")
        .placeholder("Filter branches and tags")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.branches.filter)
        .on_change(|st: &mut AppState, _: &mut Tx| st.sync_branch_filter())
        .on_submit(|st: &mut AppState, tx: &mut Tx| st.apply_branch_filter(tx))
        .on_key(|st: &mut AppState, e: &rune::KeyEvent, tx: &mut Tx| {
            if e.key == rune::Key::Escape {
                st.apply_branch_filter(tx);
                return true;
            }
            false
        })
        .build(kit);
    let note = |said: String, color: rune::Color| {
        text(said)
            .wrap()
            .w_full()
            .font(theme.small(kit))
            .color(color)
    };
    let branches = &s.branches;
    let notes = [
        branches
            .loading
            .then(|| note("Reading branches…".to_string(), theme.muted)),
        branches.error.clone().map(|error| note(error, theme.warn)),
        (branches.counts_error.as_ref())
            .map(|error| note(format!("Ahead and behind: {error}"), theme.warn)),
    ];
    let header = col()
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            col()
                .key(BRANCH_FILTER_KEY)
                .w_full()
                .on_key_preview(filter_key_preview)
                .child(filter),
        )
        .children(notes.into_iter().flatten());

    let rows = s.branch_rows();
    let estimate = theme.fonts.small.line_height * 2.0 + 18.0;
    let len = rows.len();
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let keys = rows.clone();
    let list = col()
        .key(BRANCH_LIST_KEY)
        .w_full()
        .padding(6.0)
        .gap(2.0)
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            len,
            estimate,
            move |st: &AppState, index| Cow::Owned(keys.key(index, st)),
            move |st: &AppState, index| branch_row_el(st, &rows, index, &row_theme, &row_kit),
        )
        .virtual_rows_version(s.list_version(s.branches.version))
        .no_scroll_anchor()
        .on_visible_rows(|st: &mut AppState, in_view| {
            st.branches.list_in_view = in_view;
            st.request_branch_counts();
            false
        });

    let pane = col()
        .key(crate::focus_ui::NAV_PANE_KEY)
        .w(s.list_width())
        .h_full()
        .fill(theme.panel)
        .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
        .child(header)
        .child(
            kit.scroll_bar(
                col()
                    .key(crate::focus_ui::NAV_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(Default::default())
                    .child(list),
            ),
        );
    crate::focus_ui::pane_region(
        pane,
        FocusPane::Files,
        "Worktrees, branches and tags",
        s,
        theme,
    )
}

fn branch_row_el(s: &AppState, rows: &BranchRows, index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(row_content) = rows.get(index) else {
        return el();
    };
    let refs = &s.branches.refs;
    let base = match row_content {
        BranchRow::Section(label) => {
            return text(label.clone())
                .w_full()
                .px(6.0)
                .pt(10.0)
                .pb(3.0)
                .font(theme.section_heading(kit))
                .color(theme.muted);
        }
        BranchRow::Note(note) => {
            return text(note.clone())
                .wrap()
                .w_full()
                .px(6.0)
                .py(4.0)
                .font(theme.small(kit))
                .color(theme.muted);
        }
        BranchRow::Item => Some(item_row(s, theme, kit)),
        BranchRow::Worktree(at) => {
            (s.worktrees.get(*at)).map(|worktree| worktree_row(s, worktree, theme, kit))
        }
        BranchRow::PullRequest(at) => {
            (refs.pull_requests.get(*at)).map(|pr| pull_request_row(s, pr, theme, kit))
        }
        BranchRow::Ref(at) => refs
            .rows
            .get(*at)
            .map(|entry| ref_row(s, entry, theme, kit)),
    };
    let (Some(base), Some(of)) = (base, s.history_of_row(row_content)) else {
        return el();
    };
    let under_cursor = index == s.branches.cursor;
    let listed = s.history.of == of && !s.history.all_branches;
    let (pressed, opened, clicked) = (of.clone(), of.clone(), of);
    let base = base
        .w_full()
        .px(6.0)
        .py(4.0)
        .radius(5.0)
        .role("button")
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.branch_row_pressed(pressed.clone()))
        .on_double_press(move |st: &mut AppState| {
            st.branch_row_pressed(opened.clone());
            st.branch_open();
        })
        .on_secondary_press(move |st: &mut AppState, at: PointerPress, tx: &mut Tx| {
            st.branch_row_pressed(clicked.clone());
            crate::history_page::ref_menu(st, at, tx);
        });
    let base = if listed {
        base.fill(theme.selected_bg)
    } else {
        base
    };
    if under_cursor && s.focused_pane() == FocusPane::Files {
        base.border(1.0, theme.border_focus)
    } else {
        base
    }
}

/// The review that is open, at the top of the list.
fn item_row(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let title = s.workspace.as_ref().map(|ws| {
        let request = s.external.pull_request.as_ref();
        glintdiff_core::pull_request::review_title(&ws.context, request).to_string()
    });
    two_lines(
        text(s.history_item_label())
            .font(theme.small(kit))
            .color(theme.ink),
        None,
        crate::links_ui::linked_text(s, &title.unwrap_or_default(), theme),
        theme,
        kit,
    )
}

/// A row of two lines: what it is with a word at the right end, and what is known about it.
fn two_lines(name: El, end: Option<El>, detail: El, theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(1.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(name.truncate().grow(1.0).min_w(0.0))
                .children(end),
        )
        .child(
            detail
                .font(theme.small(kit))
                .color(theme.muted)
                .w_full()
                .min_w(0.0)
                .truncate(),
        )
}

/// A fetched pull request: its number and title, its branch and how far it is ahead.
fn pull_request_row(s: &AppState, pr: &FetchedPullRequest, theme: &GuiTheme, kit: &Kit) -> El {
    let mut detail = Vec::new();
    // The number alone says which one it is while there is one remote.
    let remotes = &s.branches.refs.pull_requests;
    if remotes
        .iter()
        .any(|other| other.key.remote() != pr.key.remote())
    {
        detail.push(pr.key.remote().to_string());
    }
    detail.extend(count_words(pr.ahead.as_ref(), pr.counts_unavailable, true));
    if let Some(time) = pr.tip_time {
        detail.push(refs::age_text(s.branches.now - time));
    }
    two_lines(
        crate::links_ui::linked_text(s, &pr.title, theme)
            .font(theme.small(kit))
            .color(theme.ink),
        Some(
            text(format!("#{}", pr.key.number()))
                .font(theme.mono_small(kit))
                .color(theme.muted),
        ),
        text(detail.join(" · ")),
        theme,
        kit,
    )
}

/// How far a branch is from the default branch, in the words of the core.
fn count_words(count: Option<&AheadBehind>, unavailable: bool, is_branch: bool) -> Option<String> {
    match count {
        Some(count) => Some(count.label_compact()),
        None if unavailable => Some("n/a".to_string()),
        None => is_branch.then(|| "…".to_string()),
    }
}

fn worktree_row(s: &AppState, worktree: &WorktreeInfo, theme: &GuiTheme, kit: &Kit) -> El {
    let mut detail = vec![worktree.head_label()];
    let marks = crate::worktree_ui::worktree_details(worktree);
    detail.extend(marks);
    two_lines(
        crate::links_ui::linked_text(s, &worktree.name, theme)
            .font(theme.small(kit))
            .color(if worktree.is_prunable {
                theme.muted
            } else {
                theme.ink
            }),
        None,
        crate::links_ui::linked_text(s, &detail.join(" · "), theme),
        theme,
        kit,
    )
}

fn ref_row(s: &AppState, entry: &RefEntry, theme: &GuiTheme, kit: &Kit) -> El {
    let mut meta = Vec::new();
    if entry.is_head {
        meta.push("checked out".to_string());
    }
    if let Some(age) = entry.age_label(s.branches.now) {
        meta.push(age);
    }
    if entry.stale {
        meta.push("stale".to_string());
    }
    let is_branch = entry.is_branch() && entry.tip_oid.is_some();
    let count = count_words(entry.ahead.as_ref(), entry.counts_unavailable, is_branch);
    let mut detail = Vec::new();
    if entry.is_tag()
        && let Some(target) = entry.target_label()
    {
        detail.push(format!("→ {target}"));
    }
    let subject = if entry.is_tag() {
        entry.annotation.as_deref().unwrap_or(&entry.tip_subject)
    } else {
        &entry.tip_subject
    };
    if !subject.is_empty() {
        detail.push(cut(subject, 72));
    }
    if let Some(tagger) = entry.tagger.as_ref().filter(|_| entry.is_tag()) {
        detail.push(cut(tagger, 24));
    }
    meta.extend(detail);
    // The heading says which remote it is on.
    let name = match entry.kind {
        glintdiff_core::refs::RefKind::RemoteBranch => entry
            .short_name
            .split_once('/')
            .map_or(entry.short_name.as_str(), |(_, name)| name),
        _ => &entry.short_name,
    };
    two_lines(
        crate::links_ui::linked_text(s, name, theme)
            .font(theme.small(kit))
            .color(theme.ink),
        count.map(|count| text(count).font(theme.mono_small(kit)).color(theme.muted)),
        crate::links_ui::linked_text(s, &meta.join(" · "), theme),
        theme,
        kit,
    )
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
