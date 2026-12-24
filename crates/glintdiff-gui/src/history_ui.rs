//! What the Commits side of Code holds: the commits that are listed, the one that is open with
//! its files, and what is asked of the worker for both; and the facts about a file that All files
//! shows. The list, the pane and their keys are in `commits_ui.rs`.
//!
//! The commits, their words and their order come from `glintdiff_core::history`. The File Info
//! rows are the core model (`workspace_view::file_info_rows` plus `history::dossier_rows`),
//! rebuilt when the source or the dossier changes and never in a frame. This module decides
//! only what the window draws and which worker request a key makes.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::history::{
    CommitDetail, CommitLog, CommitLogEntry, CommitLogQuery, CommitScope, FileDossier, short_id,
};
use glintdiff_core::workspace_view::TreeBadge;
use rune::TextEdit;

use crate::commits_ui::{CommitList, ListCursor};
use crate::frame_ui::WindowTab;
use crate::open_items::CommitPlace;
use crate::rows::{NavRow, Ordered, rows_in_order};
use crate::{AppState, NavViewMode};
use glintdiff_core::focus::FocusPane;

/// The key of the filter field of the commits.
pub const COMMIT_FILTER_KEY: &str = "commit-filter";
/// The key of the list of commits.
pub const COMMIT_LIST_KEY: &str = "commit-list";
/// The key of the rows of a commit's message.
pub const COMMIT_INSPECTOR_KEY: &str = "commit-inspector";
/// The viewport a commit's message scrolls in.
pub const COMMIT_SCROLL_KEY: &str = "commit-inspector-scroll";

/// Which file of a commit comes into the pane when the commit is there.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum CommitFile {
    /// Its first one.
    #[default]
    First,
    /// This one, where the commit changes it.
    Named(String),
    /// The pane has its file already, or gets it from its own place.
    Kept,
}

/// The groups and folders of a commit's files that are closed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Folds {
    pub(crate) groups: HashSet<TriageBucket>,
    pub(crate) folders: HashSet<String>,
}

impl Default for Folds {
    fn default() -> Self {
        let groups = TriageBucket::ALL.into_iter();
        Self {
            groups: groups
                .filter(|group| group.collapsed_by_default())
                .collect(),
            folders: HashSet::new(),
        }
    }
}

impl Folds {
    /// Opens the group and the folders the file at `path` is in.
    fn open_to(&mut self, path: &str, group: Option<TriageBucket>) {
        if let Some(group) = group {
            self.groups.remove(&group);
        }
        self.folders.retain(|folder| {
            !path
                .strip_prefix(folder)
                .is_some_and(|p| p.starts_with('/'))
        });
    }
}

