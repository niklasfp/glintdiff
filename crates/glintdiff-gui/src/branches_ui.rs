//! Repo View's `Branches` navigator in the desktop app: the worktrees of the repository, its
//! local and remote branches, and its tags, with their filter, section headings and lazily
//! counted ahead/behind.
//!
//! The rows, their words and their order come from `glintdiff_core::refs`. The row model is
//! [`crate::rows::BranchRows`], built by index and kept by [`crate::rows::RowCache`]; this
//! module decides only what the window draws and which worker request a key makes.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use glintdiff_core::git::DiffTarget;
use glintdiff_core::history::{CommitLog, CommitScope};
use glintdiff_core::refs::{
    self, AHEAD_BEHIND_BATCH, AheadBehind, AheadBehindTip, BrowseRef, RefEntry, RefList,
    WorktreeInfo,
};
use rune::{Cursor, El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::focus_ui::Move;
use crate::rows::{BranchRow, BranchRows};
use crate::theme::GuiTheme;
use crate::{AppState, FocusPane, WorkspaceView};

/// What a press on a Branches row acts on, kept by identity so a row that moved under a
/// stale frame never activates another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchTarget {
    Worktree(String),
    Ref(String),
}

/// The key of the Branches navigator's filter field.
pub const BRANCH_FILTER_KEY: &str = "branch-filter";
/// The key of the Branches navigator's list.
pub const BRANCH_LIST_KEY: &str = "branch-list";

