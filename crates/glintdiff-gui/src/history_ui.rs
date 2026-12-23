//! What the History tab holds: the commits of what is chosen on its left, the open commit, and
//! what is asked of the worker for both; and the facts about a file that Code shows. The page
//! itself is `history_page.rs`.
//!
//! The rows, their words and their order come from `glintdiff_core::history`. The File Info
//! rows are the core model (`workspace_view::file_info_rows` plus `history::dossier_rows`),
//! rebuilt when the source or the dossier changes and never in a frame. This module decides
//! only what the window draws and which worker request a key makes.

use glintdiff_core::history::{
    CommitDetail, CommitLog, CommitLogEntry, CommitLogQuery, CommitScope, FileDossier, FileHistory,
    HistoryCursor, HistorySubView, short_id,
};
use glintdiff_core::pull_request::PullRequestKey;
use rune::{TextEdit, Tx};

use crate::AppState;
use crate::focus_ui::Move;
use crate::frame_ui::WindowTab;
use crate::open_items::{CommitPlace, HistoryPlace};
use glintdiff_core::focus::FocusPane;

/// The key of the filter field of the commits.
pub const COMMIT_FILTER_KEY: &str = "commit-filter";
/// The viewport the list of commits scrolls in.
pub const COMMITS_SCROLL_KEY: &str = "commits-scroll";
/// The key of the list of commits.
pub const COMMIT_LIST_KEY: &str = "commit-list";
/// The key of the commit inspector's list.
pub const COMMIT_INSPECTOR_KEY: &str = "commit-inspector";
/// The viewport the rows of an open commit scroll in.
pub const COMMIT_SCROLL_KEY: &str = "commit-inspector-scroll";

/// A row of the list of commits: its commit, which finds it again when others were added above
/// it, and its place for when the commit is not listed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ListRow {
    at: usize,
    oid: Option<String>,
}

/// What the History tab holds: the commits that are listed and the one that is open.
pub struct HistoryUi {
    pub sub_view: HistorySubView,
    /// Whose commits are listed.
    pub of: HistoryOf,
    /// The commits of every branch are listed instead (`a`).
    pub all_branches: bool,
    /// The commits that are its own, listed first under a heading of their own; `None` where
    /// there is nothing to tell them from.
    pub own: Option<CommitLog>,
    pub own_seq: u64,
    /// The commits it builds on, or all of them without `own`.
    pub log: CommitLog,
    /// The commit the cursor is on, while the list is read again.
    pub(crate) stay_on: Option<String>,
    /// Something else was chosen while a page was on its way: it is asked for when that is here.
    pub(crate) ask_again: bool,
    /// The cursor went on while a commit was on its way: the one it is on is opened after it.
    pub(crate) follow: bool,
    /// The commit shows in place of the list, in a window with no room for both.
    pub alone: bool,
    /// One file's history, while the current-file toggle is on.
    pub file: Option<FileHistory>,
    pub cursor: usize,
    /// The row the cursor goes to when the first page of a list that is read again is there.
    pub(crate) cursor_again: Option<ListRow>,
    /// The filter typed into the field over the commits.
    pub filter: TextEdit,
    pub log_seq: u64,
    pub file_seq: u64,
    /// How many times a file's history was asked for, here or for the row of commits above a
    /// file on Code: the answers to both are told apart by it.
    pub(crate) file_asked: u64,
    /// The review's head the log was read at: `r` reads it again only when it moved.
    pub log_head: Option<String>,
    /// The head a file's history was read at, for the same reason.
    pub file_head: Option<String>,
    pub inspector: Option<CommitInspector>,
    pub inspector_seq: u64,
    /// The commit that was asked for and is not here yet, and where in it the reader was.
    pub(crate) opening: Option<CommitPlace>,
    /// Changes whenever the rows do, so the virtual list is built again.
    pub version: u64,
    /// The rows of the list and of the inspector that the last frame showed.
    pub list_in_view: std::ops::Range<usize>,
    pub inspector_in_view: std::ops::Range<usize>,
}

impl Default for HistoryUi {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryUi {
    pub fn new() -> Self {
        Self {
            sub_view: HistorySubView::Files,
            of: HistoryOf::Item,
            all_branches: false,
            own: None,
            own_seq: 0,
            log: CommitLog::new(CommitScope::Head),
            stay_on: None,
            ask_again: false,
            follow: false,
            alone: false,
            file: None,
            cursor: 0,
            cursor_again: None,
            filter: TextEdit::default(),
            log_seq: 0,
            file_seq: 0,
            file_asked: 0,
            log_head: None,
            file_head: None,
            inspector: None,
            inspector_seq: 0,
            opening: None,
            version: 0,
            list_in_view: 0..0,
            inspector_in_view: 0..0,
        }
    }

    /// Nothing is read in the main pane: the open commit goes, and so does the answer of one
    /// that is on its way.
    pub(crate) fn close_commit(&mut self) {
        self.inspector = None;
        self.opening = None;
        self.follow = false;
        self.alone = false;
        self.inspector_seq += 1;
    }

    /// Whether the page is on screen, or would be if nothing covered it.
    pub(crate) fn is_open(&self) -> bool {
        self.sub_view != HistorySubView::Files
    }

    /// The page goes from the screen; what it listed stays.
    pub(crate) fn close(&mut self) {
        self.sub_view = HistorySubView::Files;
    }

    pub fn file_only(&self) -> bool {
        self.file.is_some()
    }