/// What the Commits side holds: the commits that are listed and the one that is open.
pub struct HistoryUi {
    open: bool,
    /// The commits of every branch are listed instead (`a`).
    pub all_branches: bool,
    /// The commits that are its own, listed first; `None` where there is nothing to tell them
    /// from.
    pub own: Option<CommitLog>,
    pub own_seq: u64,
    /// The commits it builds on, or all of them without `own`.
    pub log: CommitLog,
    /// Something else was chosen while a page was on its way: it is asked for when that is here.
    pub(crate) ask_again: bool,
    /// The row the cursor is on.
    pub(crate) cursor: ListCursor,
    /// Where in the list it was last, for when its row is gone.
    pub(crate) cursor_at: usize,
    /// The commits it builds on are unfolded.
    pub before_open: bool,
    /// The files of the open commit are folded away.
    pub files_folded: bool,
    /// Every file of the open commit is listed, also when it changes many.
    pub(crate) every_file: bool,
    /// The order the files of a commit are listed in. It is for every commit and stays when
    /// another review opens.
    pub(crate) order: NavViewMode,
    pub(crate) folds: Folds,
    /// The message of the open commit shows beside its diff.
    pub message_open: bool,
    /// The filter typed into the field over the commits.
    pub filter: TextEdit,
    pub log_seq: u64,
    /// How many times a file's history was asked for: the answers are told apart by it.
    pub(crate) file_asked: u64,
    /// The review's head the log was read at: `r` reads it again only when it moved.
    pub log_head: Option<String>,
    pub inspector: Option<CommitInspector>,
    pub inspector_seq: u64,
    /// The commit that was asked for and is not here yet.
    pub(crate) opening: Option<CommitPlace>,
    /// The commit that was open when the item was left: it is asked for when the side shows.
    pub(crate) again: Option<CommitPlace>,
    /// Changes whenever the rows do, so the virtual list is built again.
    pub version: u64,
    list: RefCell<Option<(u64, Rc<CommitList>)>>,
    /// The rows of the list and of the message that the last frame showed.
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
            open: false,
            all_branches: false,
            own: None,
            own_seq: 0,
            log: CommitLog::new(CommitScope::Head),
            ask_again: false,
            cursor: ListCursor::None,
            cursor_at: 0,
            before_open: false,
            files_folded: false,
            every_file: false,
            order: NavViewMode::FlatPath,
            folds: Folds::default(),
            message_open: false,
            filter: TextEdit::default(),
            log_seq: 0,
            file_asked: 0,
            log_head: None,
            inspector: None,
            inspector_seq: 0,
            opening: None,
            again: None,
            version: 0,
            list: RefCell::default(),
            list_in_view: 0..0,
            inspector_in_view: 0..0,
        }
    }

    /// Whether the side is on screen, or would be if nothing covered it.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// The side comes on screen; what the pane shows then is the caller's to say.
    pub(crate) fn open(&mut self) {
        self.open = true;
    }

    /// The side goes from the screen; what it listed stays.
    pub(crate) fn close(&mut self) {
        self.open = false;
    }

    /// Whether a page of what is listed is on its way.
    pub fn is_loading(&self) -> bool {
        self.log.loading || self.own.as_ref().is_some_and(|own| own.loading)
    }

    /// The listed commit `oid`.
    pub fn entry_of(&self, oid: &str) -> Option<&CommitLogEntry> {
        let own = self.own.iter().flat_map(|log| log.entries.iter());
        own.chain(&self.log.entries).find(|entry| entry.oid == oid)
    }

    /// The log of its own commits, or of the ones below them.
    pub(crate) fn log_of(&self, own: bool) -> &CommitLog {
        match &self.own {
            Some(log) if own => log,
            _ => &self.log,
        }
    }

    /// Commit `at` of its own ones, or of the ones below them.
    pub(crate) fn listed(&self, own: bool, at: usize) -> Option<&CommitLogEntry> {
        self.log_of(own).get(at)
    }

    /// The rows of the list as they are now. They are made again only when something they are
    /// made from has changed ([`Self::rows_changed`]).
    pub fn list(&self) -> Rc<CommitList> {
        let mut kept = self.list.borrow_mut();
        if let Some((version, list)) = kept.as_ref()
            && *version == self.version
        {
            return list.clone();
        }
        let list = Rc::new(CommitList::of(self));
        *kept = Some((self.version, list.clone()));
        list
    }

    /// Something the rows are made from has changed. The cursor stays on its row; when that is
    /// gone it goes to the one in its place, once nothing is on its way that could bring it.
    pub(crate) fn rows_changed(&mut self) {
        self.version += 1;
        let list = self.list();
        if let Some(at) = list.position(&self.cursor) {
            self.cursor_at = at;
        } else if !self.awaits_row() && !list.is_empty() && self.cursor != ListCursor::None {
            self.cursor_at = list.nearest(self.cursor_at);
            self.cursor = list.cursor_at(self.cursor_at);
        }
    }

    /// Whether something is on its way that can bring the row the cursor is on: a page of
    /// commits, or the files of the commit that is opening.
    fn awaits_row(&self) -> bool {
        let commit = self.opening.is_some() || self.again.is_some();
        let of_commit = matches!(
            self.cursor,
            ListCursor::File(_) | ListCursor::Folder(_) | ListCursor::Group(_)
        );
        self.is_loading() || commit && of_commit
    }

    /// Puts the cursor on `row`, also on one that is not listed yet.
    pub(crate) fn set_cursor(&mut self, row: ListCursor) {
        if let Some(at) = self.list().position(&row) {
            self.cursor_at = at;
        }
        self.cursor = row;
    }

    /// The commit that is open.
    pub(crate) fn open_oid(&self) -> Option<&str> {
        Some(&self.inspector.as_ref()?.detail.oid)
    }

    /// The commit that is open, or the one on its way in its place.
    pub(crate) fn wanted_oid(&self) -> Option<&str> {
        let opening = self.opening.as_ref().map(|place| place.oid.as_str());
        opening.or_else(|| self.open_oid())
    }

    /// Sees to it that the file at `path` of the open commit is listed: what it is folded into
    /// opens, and all files are listed where it is one of those that were left out.
    pub(crate) fn list_file(&mut self, path: &str) {
        let Some(commit) = self.inspector.as_ref().filter(|_| !self.files_folded) else {
            return;
        };
        let Some(at) = commit.place_of(path) else {
            return;
        };
        let row = ListCursor::File(path.to_string());
        if self.list().position(&row).is_some() {
            return;
        }
        let grouped = self.order == NavViewMode::TriageGroups;
        let group = commit.detail.groups.get(at).copied();
        let group = group.filter(|_| grouped);
        self.folds.open_to(path, group);
        if CommitList::of(self).position(&row).is_none() {
            self.every_file = true;
        }
        self.rows_changed();
    }
}