/// What the `Branches` navigator holds: the listing, the filter, the cursor and the counts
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
    /// Whether the `Branches` navigator is the one shown.
    pub fn branches_shown(&self) -> bool {
        self.view() == WorkspaceView::Repo
            && self.history.sub_view == glintdiff_core::history::HistorySubView::Branches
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
            if let Some(crate::rows::BranchRow::Ref(at)) = rows.get(index) {
                self.collect_branch_tip(*at, &mut keys);
            }
        }
        for index in 0..rows.len() {
            if let Some(crate::rows::BranchRow::Ref(at)) = rows.get(index) {
                self.collect_branch_tip(*at, &mut keys);
            }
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

    fn collect_branch_tip(&self, index: usize, keys: &mut Vec<AheadBehindTip>) {
        let Some(entry) = self.branches.refs.rows.get(index) else {
            return;
        };
        if entry.ahead.is_some() || entry.counts_unavailable {
            return;
        }
        let Some(tip) = AheadBehindTip::of(entry) else {
            return;
        };
        if !keys.iter().any(|known| known.key == tip.key) {
            keys.push(tip);
        }
    }

    /// Moves the Branches cursor, keeping the row in view.
    pub fn branch_move(&mut self, step: Move, tx: &mut Tx) {
        let rows = self.branch_rows();
        if rows.is_empty() {
            return;
        }
        let current = self.branches.cursor.min(rows.len().saturating_sub(1));
        let page = self.branches.list_in_view.len().max(1);
        let target = match step {
            Move::Down => (current + 1).min(rows.len() - 1),
            Move::Up => current.saturating_sub(1),
            Move::Top => 0,
            Move::Bottom => rows.len() - 1,
            Move::HalfPageDown | Move::PageDown => (current + page).min(rows.len() - 1),
            Move::HalfPageUp | Move::PageUp => current.saturating_sub(page),
            Move::Activate => {
                self.branch_activate();
                return;
            }
            Move::Left | Move::Right => return,
        };
        let Some(at) = rows.nearest_actionable(target) else {
            return;
        };
        self.branches.cursor = at;
        let key = rows.key(at, self);
        tx.scroll_into_view_in(crate::focus_ui::NAV_SCROLL_KEY, key);
        self.request_branch_counts();
    }

    /// Puts the cursor on the row whose key is `key`, else on the nearest actionable row.
    fn place_branch_cursor(&mut self, key: Option<String>) {
        let rows = self.branch_rows();
        self.branches.cursor = key
            .and_then(|key| rows.position_of(&key, self))
            .or_else(|| rows.nearest_actionable(self.branches.cursor))
            .unwrap_or(0);
    }

    /// `Enter` on a row: browse a ref, or switch to a worktree.
    pub fn branch_activate(&mut self) {
        match self.branch_selected() {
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
            Some(BranchRow::Ref(index)) => {
                let browse = self
                    .branches
                    .refs
                    .rows
                    .get(index)
                    .and_then(BrowseRef::of_entry);
                match browse {
                    Some(browse) => {
                        let label = browse.label.clone();
                        self.set_browse_ref(Some(browse));
                        self.status_message = Some(format!("Browsing {label} · read-only."));
                    }
                    None => {
                        self.status_message =
                            Some("This branch has no commit to browse yet.".to_string());
                    }
                }
            }
            _ => {}
        }
    }

    /// `c`: compare the selected row with the review's base, in Review View.
    pub fn branch_compare(&mut self) {
        let base = self.review_base();
        match self.branch_selected() {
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

    /// `v`: show the commits of the selected row in the `Commits` sub-view.
    pub fn branch_view_commits(&mut self) {
        let scope = match self.branch_selected() {
            Some(BranchRow::Ref(index)) => self
                .branches
                .refs
                .rows
                .get(index)
                .map(|entry| CommitScope::Ref(entry.full_name.clone())),
            Some(BranchRow::Worktree(index)) => self.worktrees.get(index).and_then(|worktree| {
                worktree
                    .head_branch
                    .as_ref()
                    .map(|branch| CommitScope::Ref(format!("refs/heads/{branch}")))
                    .or_else(|| worktree.head_oid.clone().map(CommitScope::Ref))
            }),
            _ => None,
        };
        let Some(scope) = scope else {
            self.status_message =
                Some("This row has no commit whose history can be shown.".to_string());
            return;
        };
        self.history.sub_view = glintdiff_core::history::HistorySubView::Commits;
        self.history.file = None;
        self.history.log = CommitLog::new(scope);
        self.history.cursor = 0;
        self.history.version += 1;
        self.history.inspector = None;
        self.history.inspector_seq += 1;
        self.nav_scope = crate::NavScope::AllFiles;
        self.focus = FocusPane::Files;
        self.reload_commit_log();
    }

    /// A press on a row: the cursor goes there, and a press on an actionable row acts.
    pub fn branch_row_pressed(&mut self, target: BranchTarget) {
        let rows = self.branch_rows();
        let position = (0..rows.len()).find(|index| match (rows.get(*index), &target) {
            (Some(crate::rows::BranchRow::Worktree(at)), BranchTarget::Worktree(key)) => self
                .worktrees
                .get(*at)
                .is_some_and(|worktree| worktree.key() == *key),
            (Some(crate::rows::BranchRow::Ref(at)), BranchTarget::Ref(full_name)) => self
                .branches
                .refs
                .rows
                .get(*at)
                .is_some_and(|entry| entry.full_name == *full_name),
            _ => false,
        });
        let Some(position) = position else {
            return;
        };
        self.branches.cursor = position;
        self.branch_activate();
    }

    /// The filter field has the keyboard.
    pub fn focus_branch_filter(&mut self, tx: &mut Tx) {
        tx.focus_when_shown(BRANCH_FILTER_KEY, false);
    }

    /// Applies the filter typed into the field and goes back to the list.
    pub fn apply_branch_filter(&mut self, tx: &mut Tx) {
        let text = self.branches.filter.text.clone();
        if text == self.branches.filter_applied {
            tx.focus_when_shown(crate::focus_ui::NAV_PANE_KEY, false);
            return;
        }
        let key = self
            .branch_selected()
            .and_then(|row| self.branch_row_key(&row));
        self.branches.filter_applied = text;
        self.branch_rows_changed();
        self.place_branch_cursor(key);
        tx.focus_when_shown(crate::focus_ui::NAV_PANE_KEY, false);
        self.request_branch_counts();
    }

    fn branch_row_key(&self, row: &BranchRow) -> Option<String> {
        match row {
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
        let keep = self.selected_path.clone();
        let browsing = browse.is_some();
        self.views.memory_mut().browse_ref = browse;
        self.source_view = None;
        self.source_highlights.clear();
        self.source_rev = None;
        self.source_identifiers.clear();
        self.source_gutter = None;
        self.blame.ready();
        // Whatever was asked of the tree that is being left is dropped: its answer would be
        // another target's file, definition or dossier.
        self.forget_load();
        self.file_dossier.seq += 1;
        self.file_dossier.dossier = None;
        self.file_info.clear();
        self.repo_files.clear();
        // The classified listing belongs to the tree the app just left, and the filters are
        // applied to it: a stale one would show the working tree's files while browsing.
        self.repo_file_info.clear();
        self.repo_files_loaded = false;
        self.pending_repo_handoff = keep.map(|path| (path, 1));
        if browsing {
            self.history.sub_view = glintdiff_core::history::HistorySubView::Files;
            self.main_view_mode = crate::MainViewMode::Source;
            self.focus = FocusPane::Files;
            self.nav_scope = crate::NavScope::AllFiles;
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
        self.source_view = None;
        self.source_highlights.clear();
        self.source_rev = None;
        self.source_identifiers.clear();
        self.source_gutter = None;
        self.file_info.clear();
        self.repo_files.clear();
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

    /// Switches to the comparison in Review View once the worker has resolved it.
    fn compare_in_review(&mut self, target: DiffTarget, notice: String) {
        // Through the same question the worktree comparison asks: a draft is never lost to a
        // comparison.
        self.request_target_switch_in_view(target, WorkspaceView::Review);
        self.status_message = Some(notice);
    }
}

/// The keys of the Branches navigator that are neither movement nor text: `f`, `c` and `v`.
pub fn branch_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.branches_shown() || s.focused_pane() != FocusPane::Files {
        return false;
    }
    // `Esc` is the one step back from Browse-at-Ref the banner promises.
    if e.key == Key::Escape && s.is_read_only_browse() {
        s.return_to_working_tree();
        return true;
    }
    // Plain keys only: `⌘F` finds, `⌘C` copies, and `Alt-r` / `Alt-c` belong to the search
    // dialogs.
    if e.mods.cmd || e.mods.ctrl || e.mods.alt {
        return false;
    }
    let Key::Text(t) = &e.key else {
        return false;
    };
    match t.as_str() {
        "f" => {
            s.focus_branch_filter(tx);
            true
        }
        "c" => {
            s.branch_compare();
            true
        }
        "v" => {
            s.branch_view_commits();
            true
        }
        _ => false,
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

fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The `Branches` navigator: the sub-view pills, a filter field and the sections in view.
pub fn render_navigator(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let pill = |id: &'static str, label: String, active: bool| {
        let mut el = text(label)
            .key(id)
            .px(7.0)
            .py(2.0)
            .radius(4.0)
            .font(theme.small(kit));
        if active {
            el = el.fill(theme.selected_bg);
        }
        el.color(if active { theme.accent } else { theme.muted })
    };
    let subview = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .child(
            pill(
                "hist-files",
                "Files".to_string(),
                s.history.sub_view == glintdiff_core::history::HistorySubView::Files,
            )
            .on_press(|st: &mut AppState| {
                if st.history.sub_view != glintdiff_core::history::HistorySubView::Files {
                    st.select_history_subview(glintdiff_core::history::HistorySubView::Files);
                }
            }),
        )
        .child(
            pill(
                "hist-commits",
                "Commits".to_string(),
                s.history.sub_view == glintdiff_core::history::HistorySubView::Commits,
            )
            .on_press(|st: &mut AppState| {
                if st.history.sub_view != glintdiff_core::history::HistorySubView::Commits {
                    st.select_history_subview(glintdiff_core::history::HistorySubView::Commits);
                }
            }),
        )
        .child(
            pill(
                "hist-branches",
                "Branches".to_string(),
                s.history.sub_view == glintdiff_core::history::HistorySubView::Branches,
            )
            .on_press(|st: &mut AppState| {
                if st.history.sub_view != glintdiff_core::history::HistorySubView::Branches {
                    st.select_history_subview(glintdiff_core::history::HistorySubView::Branches);
                }
            }),
        )
        .child(el().grow(1.0));

    let base = s.branches.base.as_deref().unwrap_or("default branch");
    let scope_text = match &s.branches.counts_error {
        Some(error) => format!("ahead/behind: {error}"),
        None => format!("ahead/behind vs {base}"),
    };
    let scope = text(scope_text)
        .w_full()
        .font(theme.mono_small(kit))
        .color(theme.muted);

    let filter = TextInput::new(&s.branches.filter)
        .label("Branch filter")
        .placeholder("Filter branches, remotes or tags…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.branches.filter)
        .on_change(|_: &mut AppState, _: &mut Tx| {})
        .on_submit(|st: &mut AppState, tx: &mut Tx| st.apply_branch_filter(tx))
        .on_key(|st: &mut AppState, e: &rune::KeyEvent, tx: &mut Tx| {
            if e.key == rune::Key::Escape {
                st.apply_branch_filter(tx);
                return true;
            }
            false
        })
        .build(kit);

    let actions = row()
        .w_full()
        .gap(6.0)
        .child(
            pill("branch-browse", "Browse".to_string(), false)
                .on_press(|st: &mut AppState| st.branch_activate()),
        )
        .child(
            pill("branch-compare", "Compare".to_string(), false)
                .on_press(|st: &mut AppState| st.branch_compare()),
        )
        .child(
            pill("branch-commits", "Commits".to_string(), false)
                .on_press(|st: &mut AppState| st.branch_view_commits()),
        );

    let header = col()
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(subview)
        .child(scope)
        .child(actions)
        .child(col().key(BRANCH_FILTER_KEY).w_full().child(filter));

    let rows = s.branch_rows();
    let list = if rows.is_empty() {
        col().w_full().padding(8.0).child(
            text(if s.branches.loading {
                "Loading branches...".to_string()
            } else if let Some(error) = &s.branches.error {
                error.clone()
            } else {
                "No branches or tags.".to_string()
            })
            .font(theme.small(kit))
            .color(theme.muted),
        )
    } else {
        let estimate = theme.fonts.small.line_height * 2.0 + 18.0;
        let len = rows.len();
        let cursor = s.branches.cursor;
        let (theme, kit) = (theme.clone(), kit.clone());
        let keys = rows.clone();
        col()
            .key(BRANCH_LIST_KEY)
            .w_full()
            .padding(6.0)
            .gap(2.0)
            .growth(crate::views::rows_land_at_once())
            .virtual_rows(
                len,
                estimate,
                move |st: &AppState, index| Cow::Owned(keys.key(index, st)),
                move |st: &AppState, index| branch_row_el(st, &rows, index, cursor, &theme, &kit),
            )
            .virtual_rows_version(s.branches.version)
            .no_scroll_anchor()
            .on_visible_rows(|st: &mut AppState, in_view| {
                st.branches.list_in_view = in_view;
                st.request_branch_counts();
                false
            })
    };

    let pane = col()
        .key(crate::focus_ui::NAV_PANE_KEY)
        .w(s.nav_width)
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
    let pane = pane.on_key_preview(|st: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
        filter_key_preview(st, e, tx)
    });
    crate::focus_ui::pane_region(pane, FocusPane::Files, "Branch list", s, theme)
}

fn branch_row_el(
    s: &AppState,
    rows: &BranchRows,
    index: usize,
    cursor: usize,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let Some(row_content) = rows.get(index) else {
        return el();
    };
    let selected = index == cursor && rows.is_actionable(index);
    let base = match row_content {
        BranchRow::Section(label) => {
            return text(format!("▾ {label}"))
                .w_full()
                .px(6.0)
                .py(4.0)
                .font(theme.section_heading(kit))
                .color(theme.ink_secondary);
        }
        BranchRow::Note(note) => {
            return text(note.clone())
                .w_full()
                .px(6.0)
                .py(4.0)
                .font(theme.small(kit))
                .color(theme.muted);
        }
        BranchRow::Worktree(at) => {
            let Some(worktree) = s.worktrees.get(*at) else {
                return el();
            };
            worktree_row(s, worktree, index, theme, kit)
        }
        BranchRow::Ref(at) => {
            let Some(entry) = s.branches.refs.rows.get(*at) else {
                return el();
            };
            ref_row(s, entry, index, theme, kit)
        }
    };
    let target = match row_content {
        BranchRow::Worktree(at) => s
            .worktrees
            .get(*at)
            .map(|worktree| BranchTarget::Worktree(worktree.key())),
        BranchRow::Ref(at) => s
            .branches
            .refs
            .rows
            .get(*at)
            .map(|entry| BranchTarget::Ref(entry.full_name.clone())),
        _ => None,
    };
    let Some(target) = target else {
        return base;
    };
    let base = base
        .w_full()
        .px(6.0)
        .py(4.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.branch_row_pressed(target.clone()));
    if selected {
        base.fill(theme.selected_bg).border(1.0, theme.border_focus)
    } else {
        base
    }
}

fn worktree_row(
    s: &AppState,
    worktree: &WorktreeInfo,
    _index: usize,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let marker = if worktree.is_current { "●" } else { " " };
    let mut marks = Vec::new();
    if worktree.is_current {
        marks.push("current".to_string());
    }
    if worktree.is_locked {
        marks.push("locked".to_string());
    }
    if worktree.is_prunable {
        marks.push("prunable".to_string());
    }
    let marks = marks.join(" · ");
    let title = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            text(marker.to_string())
                .font(theme.small(kit))
                .color(if worktree.is_current {
                    theme.accent
                } else {
                    theme.muted
                }),
        )
        .child(
            crate::links_ui::linked_text(s, &worktree.name, theme)
                .font(theme.mono_small(kit))
                .color(theme.ink),
        )
        .child(el().grow(1.0))
        .child(
            crate::links_ui::linked_text(s, &worktree.head_label(), theme)
                .font(theme.mono_small(kit))
                .color(theme.muted)
                .min_w(0.0)
                .truncate(),
        );
    let mut body = col().w_full().min_w(0.0).gap(1.0).child(title);
    if !marks.is_empty() {
        body = body.child(
            text(marks)
                .pl(14.0)
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }
    body
}

fn ref_row(s: &AppState, entry: &RefEntry, _index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let marker = if entry.is_head { "●" } else { " " };
    let mut meta = Vec::new();
    if let Some(age) = entry.age_label(s.branches.now) {
        meta.push(age);
    }
    if entry.stale {
        meta.push("stale".to_string());
    }
    match entry.ahead {
        Some(count) => meta.push(count.label_compact()),
        None if entry.counts_unavailable => meta.push("n/a".to_string()),
        None if entry.is_branch() && entry.tip_oid.is_some() => meta.push("…".to_string()),
        None => {}
    }
    if entry.is_tag()
        && let Some(target) = entry.target_label()
    {
        meta.push(format!("→ {target}"));
    }
    let title = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            text(marker.to_string())
                .font(theme.small(kit))
                .color(if entry.is_head {
                    theme.accent
                } else {
                    theme.muted
                }),
        )
        .child(
            crate::links_ui::linked_text(s, &entry.short_name, theme)
                .font(theme.mono_small(kit))
                .color(theme.ink),
        )
        .child(el().grow(1.0))
        .child(
            text(meta.join(" · "))
                .font(theme.mono_small(kit))
                .color(theme.muted)
                .min_w(0.0)
                .truncate(),
        );
    let subject = if entry.is_tag() {
        entry.annotation.as_deref().unwrap_or(&entry.tip_subject)
    } else {
        &entry.tip_subject
    };
    let mut subject = cut(subject, 72);
    if entry.is_tag()
        && let Some(tagger) = &entry.tagger
    {
        subject.push_str(" · ");
        subject.push_str(&cut(tagger, 24));
    }
    let mut body = col().w_full().min_w(0.0).gap(1.0).child(title);
    if !subject.is_empty() {
        body = body.child(
            crate::links_ui::linked_text(s, &subject, theme)
                .pl(14.0)
                .font(theme.small(kit))
                .color(theme.muted)
                .min_w(0.0)
                .truncate(),
        );
    }
    body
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