    /// How many rows the cursor can be on: commits, and what stands for the ones not read yet.
    pub fn len(&self) -> usize {
        match &self.file {
            Some(history) => {
                history.len() + usize::from(history.can_load_more() || history.truncated)
            }
            None => self.own_len() + Self::rows_of(&self.log),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The rows of a list of commits, with the one for more of them.
    fn rows_of(log: &CommitLog) -> usize {
        log.len() + usize::from(log.can_load_more() || log.truncated)
    }

    fn own_len(&self) -> usize {
        self.own.as_ref().map_or(0, Self::rows_of)
    }

    /// The list row `index` is of and its place there.
    fn place_of(&self, index: usize) -> (&CommitLog, usize) {
        let own = self.own_len();
        match &self.own {
            Some(log) if index < own => (log, index),
            _ => (&self.log, index.saturating_sub(own)),
        }
    }

    /// Whether the commit of row `index` is one of its own.
    pub fn is_own(&self, index: usize) -> bool {
        !self.file_only() && index < self.own_len()
    }

    /// The commit of row `index` of the log.
    pub fn entry(&self, index: usize) -> Option<&CommitLogEntry> {
        let (log, at) = self.place_of(index);
        log.get(at)
    }

    pub fn is_more_row(&self, index: usize) -> bool {
        match &self.file {
            Some(history) => index == history.len() && index < self.len(),
            None => {
                let (log, at) = self.place_of(index);
                at == log.len() && index < self.len()
            }
        }
    }

    /// Whether more commits can be read at row `index`, one that [`Self::is_more_row`].
    pub fn can_load_at(&self, index: usize) -> bool {
        match &self.file {
            Some(history) => history.can_load_more(),
            None => self.place_of(index).0.can_load_more(),
        }
    }

    pub fn selected_oid(&self) -> Option<&str> {
        match &self.file {
            Some(history) => history.get(self.cursor).map(|entry| entry.oid.as_str()),
            None => self.entry(self.cursor).map(|entry| entry.oid.as_str()),
        }
    }

    /// The commit under the cursor, when it is to be opened after the one on its way.
    pub(crate) fn followed(&self) -> Option<CommitPlace> {
        let oid = self.selected_oid().filter(|_| self.follow)?;
        Some(CommitPlace::top_of(oid.to_string()))
    }

    /// The row of the commit `oid`.
    pub fn row_of(&self, oid: &str) -> Option<usize> {
        if let Some(history) = &self.file {
            return history.entries.iter().position(|entry| entry.oid == oid);
        }
        let of = |log: &CommitLog| log.entries.iter().position(|entry| entry.oid == oid);
        let own = self.own.as_ref().and_then(of);
        own.or_else(|| Some(self.own_len() + of(&self.log)?))
    }

    /// The rows that are drawn, headings included.
    pub fn drawn_len(&self) -> usize {
        self.headings().map_or(self.len(), |(_, below)| {
            self.len() + 1 + usize::from(below.is_some())
        })
    }

    /// What is drawn in place `at` of the list.
    pub fn drawn(&self, at: usize) -> HistoryRow {
        match self.headings() {
            None => HistoryRow::Commit(at),
            Some(_) if at == 0 => HistoryRow::OwnHeading,
            Some((_, Some(below))) if at == below + 1 => HistoryRow::BeforeHeading,
            Some((_, Some(below))) if at > below + 1 => HistoryRow::Commit(at - 2),
            Some(_) => HistoryRow::Commit(at - 1),
        }
    }

    /// How many rows are its own, and the row the commits below them start at, when both kinds
    /// are told apart.
    fn headings(&self) -> Option<(usize, Option<usize>)> {
        let own = self.own_len();
        (!self.file_only() && own > 0).then(|| (own, (Self::rows_of(&self.log) > 0).then_some(own)))
    }

    /// Whether a page of what is listed is on its way.
    pub fn is_loading(&self) -> bool {
        match &self.file {
            Some(history) => history.loading,
            None => self.log.loading || self.own.as_ref().is_some_and(|own| own.loading),
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let len = self.len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = (self.cursor as isize + delta).clamp(0, len as isize - 1) as usize;
    }

    /// The row the cursor is on, or goes to once the list is there.
    pub(crate) fn row(&self) -> ListRow {
        self.cursor_again.clone().unwrap_or_else(|| ListRow {
            at: self.cursor,
            oid: self.selected_oid().map(str::to_string),
        })
    }

    /// The cursor goes to `row`, now or when the list has been read.
    pub(crate) fn go_to_row(&mut self, row: ListRow) {
        if self.is_empty() {
            self.cursor_again = Some(row);
            return;
        }
        let place = row.oid.and_then(|oid| self.row_of(&oid));
        self.cursor = place.unwrap_or(row.at).min(self.len() - 1);
        self.cursor_again = None;
        self.stay_on = None;
    }

    /// The first page of the list has been read: the cursor goes where it was asked to be, or
    /// to the first row.
    fn list_was_read(&mut self) {
        self.cursor = 0;
        if let Some(row) = self.cursor_again.take().filter(|_| !self.is_empty()) {
            self.go_to_row(row);
        }
    }

    /// Where `row` is in the list as it is now: at its commit, or at its place when it is none
    /// of a commit.
    fn place_of_row(&self, row: &ListRow) -> Option<usize> {
        match &row.oid {
            Some(oid) => self.row_of(oid),
            None => (row.at < self.len()).then_some(row.at),
        }
    }
}

/// Whose commits History lists: what the cursor of its list on the left is on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HistoryOf {
    /// The review that is open: its pull request, branch or comparison.
    #[default]
    Item,
    /// A worktree, by its key.
    Worktree(String),
    /// A pull request that was fetched here.
    PullRequest(PullRequestKey),
    /// A branch or tag, by its full name.
    Ref(String),
}

/// What is drawn in a place of the list of commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryRow {
    /// Over the commits that are its own.
    OwnHeading,
    /// Over the ones it builds on.
    BeforeHeading,
    /// A commit, or what stands for more of them, by the row the cursor counts.
    Commit(usize),
}

/// The commit inspector's rows, built once from a commit and never in a frame.
pub struct CommitInspector {
    pub detail: CommitDetail,
    pub rows: Vec<InspectorRow>,
    pub cursor: usize,
    /// The row at the top of the pane by its key, and how far the pane is scrolled into it.
    pub(crate) top: Option<(String, f64)>,
    /// Tells the rows of one commit from those of another.
    pub version: u64,
}

#[derive(Clone, Debug)]
pub enum InspectorRow {
    Blank,
    Heading(String),
    Text(String),
    Meta(String),
    /// A trailer: its name and what it says.
    Trailer(String, String),
    File(usize),
    /// A parent commit, which opens in the inspector.
    Parent {
        oid: String,
        short: String,
    },
    Note(String),
}

impl CommitInspector {
    pub fn new(detail: CommitDetail) -> Self {
        let rows = build_rows(&detail);
        Self {
            detail,
            rows,
            cursor: 0,
            top: None,
            version: 0,
        }
    }