/// The open commit and the rows of its message, built once and never in a frame.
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
    Text(String),
    Meta(String),
    /// A trailer: its name and what it says.
    Trailer(String, String),
    /// A parent commit, which a press opens.
    Parent {
        oid: String,
        short: String,
    },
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
            file: CommitFile::Kept,
        }
    }

    /// The place of the file at `path` among the ones the commit changes.
    fn place_of(&self, path: &str) -> Option<usize> {
        let mut files = self.detail.files.iter();
        files.position(|file| file.path == path)
    }

    /// The files the commit changes in the order `order`, under their groups or folders. A row
    /// names a file by its place in the commit.
    pub(crate) fn file_rows(&self, order: NavViewMode, folds: &Folds) -> Vec<NavRow> {
        let files = self.detail.files.iter().zip(&self.detail.groups);
        let files = files.enumerate().map(|(at, (file, group))| Ordered {
            at,
            path: &file.path,
            group: *group,
            churn: file.additions + file.deletions,
            // A commit is read, not reviewed.
            rank: 0,
            badge: TreeBadge::of_review(file),
        });
        rows_in_order(files.collect(), order, &folds.groups, &folds.folders)
    }

    /// The paths of all files the commit changes in the order `order`.
    pub(crate) fn paths(&self, order: NavViewMode) -> impl Iterator<Item = &str> {
        let nothing_closed = Folds {
            groups: HashSet::new(),
            folders: HashSet::new(),
        };
        let rows = self.file_rows(order, &nothing_closed).into_iter();
        let files = rows.filter_map(|row| row.entry());
        files.filter_map(|at| Some(self.detail.files.get(at)?.path.as_str()))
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
    if detail.is_merge() {
        rows.push(InspectorRow::Blank);
        rows.push(InspectorRow::Meta(
            "A merge commit, shown against its first parent.".to_string(),
        ));
    }
    rows
}

/// What the status line says while a commit is on its way.
const LOADING_COMMIT: &str = "Loading the commit…";

impl AppState {
    /// `gc`: to the commits, and from there to every file, with the keyboard in the list.
    pub fn toggle_commits(&mut self) {
        let to = match self.tab() {
            WindowTab::History => WindowTab::Code,
            _ => WindowTab::History,
        };
        self.show_tab(to, None);
        self.keyboard_to(FocusPane::Files);
    }

    // ----- What is listed -----------------------------------------------------------------

    fn head_oid(&self) -> Option<String> {
        self.workspace.as_ref()?.context.head_oid.clone()
    }

