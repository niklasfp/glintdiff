//! Repo View's history in the desktop app: the `Commits` navigator sub-view, the commit
//! inspector in the main pane, and the `File Info` dossier.
//!
//! The rows, their words and their order come from `glintdiff_core::history`. The File Info
//! rows are the core model (`workspace_view::file_info_rows` plus `history::dossier_rows`),
//! rebuilt when the source or the dossier changes and never in a frame. This module decides
//! only what the window draws and which worker request a key makes.

use std::borrow::Cow;

use glintdiff_core::history::{
    CommitDetail, CommitLog, CommitScope, FileDossier, FileHistory, HistoryCursor, HistorySubView,
    short_id,
};
use rune::{Cursor, El, TextEdit, Tx, col, el, row, text};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::focus_ui::Move;
use crate::frame_ui::WindowTab;
use crate::open_items::CommitPlace;
use crate::theme::GuiTheme;
use glintdiff_core::focus::FocusPane;

/// The key of the commits navigator's filter field.
pub const COMMIT_FILTER_KEY: &str = "commit-filter";
/// The key of the commits navigator's list.
pub const COMMIT_LIST_KEY: &str = "commit-list";
/// The key of the commit inspector's list.
pub const COMMIT_INSPECTOR_KEY: &str = "commit-inspector";
/// The viewport the rows of an open commit scroll in.
pub const COMMIT_SCROLL_KEY: &str = "commit-inspector-scroll";