    /// Where the reader is in it.
    pub(crate) fn place(&self) -> CommitPlace {
        CommitPlace {
            oid: self.detail.oid.clone(),
            cursor: self.cursor,
            top: self.top.clone(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&InspectorRow> {
        self.rows.get(index)
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let len = self.rows.len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = (self.cursor as isize + delta).clamp(0, len as isize - 1) as usize;
    }
}

/// What the `File Info` tab shows.
#[derive(Default)]
pub struct FileInfoUi {
    pub path: Option<String>,
    /// The revision the dossier's history was read at.
    pub head: Option<String>,
    pub dossier: Option<FileDossier>,
    pub loading: bool,
    pub requested: Option<String>,
    pub seq: u64,
    pub error: Option<String>,
}

/// The rows below the head of the commit, which says its subject, author and date.
fn build_rows(detail: &CommitDetail) -> Vec<InspectorRow> {
    // The cursor starts on a row that is about the commit as a whole.
    let mut rows = vec![InspectorRow::Meta(format!("commit {}", detail.oid))];
    if detail.parents.is_empty() {
        rows.push(InspectorRow::Meta("It is the first commit.".to_string()));
    }
    for parent in &detail.parents {
        rows.push(InspectorRow::Parent {
            oid: parent.clone(),
            short: short_id(parent),
        });
    }
    if !detail.refs.is_empty() {
        let names = detail.refs.iter().map(|reference| reference.name.as_str());
        rows.push(InspectorRow::Meta(names.collect::<Vec<_>>().join("  ")));
    }
    let trailers = detail.trailers.iter();
    let trailers: Vec<_> = trailers
        .map(|t| InspectorRow::Trailer(t.token.clone(), t.value.clone()))
        .collect();
    let body = glintdiff_core::history::message_body(&detail.message);
    if !body.is_empty() {
        rows.push(InspectorRow::Blank);
    }
    rows.extend(body.iter().map(|line| match line.trim().is_empty() {
        true => InspectorRow::Blank,
        false => InspectorRow::Text(line.to_string()),
    }));
    if detail.pull_request.is_some() || !trailers.is_empty() {
        rows.push(InspectorRow::Blank);
    }
    if let Some(pr) = &detail.pull_request {
        rows.push(InspectorRow::Trailer(
            "Reference".to_string(),
            pr.key.clone(),
        ));
    }
    rows.extend(trailers);
    rows.push(InspectorRow::Blank);
    rows.push(InspectorRow::Heading(match detail.files.len() {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }));
    if detail.is_merge() {
        rows.push(InspectorRow::Note(
            "A merge commit, shown against its first parent.".to_string(),
        ));
    }
    if detail.files.is_empty() {
        rows.push(InspectorRow::Meta("No files.".to_string()));
    }
    for index in 0..detail.files.len() {
        rows.push(InspectorRow::File(index));
    }
    if detail.files_truncated {
        rows.push(InspectorRow::Note(
            "More files than this are listed in the commit's diff.".to_string(),
        ));
    }
    rows
}

impl AppState {
    /// Whether the History tab shows.
    pub fn history_is_commits(&self) -> bool {
        self.tab() == WindowTab::History
    }

    /// `gc`: the commits of the History tab, then the branches beside them, then the files of
    /// Code.
    pub fn toggle_history_subview(&mut self) {
        self.select_history_subview(match (self.tab(), self.focused_pane()) {
            (WindowTab::History, FocusPane::Files) => HistorySubView::Files,
            (WindowTab::History, _) => HistorySubView::Branches,
            _ => HistorySubView::Commits,
        });
    }

    /// Gives the keyboard to a list of the History tab, or to the files of Code.
    pub fn select_history_subview(&mut self, view: HistorySubView) {
        match view {
            HistorySubView::Files => {
                self.show_tab(WindowTab::Code, None);
                self.keyboard_to(FocusPane::Files);
            }
            HistorySubView::Commits => {
                self.show_tab(WindowTab::History, None);
                self.keyboard_to(FocusPane::Diff);
            }
            HistorySubView::Branches => {
                self.show_tab(WindowTab::History, None);
                self.bring_refs_out();
                self.keyboard_to(FocusPane::Files);
            }
        }
    }

    /// Puts the page of the History tab on screen, asking for what it does not have.
    pub(crate) fn show_history_page(&mut self) {
        self.history.sub_view = HistorySubView::Commits;
        self.history.cursor_again = None;
        self.history.cursor = 0;
        self.history.version += 1;
        self.nav_scope = crate::NavScope::AllFiles;
        self.history.file = None;
        self.refresh_commit_log();
        if self.branches.refs.is_empty() && !self.branches.loading {
            self.request_branches();
        } else {
            self.request_branch_counts();
        }
    }

    /// Reads the commits when there are none, and again when the head of the review has moved
    /// since: the cursor then stays on its commit.
    pub(crate) fn refresh_commit_log(&mut self) {
        let head = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.context.head_oid.clone());
        if self.history.file.is_none() && self.history.is_loading() {
            // The page on its way is of the head before: the commits are read again after it.
            self.history.ask_again |= self.history.log_head != head;
            return;
        }
        if self.history.is_loading()
            || (!self.history.log.is_empty() && self.history.log_head == head)
        {
            return;
        }
        if self.history.file.is_none() {
            self.history.stay_on = self.history.selected_oid().map(str::to_string);
        }
        self.reload_commit_log();
    }

    /// Lists the commits of `of`, from the newest one.
    pub(crate) fn show_history_of(&mut self, of: HistoryOf) {
        if self.history.of == of && self.history.file.is_none() && !self.history.all_branches {
            return;
        }
        self.history.of = of;
        self.history.file = None;
        self.history.all_branches = false;
        self.history.cursor_again = None;
        self.history.close_commit();
        self.clear_log_rows();
        self.reload_commit_log();
    }

    /// Shows the commits of the review that is open, whatever History listed before: from the
    /// newest one, or with the cursor on `commit` and that one open.
    pub(crate) fn show_commits_of_review(&mut self, commit: Option<String>, tx: &mut Tx) {
        self.start_history();
        let mut query = self.history.log.request();
        let narrowed = query.filters_text() || query.hide_merges;
        query.text.clear();
        query.hide_merges = false;
        let chosen = self.history.of != HistoryOf::Item || self.history.all_branches;
        // The reader set these by hand, so they do not go without a word.
        let gone = match (narrowed, chosen) {
            (false, false) => None,
            (true, false) => Some("the filter was taken out"),
            (false, true) => Some("the ones chosen before were left"),
            (true, true) => Some("the ones chosen before were left and the filter was taken out"),
        };
        // Read before the commit was made.
        let too_old = !self.history.is_empty()
            && (commit.as_ref()).is_some_and(|oid| self.history.row_of(oid).is_none());
        self.keep_history_place(HistoryPlace {
            query,
            cursor: ListRow {
                at: 0,
                oid: commit.clone(),
            },
            commit: commit.clone().map(CommitPlace::top_of),
            ..HistoryPlace::default()
        });
        if gone.is_some() || too_old {
            self.clear_log_rows();
            self.reload_commit_log();
        }
        self.branch_cursor_to(&HistoryOf::Item);
        self.show_tab(WindowTab::History, Some(tx));
        self.history.alone = commit.is_some() && !self.commit_is_beside();
        if let Some(gone) = gone {
            self.status_message = Some(format!("These are the commits of this review: {gone}."));
        }
    }

    /// The branch or commit the commits of a ref are told apart from: the review's base.
    fn history_base(&self) -> Option<String> {
        let context = &self.workspace.as_ref()?.context;
        let oid = context.base_oid.clone();
        Some(oid.unwrap_or_else(|| context.base_ref.clone()))
    }

    /// What is asked for: the commits that are its own, and the ones below them.
    fn log_scopes(&self) -> (Option<CommitScope>, CommitScope) {
        if self.history.all_branches {
            return (None, CommitScope::AllBranches);
        }
        let split = |head: String, base: Option<String>| match base {
            Some(base) if base != head => (
                Some(CommitScope::Added {
                    head: head.clone(),
                    base: base.clone(),
                }),
                CommitScope::Shared { head, base },
            ),
            _ => (None, CommitScope::Ref(head)),
        };
        match &self.history.of {
            HistoryOf::Item => {
                let context = self.workspace.as_ref().map(|ws| &ws.context);
                let head = context.and_then(|context| context.head_oid.clone());
                let merge_base = context.and_then(|context| context.merge_base_oid.clone());
                // Told apart from the branch it was made from, as that branch is now: a history
                // that was merged both ways has more than one merge base.
                let base = context.and_then(|context| context.base_oid.clone());
                match (head, merge_base) {
                    (Some(head), Some(start)) if start == head => split(head, Some(start)),
                    (Some(head), Some(start)) => split(head, base.or(Some(start))),
                    _ => (None, CommitScope::Head),
                }
            }
            HistoryOf::Worktree(key) => {
                let worktree = self.worktrees.iter().find(|w| w.key() == *key);
                let branch = worktree.and_then(|w| w.head_branch.as_ref());
                let head = branch
                    .map(|branch| format!("refs/heads/{branch}"))
                    .or_else(|| worktree?.head_oid.clone());
                match head {
                    Some(head) => split(head, self.history_base()),
                    None => (None, CommitScope::Head),
                }
            }
            HistoryOf::PullRequest(key) => split(key.head_ref(), Some(key.base_ref())),
            HistoryOf::Ref(name) => split(name.clone(), self.history_base()),
        }
    }

    /// Applies the text typed into the filter field: it becomes the log's query and the
    /// first page is asked for. A draft that was not applied leaves the log as it is.
    pub fn apply_commit_filter(&mut self) {
        if self.history.log.query.text == self.history.filter.text {
            return;
        }
        self.history.log.query.text = self.history.filter.text.clone();
        self.history.file = None;
        self.clear_log_rows();
        self.reload_commit_log();
    }

    /// Drops the rows of a filter that is no longer selected, and the page after them.
    fn clear_log_rows(&mut self) {
        self.history.log.entries.clear();
        self.history.log.next = None;
        self.history.log.truncated = false;
        self.history.own = None;
        self.history.stay_on = None;
        self.history.cursor = 0;
        self.history.cursor_again = None;
        self.history.version += 1;
    }

    /// Asks for the first page of the log as the filters are now. While a page is on its way
    /// this waits for it, so that going through the branches asks for one after another and not
    /// for all of them.
    pub fn reload_commit_log(&mut self) {
        if !self.has_worker() {
            return;
        }
        if self.history.is_loading() && self.history.file.is_none() {
            self.history.ask_again = true;
            return;
        }
        self.history.ask_again = false;
        self.history.log_head = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.context.head_oid.clone());
        let (own, below) = self.log_scopes();
        self.history.log.query.scope = below;
        let filters = self.history.log.request();
        // Both are on their way before the first answer is taken.
        self.history.log.loading = true;
        // The rows there are stay until the new ones are here.
        let shown = self.history.own.take().unwrap_or_default();
        self.history.own = own.map(|scope| CommitLog {
            query: CommitLogQuery {
                scope,
                ..filters.clone()
            },
            loading: true,
            ..shown
        });
        let next = self.history.log_seq.max(self.history.own_seq) + 1;
        self.history.own_seq = next;
        self.history.log_seq = next + 1;
        if let Some(own) = &self.history.own {
            let query = own.request();
            self.send_log_request(next, query, false);
        }
        self.send_log_request(next + 1, filters, false);
    }

    fn send_log_request(&mut self, seq: u64, query: CommitLogQuery, append: bool) {
        self.send_worker(crate::worker::WorkerReq::LoadCommitLog {
            seq,
            query: Box::new(query),
            append,
            rev: None,
            links: Box::new(self.external.links.clone()),
        });
    }

    /// Another review: its history is another one. Answers that are on their way are dropped.
    pub(crate) fn forget_history(&mut self) {
        let before = std::mem::take(&mut self.history);
        self.history.log_seq = before.log_seq.max(before.own_seq) + 1;
        self.history.file_seq = before.file_seq + 1;
        self.history.inspector_seq = before.inspector_seq + 1;
        self.history.version = before.version + 1;
    }

    /// Asks for the next page of its own commits, or of the ones below them.
    fn load_more_of(&mut self, own: bool) {
        let log = match &self.history.own {
            Some(log) if own => log,
            _ => &self.history.log,
        };
        let Some(query) = log.more() else {
            return;
        };
        let seq = self.history.log_seq.max(self.history.own_seq) + 1;
        match &mut self.history.own {
            Some(log) if own => {
                log.loading = true;
                self.history.own_seq = seq;
            }
            _ => {
                self.history.log.loading = true;
                self.history.log_seq = seq;
            }
        }
        self.send_log_request(seq, query, true);
    }

    /// Asks for the page row `index` stands for, one that [`HistoryUi::is_more_row`].
    fn load_more_at(&mut self, index: usize) {
        match &mut self.history.file {
            Some(history) => {
                if let Some(cursor) = history.more() {
                    let path = history.path.clone();
                    self.request_file_history(path, Some(cursor), true);
                }
            }
            None => self.load_more_of(self.history.is_own(index)),
        }
    }

    /// The rows `in_view` are on screen: a page that ends in them, or just below, is read on.
    pub(crate) fn commits_in_view(&mut self, in_view: std::ops::Range<usize>) {
        const AHEAD: usize = 20;
        self.history.list_in_view = in_view.clone();
        let until = (in_view.end + AHEAD).min(self.history.drawn_len());
        let more = (in_view.start..until).find_map(|at| match self.history.drawn(at) {
            HistoryRow::Commit(row) if self.history.is_more_row(row) => Some(row),
            _ => None,
        });
        if let Some(row) = more {
            self.load_more_at(row);
        }
    }

    /// `a`: the commits of every branch, or of what is chosen on the left again.
    pub fn history_cycle_scope(&mut self) {
        self.history.all_branches = !self.history.all_branches;
        self.history.file = None;
        self.clear_log_rows();
        self.reload_commit_log();
    }

    pub fn history_toggle_merges(&mut self) {
        self.history.log.query.hide_merges = !self.history.log.query.hide_merges;
        self.history.file = None;
        self.clear_log_rows();
        self.reload_commit_log();
    }

    /// `H`: the history of the file in the pane, or the whole log.
    pub fn history_toggle_file(&mut self) {
        if self.history.file.is_some() {
            self.history.file = None;
            self.history.cursor = 0;
            self.history.version += 1;
            if self.history.log.is_empty() && !self.history.log.loading {
                self.reload_commit_log();
            }
            return;
        }
        let Some(path) = self.shown_path().map(str::to_string) else {
            self.status_message = Some("Open a file to see its history.".to_string());
            return;
        };
        self.history.file = Some(FileHistory::new(path.clone()));
        self.history.cursor = 0;
        self.history.version += 1;
        self.request_file_history(path, None, false);
    }

    pub(crate) fn request_file_history(
        &mut self,
        path: String,
        cursor: Option<HistoryCursor>,
        append: bool,
    ) {
        if !self.has_worker() {
            return;
        }
        self.history.file_head = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.context.head_oid.clone());
        self.history.file_asked += 1;
        let seq = self.history.file_asked;
        self.history.file_seq = seq;
        if let Some(history) = &mut self.history.file {
            history.loading = true;
        }
        self.send_worker(crate::worker::WorkerReq::LoadFileHistory {
            seq,
            path,
            cursor,
            append,
            rev: None,
            links: Box::new(self.external.links.clone()),
        });
    }