    /// Reads the commits when there are none, and again when the head of the review has moved
    /// since: the cursor then stays on its commit.
    pub(crate) fn refresh_commit_log(&mut self) {
        let head = self.head_oid();
        if self.history.is_loading() {
            // The page on its way is of the head before: the commits are read again after it.
            self.history.ask_again |= self.history.log_head != head;
            return;
        }
        let own = self.history.own.as_ref();
        let listed = !self.history.log.is_empty() || own.is_some_and(|own| !own.is_empty());
        if !listed || self.history.log_head != head {
            self.reload_commit_log();
        }
    }

    /// Shows the commits of the review that is open, however its list was narrowed before:
    /// `commit` with the files it changes, or the newest one with the keyboard in the list.
    pub(crate) fn show_commits_of_review(&mut self, commit: Option<String>) {
        let query = &self.history.log.query;
        let narrowed =
            query.filters_text() || query.hide_merges || !self.history.filter.text.is_empty();
        // The reader set these by hand, so they do not go without a word.
        let gone = match (narrowed, self.history.all_branches) {
            (false, false) => None,
            (true, false) => Some("the filter was taken out"),
            (false, true) => Some("the ones of the other branches were left"),
            (true, true) => {
                Some("the ones of the other branches were left and the filter was taken out")
            }
        };
        if gone.is_some() {
            self.history.all_branches = false;
            self.history.log.query.hide_merges = false;
            self.history.filter = TextEdit::default();
            self.apply_commit_filter();
        }
        let context = self.workspace.as_ref().map(|ws| &ws.context);
        let newest = || Some(context?.commits.first()?.oid.clone());
        let from_list = commit.is_none();
        match commit.or_else(newest) {
            Some(oid) => self.show_commit(oid, None),
            None => self.show_tab(WindowTab::History, None),
        }
        if from_list {
            self.keyboard_to(FocusPane::Files);
        }
        if let Some(gone) = gone {
            self.status_message = Some(format!("These are the commits of this review: {gone}."));
        }
    }

    /// What is asked for: the commits that are its own, and the ones below them.
    fn log_scopes(&self) -> (Option<CommitScope>, CommitScope) {
        if self.history.all_branches && self.offers_all_branches() {
            return (None, CommitScope::AllBranches);
        }
        let context = self.workspace.as_ref().map(|ws| &ws.context);
        let head = context.and_then(|context| context.head_oid.clone());
        let start = context.and_then(|context| context.merge_base_oid.clone());
        // Told apart from the branch it was made from, as that branch is now: a history that
        // was merged both ways has more than one merge base.
        let base = context.and_then(|context| context.base_oid.clone());
        match (head, start) {
            (Some(head), Some(start)) if start != head => {
                let base = base.unwrap_or(start);
                let own = CommitScope::Added {
                    head: head.clone(),
                    base: base.clone(),
                };
                (Some(own), CommitScope::Shared { head, base })
            }
            (Some(head), Some(_)) => (None, CommitScope::Ref(head)),
            _ => (None, CommitScope::Head),
        }
    }

    /// Whether what is open has no commits of its own, as a repository on its default branch:
    /// Commits is the history of the branch then, or of every branch.
    pub(crate) fn has_no_own_commits(&self) -> bool {
        let context = self.workspace.as_ref().map(|ws| &ws.context);
        context.is_none_or(|context| {
            context.merge_base_oid.is_none() || context.merge_base_oid == context.head_oid
        })
    }

    /// Whether Commits can list every branch: where the review has no commits of its own. The
    /// files at a commit have its history and no other.
    pub(crate) fn offers_all_branches(&self) -> bool {
        self.has_no_own_commits() && !self.is_read_only_browse()
    }

    /// Applies the text typed into the filter field: it becomes the log's query and the
    /// first page is asked for. A draft that was not applied leaves the log as it is.
    pub fn apply_commit_filter(&mut self) {
        if self.history.log.query.text == self.history.filter.text {
            return;
        }
        self.history.log.query.text = self.history.filter.text.clone();
        self.clear_log_rows();
        self.reload_commit_log();
    }

    /// Drops the rows of a filter that is no longer selected, and the page after them.
    fn clear_log_rows(&mut self) {
        self.history.log.entries.clear();
        self.history.log.next = None;
        self.history.log.truncated = false;
        self.history.own = None;
    }