/// What the commits navigator and the commit inspector hold.
pub struct HistoryUi {
    pub sub_view: HistorySubView,
    pub log: CommitLog,
    /// One file's history, while the current-file toggle is on.
    pub file: Option<FileHistory>,
    pub cursor: usize,
    /// The row the cursor goes to when the first page of a list that is read again is there.
    pub(crate) cursor_again: Option<usize>,
    /// The text filter typed into the navigator's field.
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
            log: CommitLog::new(CommitScope::Head),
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
        self.inspector_seq += 1;
    }

    pub fn is_commits(&self) -> bool {
        self.sub_view == HistorySubView::Commits
    }

    pub fn file_only(&self) -> bool {
        self.file.is_some()
    }

    pub fn len(&self) -> usize {
        let commits = match &self.file {
            Some(history) => history.len(),
            None => self.log.len(),
        };
        commits + usize::from(self.more_row().is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_more_row(&self, index: usize) -> bool {
        self.more_row() == Some(index)
    }

    fn more_row(&self) -> Option<usize> {
        match &self.file {
            Some(history) => {
                (history.can_load_more() || history.truncated).then_some(history.len())
            }
            None => (self.log.can_load_more() || self.log.truncated).then_some(self.log.len()),
        }
    }

    pub fn selected_oid(&self) -> Option<&str> {
        match &self.file {
            Some(history) => history.get(self.cursor).map(|entry| entry.oid.as_str()),
            None => self.log.get(self.cursor).map(|entry| entry.oid.as_str()),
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
    Open,
    Blank,
    Heading(String),
    Strong(String),
    Text(String),
    Meta(String),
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

fn build_rows(detail: &CommitDetail) -> Vec<InspectorRow> {
    let mut rows = vec![InspectorRow::Open, InspectorRow::Blank];
    rows.push(InspectorRow::Heading("Message".to_string()));
    for (index, line) in detail.message.lines().enumerate() {
        if line.trim().is_empty() {
            rows.push(InspectorRow::Blank);
        } else if index == 0 {
            rows.push(InspectorRow::Strong(line.to_string()));
        } else {
            rows.push(InspectorRow::Text(line.to_string()));
        }
    }
    if let Some(pr) = &detail.pull_request {
        rows.push(InspectorRow::Blank);
        rows.push(InspectorRow::Meta(format!("Reference {}", pr.key)));
    }
    rows.push(InspectorRow::Blank);
    rows.push(InspectorRow::Heading("Author".to_string()));
    rows.push(InspectorRow::Meta(format!(
        "{} <{}>",
        detail.author_name, detail.author_email
    )));
    rows.push(InspectorRow::Meta(
        chrono::DateTime::from_timestamp(detail.authored_at, 0)
            .map(|at| at.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default(),
    ));
    rows.push(InspectorRow::Blank);
    rows.push(InspectorRow::Heading("Parents".to_string()));
    if detail.parents.is_empty() {
        rows.push(InspectorRow::Meta("It is the first commit.".to_string()));
    } else {
        for parent in &detail.parents {
            rows.push(InspectorRow::Parent {
                oid: parent.clone(),
                short: short_id(parent),
            });
        }
    }
    if !detail.refs.is_empty() {
        rows.push(InspectorRow::Blank);
        rows.push(InspectorRow::Heading("Refs".to_string()));
        rows.push(InspectorRow::Meta(
            detail
                .refs
                .iter()
                .map(|reference| reference.name.clone())
                .collect::<Vec<_>>()
                .join("  "),
        ));
    }
    if !detail.trailers.is_empty() {
        rows.push(InspectorRow::Blank);
        rows.push(InspectorRow::Heading("Trailers".to_string()));
        for trailer in &detail.trailers {
            rows.push(InspectorRow::Meta(format!(
                "{}: {}",
                trailer.token, trailer.value
            )));
        }
    }
    rows.push(InspectorRow::Blank);
    rows.push(InspectorRow::Heading(format!(
        "Files ({})",
        detail.files.len()
    )));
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
    pub fn history_is_commits(&self) -> bool {
        self.view() == crate::WorkspaceView::Repo && self.history.is_commits()
    }

    /// `gc`: the commits of the History tab, then its branches, then the files of Code.
    pub fn toggle_history_subview(&mut self) {
        self.select_history_subview(match self.tab() {
            WindowTab::History => self.history.sub_view.toggled(),
            _ => HistorySubView::Commits,
        });
    }

    /// Shows `view`: a list of the History tab, loading what it needs, or the files of Code.
    pub fn select_history_subview(&mut self, view: HistorySubView) {
        if view == HistorySubView::Files {
            self.show_tab(WindowTab::Code, None);
            self.keyboard_to(FocusPane::Files);
            return;
        }
        if self.tab() != WindowTab::History {
            if self.history_place().list.unwrap_or(HistorySubView::Commits) != view {
                self.start_history_at(view);
            }
            self.show_tab(WindowTab::History, None);
            return;
        }
        if self.history.sub_view == view {
            return;
        }
        self.show_history_list(view);
        self.keyboard_to(FocusPane::Files);
    }

    /// The part of [`Self::select_history_subview`] that puts the list on screen.
    pub(crate) fn show_history_list(&mut self, view: HistorySubView) {
        self.history.sub_view = view;
        self.history.cursor_again = None;
        self.history.cursor = 0;
        self.history.version += 1;
        match view {
            HistorySubView::Commits => {
                self.nav_scope = crate::NavScope::AllFiles;
                self.history.file = None;
                if self.history.log.is_empty() && !self.history.log.loading {
                    self.reload_commit_log();
                }
            }
            HistorySubView::Branches => {
                self.nav_scope = crate::NavScope::AllFiles;
                self.history.file = None;
                self.history.close_commit();
                self.request_branches();
            }
            HistorySubView::Files => {}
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
        self.history.cursor = 0;
        self.clear_log_rows();
        self.reload_commit_log();
    }

    /// Drops the rows of a filter that is no longer selected, and the page after them.
    fn clear_log_rows(&mut self) {
        self.history.log.entries.clear();
        self.history.log.next = None;
        self.history.log.truncated = false;
        self.history.cursor = 0;
        self.history.version += 1;
    }

    /// Asks for the first page of the log as the filters are now.
    pub fn reload_commit_log(&mut self) {
        if !self.has_worker() {
            return;
        }
        self.history.log_head = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.context.head_oid.clone());
        self.history.log_seq += 1;
        self.history.log.loading = true;
        let seq = self.history.log_seq;
        let query = self.history.log.request();
        self.send_worker(crate::worker::WorkerReq::LoadCommitLog {
            seq,
            query: Box::new(query),
            append: false,
            rev: None,
            links: Box::new(self.external.links.clone()),
        });
    }

    /// Another review: its history is another one. Answers that are on their way are dropped.
    pub(crate) fn forget_history(&mut self) {
        let before = std::mem::take(&mut self.history);
        self.history.log_seq = before.log_seq + 1;
        self.history.file_seq = before.file_seq + 1;
        self.history.inspector_seq = before.inspector_seq + 1;
        self.history.version = before.version + 1;
    }

    /// Asks for the next page of the log.
    pub fn load_more_commits(&mut self) {
        let Some(query) = self.history.log.more() else {
            return;
        };
        self.history.log_seq += 1;
        self.history.log.loading = true;
        let seq = self.history.log_seq;
        self.send_worker(crate::worker::WorkerReq::LoadCommitLog {
            seq,
            query: Box::new(query),
            append: true,
            rev: None,
            links: Box::new(self.external.links.clone()),
        });
    }

    pub fn history_cycle_scope(&mut self) {
        self.history.log.query.scope = self.history.log.query.scope.cycled();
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

    /// `Enter` on the navigator's row.
    pub fn history_activate(&mut self) {
        if self.history.is_more_row(self.history.cursor) {
            match &mut self.history.file {
                Some(history) => {
                    if let Some(cursor) = history.more() {
                        let path = history.path.clone();
                        self.request_file_history(path, Some(cursor), true);
                    }
                }
                None => self.load_more_commits(),
            }
            return;
        }
        let Some(oid) = self.history.selected_oid().map(str::to_string) else {
            return;
        };
        self.open_commit(oid);
    }

    /// Opens a commit in the inspector.
    pub fn open_commit(&mut self, rev: String) {
        self.open_commit_at(CommitPlace {
            oid: rev,
            cursor: 0,
            top: None,
        });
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
        self.status_message = Some("Loading the commit…".to_string());
    }

    /// The selected row of the commit inspector asks for its commit's diff.
    pub fn commit_inspector_activate(&mut self) {
        let Some(inspector) = &self.history.inspector else {
            return;
        };
        if matches!(inspector.get(inspector.cursor), Some(InspectorRow::Open)) {
            self.commit_open_in_review();
            return;
        }
        if let Some(oid) = match inspector.get(inspector.cursor) {
            Some(InspectorRow::Parent { oid, .. }) => Some(oid.clone()),
            _ => None,
        } {
            self.open_commit(oid);
            return;
        }
        let index = match inspector.get(inspector.cursor) {
            Some(InspectorRow::File(index)) => *index,
            _ => return,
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
        self.switching_review = true;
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

    /// Moves the history surfaces' cursors for a key, when one of them has the keyboard.
    pub fn history_move(&mut self, step: Move, tx: &mut Tx) -> bool {
        let on_inspector =
            self.focused_pane() == FocusPane::Diff && self.history.inspector.is_some();
        let on_list = self.focused_pane() == FocusPane::Files && self.history_is_commits();
        if !on_inspector && !on_list {
            return false;
        }
        if on_inspector {
            let Some(inspector) = &mut self.history.inspector else {
                return false;
            };
            match step {
                Move::Down => inspector.move_cursor(1),
                Move::Up => inspector.move_cursor(-1),
                Move::Top => inspector.cursor = 0,
                Move::Bottom => inspector.cursor = inspector.len().saturating_sub(1),
                Move::HalfPageDown | Move::PageDown => inspector.move_cursor(10),
                Move::HalfPageUp | Move::PageUp => inspector.move_cursor(-10),
                Move::Activate => self.commit_inspector_activate(),
                Move::Left | Move::Right => return false,
            }
            let index = self.history.inspector.as_ref().map_or(0, |i| i.cursor);
            tx.scroll_into_view_in(COMMIT_SCROLL_KEY, format!("commit-line-{index}"));
            self.frame.commit_was_moved();
            return true;
        }
        let page = self.history.list_in_view.len().max(1);
        match step {
            Move::Down => self.history.move_cursor(1),
            Move::Up => self.history.move_cursor(-1),
            Move::Top => self.history.cursor = 0,
            Move::Bottom => self.history.cursor = self.history.len().saturating_sub(1),
            Move::HalfPageDown | Move::PageDown => self.history.move_cursor(page as isize),
            Move::HalfPageUp | Move::PageUp => self.history.move_cursor(-(page as isize)),
            Move::Activate => self.history_activate(),
            Move::Left | Move::Right => return false,
        }
        let key = self.history_row_key(self.history.cursor);
        tx.scroll_into_view_in(crate::focus_ui::NAV_SCROLL_KEY, key);
        true
    }

    /// The key a row of the commits list is drawn with.
    pub fn history_row_key(&self, index: usize) -> String {
        if self.history.is_more_row(index) {
            return "commit-more".to_string();
        }
        if self.history.file_only() {
            return self
                .history
                .file
                .as_ref()
                .and_then(|history| history.get(index))
                .map_or_else(
                    || format!("commit-row-{index}"),
                    |entry| format!("commit-{}", entry.oid),
                );
        }
        self.history.log.get(index).map_or_else(
            || format!("commit-row-{index}"),
            |entry| format!("commit-{}", entry.oid),
        )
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
        let browsed = self.browse_ref().map(|browse| browse.rev.clone());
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
            rev: browsed,
            links: Box::new(self.external.links.clone()),
        });
    }

    /// The commit the facts about a file are read at.
    fn dossier_head(&self) -> Option<String> {
        let head = || self.workspace.as_ref()?.context.head_oid.clone();
        let browsed = self.browse_ref().map(|browse| browse.rev.clone());
        browsed.or_else(head)
    }

    pub(crate) fn apply_history_resp(&mut self, resp: crate::worker::WorkerResp) {
        use crate::worker::WorkerResp;
        match resp {
            WorkerResp::CommitLogLoaded {
                seq,
                append,
                query,
                page,
            } => {
                if seq != self.history.log_seq {
                    return;
                }
                if !self.history.log.query.same_filters(&query) {
                    self.history.log.loading = false;
                    return;
                }
                self.history.log.loading = false;
                if append {
                    self.history.log.append(*page);
                } else {
                    self.history.log.replace(*page);
                    if self.history.file.is_none() {
                        self.history.cursor = self.history.cursor_again.take().unwrap_or(0);
                    }
                }
                self.clamp_history_cursor();
                self.history.version += 1;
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
                // One that is opened again leaves the keyboard in the pane that has it.
                if place.is_none_or(|place| place.top.is_none()) {
                    self.keyboard_to(FocusPane::Diff);
                }
                self.status_message = None;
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
                    self.history.cursor = self.history.cursor_again.take().unwrap_or(0);
                }
                self.clamp_history_cursor();
                self.history.version += 1;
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
            && Some(&dossier.path) == self.path_now().as_ref()
        {
            rows.extend(glintdiff_core::history::dossier_rows(dossier));
        }
        self.file_info = rows;
    }

    /// Puts the commits list's cursor on the row of `oid`.
    pub fn history_cursor_to_oid(&mut self, oid: &str) {
        if self.history.file_only() {
            if let Some(history) = &self.history.file
                && let Some(index) = history.entries.iter().position(|entry| entry.oid == oid)
            {
                self.history.cursor = index;
            }
        } else if let Some(index) = self
            .history
            .log
            .entries
            .iter()
            .position(|entry| entry.oid == oid)
        {
            self.history.cursor = index;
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
            self.start_history_at(HistorySubView::Commits);
        }
        self.select_history_subview(HistorySubView::Commits);
        self.history.file = Some(FileHistory::new(path.clone()));
        self.history.cursor = 0;
        self.history.cursor_again = None;
        self.history.version += 1;
        self.keyboard_to(FocusPane::Files);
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

pub(crate) fn pill(
    id: &'static str,
    label: String,
    active: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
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
}

/// The two lists of the History tab, at the start of the row above either of them.
pub(crate) fn list_pills(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let lists = [
        ("hist-commits", "Commits", HistorySubView::Commits),
        ("hist-branches", "Branches", HistorySubView::Branches),
    ];
    row()
        .w_full()
        .gap(4.0)
        .center_y()
        .children(lists.map(|(id, label, list)| {
            pill(
                id,
                label.to_string(),
                s.history.sub_view == list,
                theme,
                kit,
            )
            .on_press(move |st: &mut AppState| st.select_history_subview(list))
        }))
        .child(el().grow(1.0))
}

/// The `Commits` navigator: a filter line and the commits in view.
pub fn render_navigator(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let pill = |id: &'static str, label: String, active: bool| pill(id, label, active, theme, kit);
    let subview = list_pills(s, theme, kit)
        .child(
            pill(
                "hist-merges",
                if s.history.log.query.hide_merges {
                    "no merges".to_string()
                } else {
                    "merges".to_string()
                },
                s.history.log.query.hide_merges,
            )
            .on_press(|st: &mut AppState| st.history_toggle_merges()),
        )
        .child(
            pill("hist-file", "file".to_string(), s.history.file_only())
                .on_press(|st: &mut AppState| st.history_toggle_file()),
        );
    // The scope takes a line of its own: a long branch name is cut there, not under the
    // pills beside it.
    let scope = row().w_full().min_w(0.0).clip_rounded(0.0).child(
        pill("hist-scope", scope_label(s), false)
            .grow(1.0)
            .min_w(0.0)
            .truncate()
            .on_press(|st: &mut AppState| st.history_cycle_scope()),
    );

    let filter = TextInput::new(&s.history.filter)
        .label("Commit filter")
        .placeholder("Filter by author or message…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.history.filter)
        .on_change(|_: &mut AppState, _: &mut Tx| {})
        .on_submit(|st: &mut AppState, tx: &mut Tx| {
            st.apply_commit_filter();
            tx.focus_when_shown(crate::focus_ui::NAV_PANE_KEY, false);
        })
        .on_key(|st: &mut AppState, e: &rune::KeyEvent, tx: &mut Tx| {
            if e.key == rune::Key::Escape {
                st.apply_commit_filter();
                tx.focus_when_shown(crate::focus_ui::NAV_PANE_KEY, false);
                return true;
            }
            false
        })
        .build(kit);

    let header = col()
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(subview)
        .child(scope)
        .child(col().key(COMMIT_FILTER_KEY).w_full().child(filter));

    let list = if s.history.is_empty() {
        col().w_full().padding(8.0).child(
            text(if s.history.log.loading {
                "Loading commits..."
            } else {
                "No commits match."
            })
            .font(theme.small(kit))
            .color(theme.muted),
        )
    } else {
        let estimate = theme.fonts.small.line_height * 2.0 + 14.0;
        let len = s.history.len();
        let cursor = s.history.cursor;
        let file_only = s.history.file_only();
        let (theme, kit) = (theme.clone(), kit.clone());
        col()
            .key(COMMIT_LIST_KEY)
            .w_full()
            .padding(6.0)
            .gap(2.0)
            .growth(crate::views::rows_land_at_once())
            .virtual_rows(
                len,
                estimate,
                move |st: &AppState, index| {
                    let key = if st.history.is_more_row(index) {
                        "commit-more".to_string()
                    } else if file_only {
                        st.history
                            .file
                            .as_ref()
                            .and_then(|history| history.get(index))
                            .map_or_else(
                                || format!("commit-row-{index}"),
                                |e| format!("commit-{}", e.oid),
                            )
                    } else {
                        st.history.log.get(index).map_or_else(
                            || format!("commit-row-{index}"),
                            |e| format!("commit-{}", e.oid),
                        )
                    };
                    Cow::Owned(key)
                },
                move |st: &AppState, index| {
                    commit_row_el(st, index, cursor, file_only, &theme, &kit)
                },
            )
            .virtual_rows_version(s.list_version(s.history.version))
            .no_scroll_anchor()
            .on_visible_rows(|st: &mut AppState, in_view| {
                st.history.list_in_view = in_view;
                false
            })
    };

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
    crate::focus_ui::pane_region(pane, FocusPane::Files, "Commit list", s, theme)
}

/// What the log's scope is called: the review's branch for its head, or the scope's name.
fn scope_label(s: &AppState) -> String {
    match &s.history.log.query.scope {
        glintdiff_core::history::CommitScope::Head => s
            .workspace
            .as_ref()
            .map(|ws| {
                glintdiff_core::pull_request::review_branch(
                    &ws.context,
                    s.external.pull_request.as_ref(),
                )
                .to_string()
            })
            .unwrap_or_else(|| "HEAD".to_string()),
        scope => scope.label(),
    }
}

fn commit_row_el(
    s: &AppState,
    index: usize,
    cursor: usize,
    file_only: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    if s.history.is_more_row(index) {
        let sentence = if file_only && !s.history.file.as_ref().is_some_and(|h| h.can_load_more()) {
            "More commits touch this file than are shown."
        } else {
            "Load more commits…"
        };
        let selected = index == cursor && s.focused_pane() == FocusPane::Files;
        let row = text(sentence)
            .key("commit-more")
            .w_full()
            .px(8.0)
            .py(5.0)
            .font(theme.small(kit))
            .color(theme.info)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState| {
                // A press does what `Enter` does on the row: the file's history appends to
                // the file's history, the log to the log. A row of a list that has since
                // changed is not the load-more row any more and does nothing.
                if st.history.is_more_row(index) {
                    st.history.cursor = index;
                    st.history_activate();
                }
            });
        return if selected {
            row.fill(theme.selected_bg).border(1.0, theme.border_focus)
        } else {
            row
        };
    }
    let (oid, short_oid, subject, pr, refs) = if file_only {
        let Some(entry) = s
            .history
            .file
            .as_ref()
            .and_then(|history| history.get(index))
        else {
            return el();
        };
        (
            entry.oid.clone(),
            entry.short_oid.clone(),
            entry.subject.clone(),
            entry.pull_request.clone(),
            Vec::new(),
        )
    } else {
        let Some(entry) = s.history.log.get(index) else {
            return el();
        };
        (
            entry.oid.clone(),
            entry.short_oid.clone(),
            entry.subject.clone(),
            entry.pull_request.clone(),
            entry.refs.clone(),
        )
    };
    let selected = index == cursor && s.focused_pane() == FocusPane::Files;
    // The subject takes the first line; the id, the refs and the pull request the second, so
    // neither is cut to make room for the other.
    let mut meta = row().w_full().gap(6.0).center_y().child(
        text(short_oid)
            .font(theme.mono_small(kit))
            .color(theme.muted),
    );
    if file_only
        && let Some(entry) = s
            .history
            .file
            .as_ref()
            .and_then(|history| history.get(index))
        && let Some(old) = &entry.old_path
    {
        meta = meta.child(
            text(format!("{old} → {}", entry.path))
                .font(theme.mono_small(kit))
                .color(theme.muted),
        );
    }
    if let Some(pr) = pr {
        meta = meta.child(
            crate::links_ui::link_label(pr.key, pr.url.as_deref(), theme)
                .key(format!("commit-pr-{oid}")),
        );
    }
    if let Some(first) = refs.first() {
        meta = meta.child(
            col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                text(first.name.clone())
                    .truncate()
                    .font(theme.mono_small(kit))
                    .color(theme.info),
            ),
        );
    }
    let row = col()
        .key(format!("commit-row-{index}"))
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(2.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.history_cursor_to_oid(&oid);
            st.open_commit(oid.clone());
        })
        .child(
            crate::links_ui::linked_text(s, &subject, theme)
                .w_full()
                .truncate()
                .font(theme.small(kit))
                .color(theme.ink),
        )
        .child(meta);
    if selected {
        row.fill(theme.selected_bg).border(1.0, theme.border_focus)
    } else {
        row
    }
}

/// The commit inspector in the main pane.
pub fn render_inspector(s: &AppState, theme: &GuiTheme, kit: &Kit, _syn: &SyntaxTheme) -> El {
    let Some(inspector) = &s.history.inspector else {
        return el();
    };
    let header = row()
        .key("commit-header")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
        .child(
            text(inspector.detail.short_oid.clone())
                .font(theme.mono(kit))
                .color(theme.muted),
        )
        .child(
            text(inspector.detail.subject.clone())
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        );

    let estimate = theme.fonts.small.line_height + 10.0;
    let into = s.frame.commit_scroll.clone();
    let len = inspector.len();
    let cursor = inspector.cursor;
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let list = col()
        .key(COMMIT_INSPECTOR_KEY)
        .w_full()
        .padding(10.0)
        .gap(2.0)
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            len,
            estimate,
            move |_: &AppState, index| Cow::Owned(format!("commit-line-{index}")),
            move |st: &AppState, index| inspector_row_el(st, index, cursor, &row_theme, &row_kit),
        )
        .virtual_rows_version(s.list_version(inspector.version))
        .on_visible_rows(|st: &mut AppState, in_view| {
            st.history.inspector_in_view = in_view;
            false
        });

    let pane = col()
        .key(crate::focus_ui::MAIN_PANE_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme.bg)
        .child(header)
        .child(
            kit.scroll_bar(
                col()
                    .key(COMMIT_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(Default::default())
                    .on_scroll_offset(move |pos| into.set(pos))
                    .child(list),
            ),
        );
    crate::focus_ui::pane_region(pane, FocusPane::Diff, "Commit", s, theme)
}

fn inspector_row_el(s: &AppState, index: usize, cursor: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(inspector) = &s.history.inspector else {
        return el();
    };
    let Some(row_content) = inspector.get(index) else {
        return el();
    };
    let selected = index == cursor;
    let base = match row_content {
        InspectorRow::Open => row()
            .key("commit-open-review")
            .w_full()
            .px(6.0)
            .py(5.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState| st.commit_open_in_review())
            .child(
                text("▸ Open commit in Changes")
                    .font(theme.ui_semibold(kit))
                    .color(theme.accent),
            ),
        InspectorRow::Blank => el().h(theme.fonts.small.line_height * 0.6),
        InspectorRow::Heading(value) => text(value.clone())
            .w_full()
            .px(6.0)
            .py(4.0)
            .font(theme.section_heading(kit))
            .color(theme.ink_secondary),
        // The padding is the row's, so that the text wraps at the room it has left.
        InspectorRow::Strong(value) => row().w_full().px(6.0).child(
            crate::links_ui::linked_text(s, value, theme)
                .wrap()
                .grow(1.0)
                .min_w(0.0)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        ),
        InspectorRow::Text(value) | InspectorRow::Meta(value) => {
            row().w_full().px(6.0).py(2.0).child(
                crate::links_ui::linked_text(s, value, theme)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0)
                    .font(theme.small(kit))
                    .color(theme.ink),
            )
        }
        InspectorRow::Note(value) => text(value.clone())
            .wrap()
            .w_full()
            .px(6.0)
            .py(2.0)
            .font(theme.small(kit))
            .color(theme.warn),
        InspectorRow::File(file_index) => {
            let Some(file) = inspector.detail.files.get(*file_index) else {
                return el();
            };
            let key = format!("commit-file-{}", file.path);
            let path = file.path.clone();
            let rev = inspector.detail.oid.clone();
            text(format!(
                "{} {}   +{} -{}",
                file.kind.badge(),
                file.path,
                file.additions,
                file.deletions
            ))
            .key(key)
            .w_full()
            .px(6.0)
            .py(5.0)
            .radius(4.0)
            .font(theme.mono_small(kit))
            .color(theme.ink)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState| {
                st.open_commit_in_review_at(rev.clone(), Some(path.clone()));
            })
        }
        InspectorRow::Parent { oid, short } => {
            let oid = oid.clone();
            text(format!("Parent {short}   Enter"))
                .key(format!("commit-parent-{short}"))
                .w_full()
                .px(6.0)
                .py(5.0)
                .radius(4.0)
                .font(theme.mono_small(kit))
                .color(theme.ink)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.open_commit(oid.clone()))
        }
    };
    if selected && !matches!(row_content, InspectorRow::Open) {
        base.fill(theme.selected_bg).border(1.0, theme.border_focus)
    } else {
        base
    }
}

/// Focuses the commits filter field, as `f` does.
pub fn focus_filter(tx: &mut Tx) {
    tx.focus_when_shown(COMMIT_FILTER_KEY, false);
}