    /// Opens the commit the cursor of the list is on, or reads on where more of them are.
    pub fn history_activate(&mut self) {
        if self.history.is_more_row(self.history.cursor) {
            self.load_more_at(self.history.cursor);
            return;
        }
        let Some(oid) = self.history.selected_oid().map(str::to_string) else {
            return;
        };
        self.history.alone = !self.commit_is_beside();
        if self.open_commit_oid() != Some(oid.as_str()) {
            self.open_commit(oid);
        }
    }

    /// The commit that is open, or on its way.
    fn open_commit_oid(&self) -> Option<&str> {
        let opening = self
            .history
            .opening
            .as_ref()
            .map(|place| place.oid.as_str());
        let open = self.history.inspector.as_ref();
        opening.or_else(|| Some(open?.detail.oid.as_str()))
    }

    /// The commit beside the list is the one its cursor is on. One is read at a time: while the
    /// cursor goes on, the one it is on by then follows the one on its way.
    pub(crate) fn follow_cursor(&mut self) {
        if self.tab() != WindowTab::History || !self.commit_is_beside() {
            return;
        }
        let Some(oid) = self.history.selected_oid().map(str::to_string) else {
            return;
        };
        if self.history.opening.is_some() {
            self.history.follow = true;
            return;
        }
        self.history.follow = false;
        if self.open_commit_oid() != Some(oid.as_str()) {
            self.open_commit_at(CommitPlace::top_of(oid));
        }
    }