    /// Asks for the first page of the log as the filters are now. While a page is on its way
    /// this waits for it.
    pub fn reload_commit_log(&mut self) {
        if !self.has_worker() {
            self.history.rows_changed();
            return;
        }
        if self.history.is_loading() {
            self.history.ask_again = true;
            self.history.rows_changed();
            return;
        }
        self.history.ask_again = false;
        self.history.log_head = self.head_oid();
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
        self.history.rows_changed();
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
        self.history.file_asked = before.file_asked;
        self.history.inspector_seq = before.inspector_seq + 1;
        self.history.version = before.version + 1;
        self.history.message_open = before.message_open;
        self.history.order = before.order;
        self.parked = None;
    }

    /// Asks for the next page of its own commits, or of the ones below them.
    pub(crate) fn load_more_commits(&mut self, own: bool) {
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

    /// `a`: the commits of every branch, or the ones of the review again.
    pub fn toggle_all_branches(&mut self) {
        self.history.all_branches = !self.history.all_branches;
        self.clear_log_rows();
        self.reload_commit_log();
    }

    /// `m`: leaves merge commits out, or lists them again.
    pub fn toggle_merges(&mut self) {
        self.history.log.query.hide_merges = !self.history.log.query.hide_merges;
        self.clear_log_rows();
        self.reload_commit_log();
    }

    /// A page of commits is there.
    fn commits_arrived(
        &mut self,
        seq: u64,
        append: bool,
        page: glintdiff_core::history::CommitLogPage,
    ) {
        let own = seq == self.history.own_seq;
        if !own && seq != self.history.log_seq {
            return;
        }
        let ask_again = self.history.ask_again;
        let log = match &mut self.history.own {
            Some(log) if own => log,
            _ if own => return,
            _ => &mut self.history.log,
        };
        log.loading = false;
        if ask_again {
            self.read_log_again();
            return;
        }
        let before = log.len();
        if append {
            log.append(page);
        } else {
            log.replace(page);
        }
        // From the row that stood for them the cursor goes on to the first of them.
        let first_new = log.get(before).map(|entry| entry.oid.clone());
        if append
            && self.history.cursor == (ListCursor::More { own })
            && let Some(oid) = first_new
        {
            self.history.cursor = ListCursor::Commit(oid);
        }
        self.history.rows_changed();
        self.show_newest_commit();
    }

    /// A page of commits could not be read. Returns whether it is one that is waited for.
    pub(crate) fn commit_log_failed(&mut self, seq: u64) -> bool {
        let own = seq == self.history.own_seq;
        match &mut self.history.own {
            Some(log) if own => log.loading = false,
            _ if seq == self.history.log_seq => self.history.log.loading = false,
            _ => return false,
        }
        self.history.rows_changed();
        if self.history.ask_again {
            self.read_log_again();
        }
        true
    }

    /// Something else was asked for while a page was on its way. It is read once nothing is on
    /// its way any more; its own commits come before the rest.
    fn read_log_again(&mut self) {
        if !self.history.is_loading() {
            self.reload_commit_log();
        }
    }

    // ----- The open commit ----------------------------------------------------------------

    /// The first time the commits are listed, the newest one opens. A commit that is open, or
    /// that was asked for, stays.
    pub(crate) fn show_newest_commit(&mut self) {
        if self.tab() != WindowTab::History
            || self.history.is_loading()
            || self.history.wanted_oid().is_some()
            || self.history.again.is_some()
        {
            return;
        }
        let own = self.history.own.as_ref().and_then(|own| own.get(0));
        let Some(newest) = own.or_else(|| self.history.log.get(0)) else {
            return;
        };
        let oid = newest.oid.clone();
        if self.history.cursor == ListCursor::None {
            self.history.set_cursor(ListCursor::Commit(oid.clone()));
        }
        self.open_commit_at(CommitPlace::of(oid, CommitFile::First));
    }

    /// Shows the commit `rev` on the Commits side, whatever is on screen: with the diff of
    /// `file`, or of its first one. `Ctrl-o` leads back to the line it was asked for from.
    pub fn show_commit(&mut self, rev: String, file: Option<String>) {
        if !self.has_worker() {
            return;
        }
        if let Some(here) = self.current_jump_location() {
            self.jump_history.push(here);
        }
        // What the side was left at is not waited for: something else is asked for.
        self.history.again = None;
        self.frame.commits_place = None;
        self.show_tab(WindowTab::History, None);
        self.keyboard_to(FocusPane::Diff);
        self.open_commit(rev, file);
    }

    /// Opens the commit `rev` where the commits show.
    pub(crate) fn open_commit(&mut self, rev: String, file: Option<String>) {
        self.history.set_cursor(match &file {
            None => ListCursor::Commit(rev.clone()),
            Some(file) => ListCursor::File(file.clone()),
        });
        let file = file.map_or(CommitFile::First, CommitFile::Named);
        if self.history.open_oid() == Some(rev.as_str()) {
            self.history.opening = None;
            self.history.inspector_seq += 1;
            self.show_file_of_commit(file);
            return;
        }
        self.open_commit_at(CommitPlace::of(rev, file));
        if self.history.opening.is_some() {
            self.status_message = Some(LOADING_COMMIT.to_string());
        }
    }

    /// Asks for a commit, where it was read before.
    pub(crate) fn open_commit_at(&mut self, place: CommitPlace) {
        if !self.has_worker() {
            return;
        }
        let rev = place.oid.clone();
        self.history.again = None;
        self.history.opening = Some(place);
        self.history.inspector_seq += 1;
        let seq = self.history.inspector_seq;
        self.send_worker(crate::worker::WorkerReq::LoadCommitDetail {
            seq,
            rev,
            links: Box::new(self.external.links.clone()),
        });
    }

    /// The commit that was asked for is there: its files are listed under it and the one that
    /// was meant comes into the pane. A reader who went to another side is not moved: the file
    /// shows when they are back.
    fn commit_arrived(&mut self, seq: u64, detail: CommitDetail) {
        if seq != self.history.inspector_seq {
            return;
        }
        let place = self.history.opening.take();
        let mut commit = CommitInspector::new(detail);
        commit.version = seq;
        let mut file = CommitFile::First;
        if let Some(place) = place {
            commit.cursor = place.cursor.min(commit.len().saturating_sub(1));
            commit.top = place.top;
            file = place.file;
        }
        let oid = commit.detail.oid.clone();
        // A name that is no commit id (a parent named in a message) is one from here on.
        if let ListCursor::Commit(at) = &mut self.history.cursor
            && oid.starts_with(at.as_str())
        {
            at.clone_from(&oid);
        }
        self.history.inspector = Some(commit);
        if file != CommitFile::Kept {
            self.history.files_folded = false;
            self.history.every_file = false;
            self.history.folds = Folds::default();
        } else if let ListCursor::File(path) = self.history.cursor.clone() {
            self.history.list_file(&path);
        }
        let below = self.history.log.entries.iter().any(|e| e.oid == oid);
        self.history.before_open |= below;
        self.history.rows_changed();
        if self.status_message.as_deref() == Some(LOADING_COMMIT) {
            self.status_message = None;
        }
        if self.focused_rev.as_ref().is_some_and(|rev| *rev != oid) {
            // The head over the pane is of this commit from here on: the diff of the one before
            // does not stay under it until the new one has been read.
            let selected = self.selected_path.take();
            self.clear_pane();
            self.selected_path = selected;
        }
        self.show_file_of_commit(file);
    }

    /// The commit that was asked for could not be read. The one that was open before stays;
    /// where none was, it is asked for again when its side is shown or the files are reloaded.
    pub(crate) fn open_commit_failed(&mut self) {
        let failed = self.history.opening.take();
        if self.history.inspector.is_none() {
            self.history.again = failed;
        }
        self.history.rows_changed();
    }

    /// Asks once more for what could not be read of the commits on screen.
    pub(crate) fn read_failed_commit_again(&mut self) {
        let diff = self.returning_to.is_some() && self.pending_load().is_none();
        if self.tab() == WindowTab::History && (self.history.again.is_some() || diff) {
            self.frame.commits_place = self.main_place();
            self.enter_history();
        }
    }

    /// Brings `file` of the open commit into the pane, or notes it for when its side shows.
    fn show_file_of_commit(&mut self, file: CommitFile) {
        let Some(commit) = &self.history.inspector else {
            return;
        };
        let detail = &commit.detail;
        let first = || commit.paths(self.history.order).next().map(str::to_string);
        let path = match file {
            CommitFile::Kept => return,
            CommitFile::First => first(),
            CommitFile::Named(name) => {
                let found = detail.files.iter().find(|file| file.path == name);
                if found.is_none() {
                    self.status_message = Some(format!(
                        "{} does not change {name} against its first parent.",
                        detail.short_oid
                    ));
                }
                found.map(|file| file.path.clone()).or_else(first)
            }
        };
        let oid = detail.oid.clone();
        match (path, self.tab() == WindowTab::History) {
            (Some(path), true) => self.show_commit_file(&path),
            (Some(path), false) => {
                self.frame.commits_place = Some(crate::places::MainPlace::in_commit(path, oid));
            }
            (None, true) => {
                self.forget_load();
                self.clear_pane();
            }
            (None, false) => self.frame.commits_place = None,
        }
    }

    /// The diff of `path` in the open commit comes into the pane.
    pub(crate) fn show_commit_file(&mut self, path: &str) {
        let Some(oid) = self.history.open_oid().map(str::to_string) else {
            return;
        };
        self.diff_opts.expanded_gaps.clear();
        self.diff_opts.expand_all_context = false;
        self.returning_to = None;
        // The line of a symbol that was pressed is of what the pane showed until now, which can
        // be a file of the same path in another commit.
        self.clear_pending_jump();
        self.history.list_file(path);
        self.load_commit_file(path, &oid);
    }

    /// The file of the open commit whose diff is in the pane or on its way there, or could not
    /// be read.
    pub(crate) fn commit_file_shown(&self) -> Option<&str> {
        if self.tab() != WindowTab::History {
            return None;
        }
        let rev = self.history.open_oid()?;
        match self.pending_load() {
            Some(load) => (load.version() == Some(rev)).then_some(load.path.as_str()),
            None if self.focused_rev.as_deref() == Some(rev) => self.shown_path(),
            None => self.unread_file().and_then(|unread| unread.of_commit(rev)),
        }
    }

    pub(crate) fn apply_history_resp(&mut self, resp: crate::worker::WorkerResp) {
        use crate::worker::WorkerResp;
        match resp {
            WorkerResp::CommitLogLoaded {
                seq,
                append,
                query: _,
                page,
            } => self.commits_arrived(seq, append, *page),
            WorkerResp::CommitDetailLoaded { seq, detail } => self.commit_arrived(seq, *detail),
            WorkerResp::FileHistoryLoaded {
                seq, append, page, ..
            } => {
                self.file_time_arrived(seq, append, &mut Some(*page));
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

    // ----- The facts about a file ---------------------------------------------------------

    /// Another review shows: the facts about a file are read again, also those that are being
    /// read, for it can have a file of the same path.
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
        let Some(path) = self.path_now() else {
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

    /// Rebuilds the `File Info` rows from the source file in the pane and the dossier, if it
    /// is already there. The rows are the core model: the source file's own and the dossier's.
    pub(crate) fn rebuild_file_info(&mut self) {
        let facts = || match &self.file_dossier.dossier {
            Some(dossier) if Some(&dossier.path) == self.path_now().as_ref() => {
                glintdiff_core::history::dossier_rows(dossier)
            }
            _ => Vec::new(),
        };
        // The diff of a changed file on All files: what is known of its text is not read.
        if self.main_view_mode == crate::MainViewMode::Diff && self.tab() == WindowTab::Code {
            self.file_info = facts();
            return;
        }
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
        rows.extend(facts());
        self.file_info = rows;
    }

    /// Opens the row of the `File Info` tab under its cursor: a recent commit on
    /// the Commits side, or the blame gutter for the row that turns it on.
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
        self.show_commit(oid, self.shown_path().map(str::to_string));
    }
}