    /// Opens a commit in the inspector.
    pub fn open_commit(&mut self, rev: String) {
        self.history.follow = false;
        self.open_commit_at(CommitPlace::top_of(rev));
        if self.has_worker() && self.history.opening.is_some() {
            self.status_message = Some("Loading the commit…".to_string());
        }
    }

    /// Opens a commit where it was read before.
    pub(crate) fn open_commit_at(&mut self, place: CommitPlace) {
        if !self.has_worker() {
            return;
        }
        let rev = place.oid.clone();
        self.history.opening = Some(place);
        self.history.inspector_seq += 1;
        let seq = self.history.inspector_seq;
        self.send_worker(crate::worker::WorkerReq::LoadCommitDetail {
            seq,
            rev,
            links: Box::new(self.external.links.clone()),
        });
    }

    /// The selected row of the commit inspector asks for its commit's diff.
    pub fn commit_inspector_activate(&mut self) {
        let Some(inspector) = &self.history.inspector else {
            return;
        };
        if let Some(oid) = match inspector.get(inspector.cursor) {
            Some(InspectorRow::Parent { oid, .. }) => Some(oid.clone()),
            _ => None,
        } {
            self.open_commit(oid);
            return;
        }
        let index = match inspector.get(inspector.cursor) {
            Some(InspectorRow::File(index)) => *index,
            // Every other row is about the commit as a whole.
            _ => return self.commit_open_in_review(),
        };
        let Some(stat) = inspector.detail.files.get(index) else {
            return;
        };
        let path = stat.path.clone();
        let rev = inspector.detail.oid.clone();
        self.open_commit_in_review_at(rev, Some(path));
    }

    /// "Open commit in Changes": the commit's review, with `file` in the pane when one is
    /// named. The switch is the one the view switcher makes; the reload resolves the commit.
    pub fn commit_open_in_review(&mut self) {
        let Some(rev) = self
            .history
            .inspector
            .as_ref()
            .map(|inspector| inspector.detail.oid.clone())
        else {
            return;
        };
        self.open_commit_in_review_at(rev, None);
    }

    /// Opens commit `rev`'s review, with `file` in the pane when one is named.
    ///
    /// A commit is a part of the work that is checked out. From a pull request or a comparison
    /// that is another review: text that is not sent is asked about, and what is on screen
    /// stays as it is until the commit is resolved.
    pub(crate) fn open_commit_in_review_at(&mut self, rev: String, file: Option<String>) {
        let target = glintdiff_core::git::DiffTarget::SingleCommit { rev };
        if !target.same_review(&self.config.target) || self.is_switching_review() {
            self.ask_for_target(&target);
            self.request_target_switch_with(target, crate::worker::AfterReload::Commit { file });
            return;
        }
        // The commit stays open in History: that is where the reader goes back to.
        self.switch_workspace_view(crate::WorkspaceView::Review, None);
        self.clear_pending_jump();
        self.config.target = target;
        if let Some(path) = &file {
            self.selected_path = Some(path.clone());
            self.nav_cursor = None;
        }
        self.request_reload(crate::worker::AfterReload::Switched);
        if let Some(path) = file {
            // Held until the reload is answered, then selected in the commit's entries.
            self.select_file(&path);
        }
        self.status_message = Some("Reviewing the commit.".to_string());
    }

    /// The pane a commit is read in: beside the list of History, else in the main pane.
    pub(crate) fn commit_pane(&self) -> FocusPane {
        if self.tab() == WindowTab::History && self.commit_is_beside() {
            FocusPane::Inspector
        } else {
            FocusPane::Diff
        }
    }

    /// Whether an open commit is on screen.
    pub(crate) fn commit_shows(&self) -> bool {
        self.history.inspector.is_some()
            && match self.tab() {
                WindowTab::History => self.commit_is_beside() || self.history.alone,
                WindowTab::Code => true,
                WindowTab::Overview | WindowTab::Changes => false,
            }
    }

    /// Moves the cursor of the commits or of the open commit for a key, when one of them has
    /// the keyboard.
    pub fn history_move(&mut self, step: Move, tx: &mut Tx) -> bool {
        let pane = self.focused_pane();
        if self.commit_shows() && pane == self.commit_pane() {
            return self.move_in_commit(step, tx);
        }
        if self.tab() != WindowTab::History || pane != FocusPane::Diff {
            return false;
        }
        let page = self.history.list_in_view.len().max(1);
        let before = self.history.cursor;
        match step {
            Move::Top => self.history.cursor = 0,
            Move::Bottom => self.history.cursor = self.history.len().saturating_sub(1),
            Move::Activate => {
                self.enter_commit(tx);
                return true;
            }
            Move::Left if self.list_shown() => {
                self.focus_pane(FocusPane::Files, tx);
                return true;
            }
            Move::Right if self.commit_shows() => {
                self.focus_pane(FocusPane::Inspector, tx);
                return true;
            }
            Move::Left | Move::Right => return true,
            step => match step.rows(page) {
                Some(delta) => self.history.move_cursor(delta),
                None => return false,
            },
        }
        if self.history.cursor == before {
            return true;
        }
        // The reader is where they went, whatever the rest of the list says when it is there.
        self.history.cursor_again = None;
        self.history.stay_on = None;
        let key = self.history_row_key(self.history.cursor);
        // The heading over the first commit belongs to it.
        let first = self.history.cursor == 0;
        let key = if first { self.drawn_key(0) } else { key };
        tx.scroll_into_view_in(COMMITS_SCROLL_KEY, key);
        if self.history.is_more_row(self.history.cursor) {
            self.load_more_at(self.history.cursor);
        }
        self.follow_cursor();
        true
    }

    /// `Enter` on a commit of the list: its changes, or first the commit itself in a window
    /// that has no room for it beside the list.
    fn enter_commit(&mut self, tx: &mut Tx) {
        if self.history.is_more_row(self.history.cursor) || !self.commit_is_beside() {
            self.history_activate();
            self.focus_pane(FocusPane::Diff, tx);
            return;
        }
        if let Some(oid) = self.history.selected_oid().map(str::to_string) {
            self.open_commit_in_review_at(oid, None);
        }
    }

    fn move_in_commit(&mut self, step: Move, tx: &mut Tx) -> bool {
        let page = self.history.inspector_in_view.len().max(2) - 1;
        let to_list = self.tab() == WindowTab::History && self.commit_is_beside();
        let Some(inspector) = &mut self.history.inspector else {
            return false;
        };
        match step {
            Move::Top => inspector.cursor = 0,
            Move::Bottom => inspector.cursor = inspector.len().saturating_sub(1),
            Move::Activate => {
                self.commit_inspector_activate();
                return true;
            }
            Move::Left if to_list => {
                self.focus_pane(FocusPane::Diff, tx);
                return true;
            }
            Move::Left | Move::Right => return false,
            step => match step.rows(page) {
                Some(delta) => inspector.move_cursor(delta),
                None => return false,
            },
        }
        let index = inspector.cursor;
        tx.scroll_into_view_in(COMMIT_SCROLL_KEY, format!("commit-line-{index}"));
        self.frame.commit_was_moved();
        true
    }

    /// The key a row of the commits list is drawn with.
    pub fn history_row_key(&self, index: usize) -> String {
        if self.history.is_more_row(index) {
            // Its own commits and the ones below them can both go on.
            return match self.history.is_own(index) {
                true => "commit-more-own".to_string(),
                false => "commit-more".to_string(),
            };
        }
        let file = self.history.file.as_ref();
        let oid = match file {
            Some(history) => history.get(index).map(|entry| &entry.oid),
            None => self.history.entry(index).map(|entry| &entry.oid),
        };
        oid.map_or_else(
            || format!("commit-row-{index}"),
            |oid| format!("commit-{oid}"),
        )
    }

    /// The key of what is drawn in place `at` of the list.
    pub(crate) fn drawn_key(&self, at: usize) -> String {
        match self.history.drawn(at) {
            HistoryRow::OwnHeading => "commits-own".to_string(),
            HistoryRow::BeforeHeading => "commits-before".to_string(),
            HistoryRow::Commit(index) => self.history_row_key(index),
        }
    }

    /// The facts about the file are of a tree that is left: they are read again, also those
    /// that are being read.
    pub(crate) fn forget_file_dossier(&mut self) {
        self.file_dossier = FileInfoUi {
            seq: self.file_dossier.seq + 1,
            ..FileInfoUi::default()
        };
    }

    /// Asks for the dossier when the `File Info` tab shows a file it has none for.
    pub fn request_dossier_if_wanted(&mut self) {
        if !self.panel_shown() || self.view() != crate::WorkspaceView::Repo {
            return;
        }
        // On Code the outline and the facts are one page.
        if !crate::code_ui::shows_file_page(self) {
            return;
        }
        let Some(path) = self.path_in_shown_tree() else {
            self.file_dossier.dossier = None;
            self.file_dossier.path = None;
            self.rebuild_file_info();
            return;
        };
        let rev = self.commit_of_code().map(|commit| commit.rev);
        let head = self.dossier_head();
        let ready = self.file_dossier.path.as_deref() == Some(path.as_str())
            && self.file_dossier.head == head
            && self.file_dossier.dossier.is_some();
        if ready
            || self.file_dossier.loading && self.file_dossier.requested.as_deref() == Some(&path)
            || self.file_dossier.error.is_some()
                && self.file_dossier.requested.as_deref() == Some(&path)
            || !self.has_worker()
        {
            return;
        }
        self.file_dossier.seq += 1;
        self.file_dossier.loading = true;
        self.file_dossier.requested = Some(path.clone());
        self.file_dossier.head = head;
        self.file_dossier.error = None;
        let seq = self.file_dossier.seq;
        self.send_worker(crate::worker::WorkerReq::LoadFileDossier {
            seq,
            path,
            rev,
            links: Box::new(self.external.links.clone()),
        });
    }

    /// The commit the facts about a file are read at.
    fn dossier_head(&self) -> Option<String> {
        let head = || self.workspace.as_ref()?.context.head_oid.clone();
        let commit = self.commit_of_code().map(|commit| commit.rev);
        commit.or_else(head)
    }

    pub(crate) fn apply_history_resp(&mut self, resp: crate::worker::WorkerResp) {
        use crate::worker::WorkerResp;
        match resp {
            WorkerResp::CommitLogLoaded {
                seq,
                append,
                query: _,
                page,
            } => {
                let own = seq == self.history.own_seq;
                if !own && seq != self.history.log_seq {
                    return;
                }
                let log = match &mut self.history.own {
                    Some(log) if own => log,
                    _ if own => return,
                    _ => &mut self.history.log,
                };
                log.loading = false;
                if self.history.ask_again {
                    self.read_log_again();
                    return;
                }
                // The reader can have moved on since the page was asked for: they stay on the
                // commit they are on, whatever comes in above it.
                let on = match append {
                    true => None,
                    false => self.history.selected_oid().map(str::to_string),
                };
                let log = match &mut self.history.own {
                    Some(log) if own => log,
                    _ => &mut self.history.log,
                };
                let before = log.len();
                if append {
                    log.append(*page);
                } else {
                    log.replace(*page);
                }
                let (after, last) = (log.len(), !log.can_load_more() && !log.truncated);
                self.history.version += 1;
                if own {
                    // More of them move the rows below: the cursor stays on its commit.
                    if append && self.history.file.is_none() && self.history.cursor > before {
                        self.history.cursor += after - before;
                        self.history.cursor -= usize::from(last);
                    }
                    if !append && self.history.file.is_none() {
                        let again = self.history.cursor_again.as_ref();
                        let again = again.and_then(|row| self.history.place_of_row(row));
                        let again = again.filter(|row| *row < after);
                        if again.is_some() {
                            self.history.cursor_again = None;
                        }
                        let on = on.and_then(|oid| self.history.row_of(&oid));
                        if let Some(row) = again.or(on) {
                            self.history.cursor = row;
                        }
                    }
                    return;
                }
                if !append && self.history.file.is_none() {
                    let stays = self.history.stay_on.take().or(on);
                    if self.history.cursor_again.is_some() {
                        self.history.list_was_read();
                    } else if let Some(row) = stays.and_then(|oid| self.history.row_of(&oid)) {
                        // Without either the cursor is where the reader went since, or at the
                        // top.
                        self.history.cursor = row;
                    }
                }
                self.clamp_history_cursor();
                if !append && self.open_commit_oid().is_none() {
                    self.follow_cursor();
                }
            }
            WorkerResp::CommitDetailLoaded { seq, detail } => {
                if seq != self.history.inspector_seq || self.view() != crate::WorkspaceView::Repo {
                    return;
                }
                let mut commit = CommitInspector::new(*detail);
                commit.version = seq;
                let place = self.history.opening.take();
                if let Some(place) = &place {
                    commit.cursor = place.cursor.min(commit.len().saturating_sub(1));
                    commit.top.clone_from(&place.top);
                }
                self.remember_under_commit();
                self.history.inspector = Some(commit);
                self.status_message = None;
                // In History it shows beside the list, and nobody is sent there.
                if self.tab() == WindowTab::Code && place.is_none_or(|place| place.top.is_none()) {
                    self.keyboard_to(FocusPane::Diff);
                }
                if std::mem::take(&mut self.history.follow) {
                    self.follow_cursor();
                }
            }
            WorkerResp::FileHistoryLoaded {
                seq,
                path: _,
                append,
                page,
            } => {
                let mut page = Some(*page);
                if self.file_time_arrived(seq, append, &mut page) {
                    return;
                }
                let Some(page) = page else {
                    return;
                };
                if seq != self.history.file_seq {
                    return;
                }
                let Some(history) = &mut self.history.file else {
                    return;
                };
                if append {
                    history.append(page);
                } else {
                    history.replace(page);
                    self.history.list_was_read();
                }
                self.clamp_history_cursor();
                self.history.version += 1;
                if !append && self.open_commit_oid().is_none() {
                    self.follow_cursor();
                }
            }
            WorkerResp::FileDossierLoaded { seq, path, dossier } => {
                if seq != self.file_dossier.seq {
                    return;
                }
                self.file_dossier.loading = false;
                self.file_dossier.path = Some(path);
                self.file_dossier.head = self.dossier_head();
                self.file_dossier.dossier = Some(*dossier);
                self.file_dossier.error = None;
                self.rebuild_file_info();
            }
            _ => {}
        }
    }

    /// Rebuilds the `File Info` rows from the source file in the pane and the dossier, if it
    /// is already there. The rows are the core model: the source file's own and the dossier's.
    pub(crate) fn rebuild_file_info(&mut self) {
        let Some(source) = &self.source_view else {
            self.file_info.clear();
            return;
        };
        // A version of the file from another commit is not the review's row of it.
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.stat.path == source.path)
            .filter(|_| self.source_rev.is_none());
        let mut rows =
            glintdiff_core::workspace_view::file_info_rows(source, entry.map(|entry| &entry.stat));
        if self.source_rev.is_some() {
            // Whether the review changes the file is not a fact about this version of it.
            rows.retain(|row| row.label != "Change");
        }
        if let Some(dossier) = &self.file_dossier.dossier
            && Some(&dossier.path) == self.path_in_shown_tree().as_ref()
        {
            rows.extend(glintdiff_core::history::dossier_rows(dossier));
        }
        self.file_info = rows;
    }

    /// A page of commits could not be read. Returns whether it is one that is waited for.
    pub(crate) fn commit_log_failed(&mut self, seq: u64) -> bool {
        let own = seq == self.history.own_seq;
        match &mut self.history.own {
            Some(log) if own => log.loading = false,
            _ if seq == self.history.log_seq => self.history.log.loading = false,
            _ => return false,
        }
        if self.history.ask_again {
            self.read_log_again();
        }
        true
    }

    /// Something else was asked for while a page was on its way: another branch, or the same
    /// commits of a head that moved. It is read once nothing is on its way any more; its own
    /// commits come before the rest.
    fn read_log_again(&mut self) {
        if self.history.is_loading() {
            return;
        }
        if self.history.stay_on.is_none() && self.history.cursor_again.is_none() {
            self.history.stay_on = self.history.selected_oid().map(str::to_string);
        }
        self.reload_commit_log();
    }

    /// Puts the commits list's cursor on the row of `oid`.
    pub fn history_cursor_to_oid(&mut self, oid: &str) {
        if let Some(row) = self.history.row_of(oid) {
            self.history.cursor = row;
        }
    }

    /// Opens the row of the `File Info` tab under its cursor: a recent commit in the
    /// inspector, or the blame gutter for the row that turns it on.
    pub fn dossier_activate(&mut self) {
        let Some(row) = self.file_info.get(self.file_info_cursor) else {
            return;
        };
        if row.file_history {
            self.open_file_time();
            return;
        }
        if row.blame {
            self.show_blame();
            return;
        }
        let Some(oid) = row.commit.clone() else {
            return;
        };
        self.open_commit(oid);
    }

    /// Shows the commits list on the history of the file in the pane.
    pub fn show_file_history(&mut self) {
        // Of one on its way into the pane, too, or of the one the tab waits to show again: it is
        // the file the reader was in last.
        let waiting = match self.tab() {
            WindowTab::Changes => self.frame.changes_place.clone(),
            WindowTab::Code => self.code_place_kept(),
            WindowTab::Overview | WindowTab::History => None,
        };
        let place = self.main_place().or(waiting);
        // The commits of an older version are the ones of the file as it is called now.
        let now = self.code.now.as_ref().filter(|_| self.reads_old_version());
        let path = now.map(|now| now.path()).or(place.map(|place| place.path));
        let Some(path) = path else {
            self.status_message = Some("Open a file to see its history.".to_string());
            return;
        };
        if self.tab() != WindowTab::History {
            self.start_history();
        }
        self.show_tab(WindowTab::History, None);
        self.history.close_commit();
        self.history.file = Some(FileHistory::new(path.clone()));
        self.history.cursor = 0;
        self.history.cursor_again = None;
        self.history.version += 1;
        self.keyboard_to(FocusPane::Diff);
        self.request_file_history(path, None, false);
    }

    fn clamp_history_cursor(&mut self) {
        let len = self.history.len();
        if len == 0 {
            self.history.cursor = 0;
        } else if self.history.cursor >= len {
            self.history.cursor = len - 1;
        }
    }
}
