//! The Commits side of Code: the commits of what is open in the list on the left, with the
//! files of the open one under it, and the diff of one of them in the main pane.
//!
//! The list has the commits the review is made of, newest first, and at its end, folded away,
//! the ones they build on ([`CommitList`]); the core tells them apart. The main pane is the one
//! of the changes with the head of the commit over it, which says that this is one commit and
//! which. Nothing here changes which review is open: a commit is read, never reviewed.
//!
//! What is listed and asked for is in `history_ui.rs`, the review's own file that waits
//! meanwhile in `parked_pane.rs`; this module lays the side out, draws it and has its keys.

use std::borrow::Cow;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::{FileChangeKind, FileChangeStat, FlatTreeRow};
use glintdiff_core::refs::BrowseRef;
use glintdiff_core::store::DiffSide;
use rune::{Cursor, El, Key, KeyEvent, TextStyle, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::focus_ui::{MAIN_PANE_EMPTY_KEY, Move, NAV_PANE_KEY, NAV_SCROLL_KEY, pane_region};
use crate::frame_ui::{Panes, WindowTab, fit_panes};
use crate::history_ui::{
    COMMIT_FILTER_KEY, COMMIT_INSPECTOR_KEY, COMMIT_LIST_KEY, COMMIT_SCROLL_KEY, CommitFile,
    CommitInspector, HistoryUi, InspectorRow,
};
use crate::open_items::CommitPlace;
use crate::pane_line::PaneLine;
use crate::places::MainPlace;
use crate::rows::NavRow;
use crate::theme::GuiTheme;
use crate::views::{TREE_STEP, cut_part, folder_row, group_heading, name_and_folder};
use crate::{AppState, NavViewMode};

/// The message of the open commit, beside its diff.
pub const COMMIT_PANE_KEY: &str = "commit-pane";
/// The head of the commit over its diff.
pub const COMMIT_HEAD_KEY: &str = "commit-head";
/// Goes back to what the review shows.
pub const BACK_TO_REVIEW_KEY: &str = "btn-back-to-review";
/// Shows the message of the commit beside its diff.
pub const COMMIT_MESSAGE_KEY: &str = "commit-message";
/// Reads the files of the commit.
pub const COMMIT_BROWSE_KEY: &str = "commit-browse";

pub(crate) const COMMIT_WIDTH: f32 = 380.0;
pub(crate) const MIN_COMMIT_WIDTH: f32 = 300.0;
pub(crate) const MAX_COMMIT_WIDTH: f32 = 760.0;
/// How many rows the files of a commit take at first: the next commit is never further away than
/// that, however much this one changes.
const FILES_AT_FIRST: usize = 15;
/// How far the files of a commit stand in from it.
const FILE_INDENT: f32 = 14.0;

/// The row of the list the cursor is on: by what it is of, so it stays there when rows come
/// and go above it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum ListCursor {
    #[default]
    None,
    Commit(String),
    /// A file of the open commit.
    File(String),
    /// A folder of its files, by its path.
    Folder(String),
    Group(TriageBucket),
    /// What stands for the commits that are not read yet, of its own or of the ones below.
    More {
        own: bool,
    },
    /// What stands for the files of the open commit that are not listed yet.
    MoreFiles,
    /// The heading over the commits it builds on.
    Before,
}

/// A row of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommitRow {
    /// Commit `at` of its own ones or of the ones below.
    Commit {
        own: bool,
        at: usize,
    },
    /// The open commit, where the list does not have it: a filter leaves it out, or it is
    /// further down than was read.
    Pinned,
    /// A file the open commit changes, or a group or folder of them, by its place in
    /// [`CommitList::files`].
    Changed(usize),
    /// How many more files it changes than are listed.
    MoreFiles(usize),
    Note(&'static str),
    More {
        own: bool,
    },
    BeforeHeading,
}

/// The rows of the list, made when something they are made from changes and never in a frame.
#[derive(Debug, Default)]
pub struct CommitList {
    /// Each row, and what the cursor is on when it is there. A note has no cursor.
    rows: Vec<(CommitRow, ListCursor)>,
    /// The files of the open commit that are listed, in their order, with the groups or folders
    /// they are in.
    files: Vec<NavRow>,
}

impl CommitList {
    pub(crate) fn of(history: &HistoryUi) -> Self {
        let mut list = Self::default();
        let own = history.own.as_ref();
        let own_len = own.map_or(0, |own| own.len());
        // The ones below are not shown before it is known which are its own.
        if own.is_some_and(|own| own.is_empty() && own.loading) {
            return list;
        }
        let below = &history.log;
        let filtered = below.query.filters_text() && own.is_some();
        for at in 0..own_len {
            list.push_commit(history, true, at);
        }
        if own.is_some_and(|own| own.can_load_more() || own.truncated) {
            list.push(
                CommitRow::More { own: true },
                ListCursor::More { own: true },
            );
        }
        let has_below = !below.is_empty() || below.loading;
        let headed = own_len > 0 || filtered;
        if headed && has_below {
            if own_len == 0 {
                list.note("No commit of its own matches the filter.");
            }
            list.push(CommitRow::BeforeHeading, ListCursor::Before);
        }
        if !headed || history.before_open {
            for at in 0..below.len() {
                list.push_commit(history, false, at);
            }
            if below.can_load_more() || below.truncated {
                let row = CommitRow::More { own: false };
                list.push(row, ListCursor::More { own: false });
            }
        }
        // While the first page is on its way the open commit may still be in it.
        let being_read = below.is_empty() && below.loading;
        if let Some(open) = history.open_oid()
            && !list.rows.is_empty()
            && !being_read
            && history.entry_of(open).is_none()
        {
            let commits = std::mem::take(&mut list.rows);
            list.push(CommitRow::Pinned, ListCursor::Commit(open.to_string()));
            list.push_files(history);
            list.rows.extend(commits);
        }
        list
    }

    fn push(&mut self, row: CommitRow, cursor: ListCursor) {
        self.rows.push((row, cursor));
    }

    fn note(&mut self, said: &'static str) {
        self.push(CommitRow::Note(said), ListCursor::None);
    }

    fn push_commit(&mut self, history: &HistoryUi, own: bool, at: usize) {
        let Some(entry) = history.listed(own, at) else {
            return;
        };
        let row = CommitRow::Commit { own, at };
        self.push(row, ListCursor::Commit(entry.oid.clone()));
        if history.open_oid() == Some(entry.oid.as_str()) {
            self.push_files(history);
        }
    }

    fn push_files(&mut self, history: &HistoryUi) {
        let Some(commit) = history.inspector.as_ref().filter(|_| !history.files_folded) else {
            return;
        };
        let files = &commit.detail.files;
        self.files = commit.file_rows(history.order, &history.folds);
        if !history.every_file && self.files.len() > FILES_AT_FIRST + 1 {
            self.files.truncate(FILES_AT_FIRST);
            // A heading does not stand without the first of its files.
            let is_open_heading =
                |row: &NavRow| row.entry().is_none() && row.folded_away().is_none();
            while self.files.len() > 1 && self.files.last().is_some_and(is_open_heading) {
                self.files.pop();
            }
        }
        let mut listed = 0;
        for at in 0..self.files.len() {
            let row = &self.files[at];
            listed += match row.entry() {
                Some(_) => 1,
                None => row.folded_away().unwrap_or(0),
            };
            let cursor = match row {
                NavRow::Bucket { bucket, .. } => ListCursor::Group(*bucket),
                NavRow::Tree {
                    row: FlatTreeRow::Dir { dir_path, .. },
                    ..
                } => ListCursor::Folder(dir_path.clone()),
                NavRow::Entry { .. } | NavRow::Tree { .. } => {
                    let file = row.entry().and_then(|at| files.get(at));
                    file.map_or(ListCursor::None, |file| ListCursor::File(file.path.clone()))
                }
            };
            self.push(CommitRow::Changed(at), cursor);
        }
        if listed < files.len() {
            let more = CommitRow::MoreFiles(files.len() - listed);
            self.push(more, ListCursor::MoreFiles);
        } else if commit.detail.files_truncated {
            self.note("It changes more files than are listed.");
        } else if commit.detail.files.is_empty() {
            self.note(NO_FILES);
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(crate) fn get(&self, at: usize) -> Option<CommitRow> {
        self.rows.get(at).map(|(row, _)| *row)
    }

    /// The row of a file, a group or a folder that [`CommitRow::Changed`] names.
    fn changed(&self, at: usize) -> Option<&NavRow> {
        self.files.get(at)
    }

    /// The row that the one at `at`, of the files of the open commit, is under: its folder or
    /// group, else the commit.
    fn above(&self, at: usize) -> Option<usize> {
        let changed = match self.get(at)? {
            CommitRow::Changed(row) => self.changed(row),
            _ => None,
        };
        if let Some(NavRow::Tree {
            row:
                FlatTreeRow::Dir {
                    parent_dir: Some(folder),
                    ..
                }
                | FlatTreeRow::File {
                    parent_dir: Some(folder),
                    ..
                },
            ..
        }) = changed
        {
            return self.position(&ListCursor::Folder(folder.clone()));
        }
        let of_group = matches!(changed, Some(NavRow::Entry { .. }));
        self.rows[..at].iter().rposition(|(_, row)| match row {
            ListCursor::Commit(_) => true,
            ListCursor::Group(_) => of_group,
            _ => false,
        })
    }

    pub(crate) fn position(&self, cursor: &ListCursor) -> Option<usize> {
        if *cursor == ListCursor::None {
            return None;
        }
        self.rows.iter().position(|(_, at)| at == cursor)
    }

    /// What the cursor is on when it is on row `at`.
    pub(crate) fn cursor_at(&self, at: usize) -> ListCursor {
        self.rows
            .get(at)
            .map(|(_, at)| at.clone())
            .unwrap_or_default()
    }

    /// The row nearest to `at` that the cursor can be on: the next one, or else the last
    /// before it.
    pub(crate) fn nearest(&self, at: usize) -> usize {
        let at = at.min(self.rows.len().saturating_sub(1));
        self.step(at, 0)
    }

    /// The row the cursor is on after `delta` rows from `at`. It passes over a note.
    fn step(&self, at: usize, delta: isize) -> usize {
        let last = self.rows.len().saturating_sub(1);
        let to = at.saturating_add_signed(delta).min(last);
        let rests = |at: &usize| self.rows[*at].1 != ListCursor::None;
        if self.rows.is_empty() {
            return 0;
        }
        let down = (to..=last).find(rests);
        let up = (0..=to).rev().find(rests);
        match delta < 0 {
            true => up.or(down),
            false => down.or(up),
        }
        .unwrap_or(at)
    }

    fn key(&self, at: usize) -> String {
        match self.rows.get(at) {
            Some((row, cursor)) => match (row, cursor) {
                (_, ListCursor::Commit(oid)) => format!("commit-{oid}"),
                (_, ListCursor::File(path)) => format!("commit-file-{path}"),
                (_, ListCursor::Folder(path)) => format!("commit-folder-{path}"),
                (_, ListCursor::Group(group)) => format!("commit-group-{}", group.label()),
                (_, ListCursor::More { own: true }) => "commit-more-own".to_string(),
                (_, ListCursor::More { own: false }) => "commit-more".to_string(),
                (_, ListCursor::MoreFiles) => "commit-more-files".to_string(),
                (_, ListCursor::Before) => "commits-before".to_string(),
                (CommitRow::Note(said), _) => format!("commit-note-{said}"),
                (_, ListCursor::None) => format!("commit-row-{at}"),
            },
            None => format!("commit-row-{at}"),
        }
    }
}

const NO_FILES: &str = "It changes no files.";

/// Why something of the review does nothing on the diff of a commit.
const ONLY_READ: &str = "This is one commit, to read. Press \\ for the file in the review.";

impl AppState {
    // ----- The layout ---------------------------------------------------------------------

    /// Which panes of the side fit in `room` points: the list and the message of the commit
    /// beside its diff.
    pub(crate) fn commit_panes(&self, room: f32) -> Panes {
        let message = self.history.message_open && self.history.inspector.is_some();
        fit_panes(
            room,
            self.nav_open.then_some(self.nav_width),
            message.then_some(self.frame.commit_width.unwrap_or(COMMIT_WIDTH)),
            self.frame.list_brought_out,
        )
    }

    /// Whether the message of the open commit is on screen.
    pub(crate) fn message_shown(&self) -> bool {
        self.tab() == WindowTab::History && self.panes().panel.is_some()
    }

    /// `i`: the message, the trailers and the parents of the open commit beside its diff.
    pub fn toggle_commit_message(&mut self) {
        if self.history.inspector.is_none() {
            self.status_message = Some("No commit is open.".to_string());
            return;
        }
        if self.message_shown() {
            self.history.message_open = false;
        } else {
            self.history.message_open = true;
            self.frame.list_brought_out = false;
        }
        self.settle_focus();
    }

    /// Whether the pane is the diff of one commit, which is read and not reviewed.
    pub(crate) fn reads_commit(&self) -> bool {
        self.tab() == WindowTab::History
    }

    /// Says why an action on the review does nothing on the diff of a commit. Returns whether
    /// it does nothing.
    pub(crate) fn refuses_on_commit(&mut self) -> bool {
        let refused = self.reads_commit();
        if refused {
            self.status_message = Some(ONLY_READ.to_string());
        }
        refused
    }

    // ----- What can be done with a commit -------------------------------------------------

    /// The commit a key is for: the one under the cursor of the list while that has the
    /// keyboard, else the open one.
    fn commit_for_key(&self) -> Option<String> {
        match &self.history.cursor {
            ListCursor::Commit(oid) if self.list_has_keyboard() => Some(oid.clone()),
            _ => self.history.open_oid().map(str::to_string),
        }
    }

    /// `b` on a commit: reads the files of the repository as it has them.
    pub fn browse_commit(&mut self, oid: &str) {
        self.browse_version(BrowseRef::of_commit(oid));
    }

    /// `o` on the diff of a commit: the whole file as that commit has it, on All files.
    pub(crate) fn read_file_of_commit(&mut self, path: &str) {
        let Some(commit) = &self.history.inspector else {
            return;
        };
        let deleted =
            |file: &&FileChangeStat| file.path == path && file.kind == FileChangeKind::Deleted;
        if commit.detail.files.iter().any(|file| deleted(&file)) {
            self.status_message = Some(format!("{path} was deleted by this commit."));
            return;
        }
        let rev = commit.detail.oid.clone();
        let line = self.cursor_line_on_disk().unwrap_or(1);
        if let Some(here) = self.current_jump_location() {
            self.jump_history.push(here);
        }
        self.leave_commits_for_files();
        self.main_view_mode = crate::MainViewMode::Source;
        self.keyboard_to(FocusPane::Diff);
        self.jumps_to_version();
        self.open_repo_file_at_rev(path, &rev, line);
    }

    /// Goes back to a line of what the commit `rev` changed in the file at `path`.
    pub(crate) fn return_to_commit_line(
        &mut self,
        rev: String,
        path: String,
        side: DiffSide,
        line: u32,
    ) {
        let open = self.history.open_oid() == Some(rev.as_str());
        let mut place = MainPlace::in_commit(path.clone(), rev.clone());
        place.side = side;
        place.line = line;
        // What the side was left at, or was on its way to, is not waited for.
        self.history.again = None;
        self.history.opening = None;
        self.history.inspector_seq += 1;
        if self.tab() == WindowTab::History {
            self.open_place(place);
        } else {
            self.frame.commits_place = Some(place);
            self.show_tab(WindowTab::History, None);
        }
        self.keyboard_to(FocusPane::Diff);
        self.history.files_folded = false;
        self.history.list_file(&path);
        self.history.set_cursor(ListCursor::File(path));
        self.history.rows_changed();
        if !open {
            self.open_commit_at(CommitPlace::of(rev, CommitFile::Kept));
        }
    }

    /// Unfolds the commits it builds on, or folds them away.
    pub(crate) fn toggle_before(&mut self) {
        self.history.before_open = !self.history.before_open;
        self.history.rows_changed();
    }

    fn fold_files(&mut self, folded: bool) {
        self.history.files_folded = folded;
        self.history.rows_changed();
    }

    /// Lists every file of the open commit, with the cursor on the first row that was left out
    /// where it was on the one that stood for them.
    pub(crate) fn list_every_file(&mut self) {
        let left_out = self.history.list().position(&ListCursor::MoreFiles);
        self.history.every_file = true;
        if let Some(at) = left_out
            && self.history.cursor == ListCursor::MoreFiles
        {
            self.history.cursor = CommitList::of(&self.history).cursor_at(at);
        }
        self.history.rows_changed();
    }

    /// Opens or closes a group or a folder of the files of the open commit.
    fn toggle_heading(&mut self, heading: &ListCursor) {
        let folds = &mut self.history.folds;
        match heading {
            ListCursor::Group(group) => {
                if !folds.groups.remove(group) {
                    folds.groups.insert(*group);
                }
            }
            ListCursor::Folder(folder) => {
                if !folds.folders.remove(folder) {
                    folds.folders.insert(folder.clone());
                }
            }
            _ => return,
        }
        self.history.rows_changed();
    }

    /// Lists the files of a commit in the order `order`. The file in the pane stays listed.
    pub(crate) fn set_commit_order(&mut self, order: NavViewMode) {
        let shown = self.commit_file_shown().map(str::to_string);
        let open = self.history.open_oid().map(str::to_string);
        self.history.order = order;
        self.history.version += 1;
        if matches!(
            self.history.cursor,
            ListCursor::Group(_) | ListCursor::Folder(_) | ListCursor::MoreFiles
        ) {
            // What it was on is a row of the order before.
            let file = shown.clone().map(ListCursor::File);
            let commit = open.map(ListCursor::Commit);
            self.history.cursor = file.or(commit).unwrap_or_default();
        }
        if let Some(path) = shown {
            self.history.list_file(&path);
        }
        self.history.rows_changed();
        self.frame.bring_commit_list();
    }

    /// A press on a commit opens it with its files. A press on the open one folds them away,
    /// or shows them again.
    pub(crate) fn press_commit(&mut self, oid: &str) {
        self.history.set_cursor(ListCursor::Commit(oid.to_string()));
        if self.history.open_oid() == Some(oid) && self.history.opening.is_none() {
            self.fold_files(!self.history.files_folded);
        } else {
            self.open_commit(oid.to_string(), None);
        }
    }

    // ----- The keys -----------------------------------------------------------------------

    /// A step in a pane of the side that has the keyboard, but for the diff, whose keys are
    /// the ones of every diff.
    pub(crate) fn move_on_commits(&mut self, step: Move, tx: &mut Tx) -> bool {
        if self.tab() != WindowTab::History {
            return false;
        }
        match self.focused_pane() {
            FocusPane::Files => self.move_in_commits(step, tx),
            FocusPane::Inspector => self.move_in_message(step, tx),
            FocusPane::Diff => return false,
        }
        true
    }

    fn move_in_commits(&mut self, step: Move, tx: &mut Tx) {
        let list = self.history.list();
        if list.is_empty() {
            return;
        }
        let at = list.position(&self.history.cursor);
        let page = self.history.list_in_view.len().max(2) - 1;
        let to = match (step, at) {
            (Move::Top, _) | (_, None) => list.nearest(0),
            (Move::Bottom, _) => list.step(list.len(), 0),
            (Move::Left, Some(at)) => match list.get(at) {
                Some(CommitRow::Changed(row))
                    if list.changed(row).is_some_and(|row| {
                        row.entry().is_none() && row.folded_away().is_none()
                    }) =>
                {
                    return self.toggle_heading(&list.cursor_at(at));
                }
                Some(CommitRow::Changed(_) | CommitRow::MoreFiles(_)) => {
                    list.above(at).unwrap_or(at)
                }
                Some(CommitRow::BeforeHeading) => {
                    if self.history.before_open {
                        self.toggle_before();
                    }
                    return;
                }
                _ => {
                    if self.cursor_is_on_open_commit() {
                        self.fold_files(true);
                    }
                    return;
                }
            },
            (Move::Right | Move::Activate, Some(at)) => {
                return self.enter_commit_row(at, step == Move::Activate, tx);
            }
            (step, Some(at)) => match step.rows(page) {
                Some(delta) => list.step(at, delta),
                None => return,
            },
        };
        if at != Some(to) {
            self.rest_on_commit_row(to, tx);
        }
    }

    fn cursor_is_on_open_commit(&self) -> bool {
        matches!(&self.history.cursor, ListCursor::Commit(oid)
            if self.history.open_oid() == Some(oid.as_str()))
    }

    /// Puts the cursor on row `at` and brings it into view. A file shows as the cursor gets to
    /// it, as in the list of the changes; a commit waits for `Enter`.
    fn rest_on_commit_row(&mut self, at: usize, tx: &mut Tx) {
        let list = self.history.list();
        self.history.cursor = list.cursor_at(at);
        self.history.cursor_at = at;
        tx.scroll_into_view_in(NAV_SCROLL_KEY, list.key(at));
        match self.history.cursor.clone() {
            ListCursor::File(path) => {
                if self.commit_file_shown() != Some(path.as_str()) {
                    self.show_commit_file(&path);
                }
            }
            ListCursor::More { own } => self.load_more_commits(own),
            _ => {}
        }
    }

    /// `l`, `→`, `Enter` and `Space` on row `at`.
    fn enter_commit_row(&mut self, at: usize, activate: bool, tx: &mut Tx) {
        match self.history.list().get(at) {
            Some(CommitRow::Changed(row)) => {
                let list = self.history.list();
                match list.changed(row) {
                    Some(row) if row.entry().is_none() => {
                        if activate || row.folded_away().is_some() {
                            self.toggle_heading(&list.cursor_at(at));
                        } else {
                            self.rest_on_commit_row(list.step(at, 1), tx);
                        }
                    }
                    _ => self.focus_pane(FocusPane::Diff, tx),
                }
            }
            Some(CommitRow::BeforeHeading) => {
                if activate || !self.history.before_open {
                    self.toggle_before();
                } else {
                    self.rest_on_commit_row(self.history.list().step(at, 1), tx);
                }
            }
            Some(CommitRow::MoreFiles(_)) => {
                self.list_every_file();
                self.rest_on_commit_row(at, tx);
            }
            Some(CommitRow::More { own }) => self.load_more_commits(own),
            Some(CommitRow::Commit { .. } | CommitRow::Pinned) => {
                if activate || !self.cursor_is_on_open_commit() {
                    if let ListCursor::Commit(oid) = self.history.cursor.clone() {
                        self.press_commit(&oid);
                    }
                } else if self.history.files_folded {
                    self.fold_files(false);
                } else {
                    self.rest_on_commit_row(self.history.list().step(at, 1), tx);
                }
            }
            Some(CommitRow::Note(_)) | None => {}
        }
    }

    fn move_in_message(&mut self, step: Move, tx: &mut Tx) {
        let page = self.history.inspector_in_view.len().max(2) - 1;
        let Some(commit) = &mut self.history.inspector else {
            return;
        };
        match step {
            Move::Top => commit.cursor = 0,
            Move::Bottom => commit.cursor = commit.len().saturating_sub(1),
            Move::Activate => {
                if let Some(InspectorRow::Parent { oid, .. }) = commit.get(commit.cursor) {
                    let parent = oid.clone();
                    self.open_commit(parent, None);
                }
                return;
            }
            Move::Left => return self.focus_pane(FocusPane::Diff, tx),
            Move::Right => return,
            step => match step.rows(page) {
                Some(delta) => commit.move_cursor(delta),
                None => return,
            },
        }
        let index = commit.cursor;
        tx.scroll_into_view_in(COMMIT_SCROLL_KEY, format!("commit-line-{index}"));
        self.frame.commit_was_moved();
    }

    /// The rows of the list that are on screen: a row that stands for more commits is asked
    /// for by being there.
    pub(crate) fn commits_in_view(&mut self, in_view: std::ops::Range<usize>) {
        self.history.list_in_view = in_view.clone();
        let list = self.history.list();
        for own in [true, false] {
            let more = list.position(&ListCursor::More { own });
            if more.is_some_and(|at| in_view.contains(&at)) {
                self.load_more_commits(own);
            }
        }
    }

    /// The key of the cursor's row, once it is listed.
    pub(crate) fn commit_cursor_key(&self) -> Option<String> {
        let list = self.history.list();
        list.position(&self.history.cursor).map(|at| list.key(at))
    }

    /// The file after `from` in the open commit.
    pub(crate) fn next_commit_file(&self) -> Option<String> {
        let shown = self.commit_file_shown()?;
        let commit = self.history.inspector.as_ref()?;
        let mut files = commit.paths(self.history.order);
        files.find(|path| *path == shown)?;
        files.next().map(str::to_string)
    }
}

/// The keys of the Commits side beyond the ones that move ([`Move`]). They come before the
/// keys of the window that mean something else on the other sides.
pub(crate) fn commits_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if s.tab() != WindowTab::History || e.mods.cmd || e.mods.ctrl || e.mods.alt {
        return false;
    }
    if e.key == Key::Escape {
        s.back_to_review(Some(tx));
        return true;
    }
    let Key::Text(t) = &e.key else {
        return false;
    };
    match t.as_str() {
        "b" => {
            if let Some(oid) = s.commit_for_key() {
                s.browse_commit(&oid);
            }
        }
        "f" => {
            if !s.list_shown() {
                s.toggle_file_list();
            }
            tx.focus_when_shown(COMMIT_FILTER_KEY, false);
        }
        "a" if s.offers_all_branches() => s.toggle_all_branches(),
        "m" => s.toggle_merges(),
        "D" => s.cross_over(Some(tx)),
        // They are for the review and the list of what it changes.
        "v" | "x" | "X" | "c" | "R" | "z" | "U" => {
            s.refuses_on_commit();
        }
        _ => return false,
    }
    true
}

// ----- The list ---------------------------------------------------------------------------

/// The list on the left: the switch, the filters and the commits in view.
pub(crate) fn render_list(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let history = &s.history;
    let filter = TextInput::new(&history.filter)
        .label("Commit filter")
        .placeholder("Filter by author or message")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.history.filter)
        .on_change(|_: &mut AppState, _: &mut Tx| {})
        .on_submit(|st: &mut AppState, tx: &mut Tx| {
            st.apply_commit_filter();
            tx.focus_when_shown(NAV_PANE_KEY, false);
        })
        .on_key(|st: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
            if e.key == Key::Escape {
                st.apply_commit_filter();
                tx.focus_when_shown(NAV_PANE_KEY, false);
                return true;
            }
            false
        })
        .build(kit);
    let toggle = |key, label, on, help, act: fn(&mut AppState)| {
        crate::code_ui::header_toggle(key, label, on, help, act, theme, kit)
    };
    let all_branches = s.offers_all_branches();
    let toggles = [("All branches", all_branches), ("Hide merges", true)];
    let toggles = toggles.iter().filter(|(_, shown)| *shown);
    // The padding, the border and the gap of each too.
    let beside = toggles
        .map(|(label, _)| rune::text::measure(label, &[], theme.small(kit), None).0 + 22.0)
        .sum();
    let filters = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .flex_wrap()
        // A review lists its own commits and what they build on, and no others.
        .children(all_branches.then(|| {
            toggle(
                "hist-scope",
                "All branches",
                history.all_branches,
                "List the commits of every branch (a)",
                AppState::toggle_all_branches,
            )
        }))
        .child(toggle(
            "hist-merges",
            "Hide merges",
            history.log.query.hide_merges,
            "Leave merge commits out (m)",
            AppState::toggle_merges,
        ))
        .child(el().grow(1.0))
        .child(crate::list_header::order_button(s, beside, theme, kit));
    let header = col()
        .w_full()
        .px(8.0)
        .py(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(col().key(COMMIT_FILTER_KEY).w_full().child(filter))
        .child(filters);

    let list = history.list();
    let rows = if list.is_empty() {
        let said = match (history.is_loading(), history.log.query.filters_text()) {
            (true, _) => "Reading the commits…",
            (false, true) => "No commit matches the filter.",
            (false, false) => "There are no commits here.",
        };
        let note = text(said).font(theme.small(kit)).color(theme.muted);
        col().w_full().padding(14.0).child(note)
    } else {
        let estimate = theme.fonts.small.line_height * 2.0 + 12.0;
        let (row_theme, row_kit) = (theme.clone(), kit.clone());
        let keys = list.clone();
        col()
            .key(COMMIT_LIST_KEY)
            .w_full()
            .padding(6.0)
            .growth(crate::views::rows_land_at_once())
            .virtual_rows(
                list.len(),
                estimate,
                move |_: &AppState, at| Cow::Owned(keys.key(at)),
                move |st: &AppState, at| commit_list_row(st, &list, at, &row_theme, &row_kit),
            )
            .virtual_rows_version(s.list_version(history.version))
            .no_scroll_anchor()
            .on_visible_rows(|st: &mut AppState, in_view| {
                let drawn = (st.history.version, st.history.is_loading());
                st.commits_in_view(in_view);
                // A page was asked for, or is there already.
                drawn != (st.history.version, st.history.is_loading())
            })
    };
    let list = col()
        .key(NAV_SCROLL_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(Default::default())
        .child(rows);
    crate::symbols_ui::pane_with_outline(s, "Commits", header, list, theme, kit)
}

fn commit_list_row(s: &AppState, list: &CommitList, at: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let history = &s.history;
    let Some((row, cursor)) = list.rows.get(at) else {
        return el();
    };
    let small = |said: &str| {
        let said = text(said.to_string()).font(theme.small(kit));
        said.w_full().px(8.0).py(5.0).color(theme.muted)
    };
    let shows = |cursor: &ListCursor| match cursor {
        ListCursor::Commit(oid) => history.wanted_oid() == Some(oid.as_str()),
        ListCursor::File(path) => s.commit_file_shown() == Some(path.as_str()),
        _ => false,
    };
    let drawn = match row {
        CommitRow::Commit { own, at } => match history.listed(*own, *at) {
            Some(entry) => {
                let said = Said {
                    oid: &entry.oid,
                    subject: &entry.subject,
                    author: &entry.author_name,
                    at: entry.authored_at,
                    pull_request: entry.pull_request.as_ref(),
                };
                commit_row(s, said, theme, kit)
            }
            None => return el(),
        },
        CommitRow::Pinned => match &history.inspector {
            Some(commit) => {
                let detail = &commit.detail;
                let said = Said {
                    oid: &detail.oid,
                    subject: &detail.subject,
                    author: &detail.author_name,
                    at: detail.authored_at,
                    pull_request: detail.pull_request.as_ref(),
                };
                commit_row(s, said, theme, kit)
            }
            None => return el(),
        },
        CommitRow::Changed(row) => {
            let commit = history.inspector.as_ref();
            let file = |at: usize| commit.and_then(|commit| commit.detail.files.get(at));
            let row = list.changed(*row);
            match row.and_then(|row| Some((row, row.entry().and_then(file)?))) {
                Some((NavRow::Tree { row, .. }, stat)) => file_row(stat, Some(row), theme, kit),
                Some((_, stat)) => file_row(stat, None, theme, kit),
                None => match row {
                    Some(heading) => heading_row(heading, cursor, theme, kit),
                    None => return el(),
                },
            }
        }
        CommitRow::Note(said) => return small(said).pl(8.0 + FILE_INDENT),
        CommitRow::MoreFiles(left) => {
            let said = match left {
                1 => "1 more file".to_string(),
                left => format!("{left} more files"),
            };
            let more = small(&said).pl(8.0 + FILE_INDENT).color(theme.info);
            more.role("button")
                .label(said)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| {
                    st.history.set_cursor(ListCursor::MoreFiles);
                    st.list_every_file();
                })
        }
        CommitRow::More { own } => {
            let own = *own;
            let log = history.log_of(own);
            let said = match (log.can_load_more(), log.loading) {
                (_, true) => "Reading more commits…",
                (true, false) => "Read more commits",
                (false, false) => "There are more commits than are listed.",
            };
            let more = small(said).color(theme.info).cursor(Cursor::Pointer);
            let more = more.role("button").label(said);
            more.on_press(move |st: &mut AppState| st.load_more_commits(own))
        }
        CommitRow::BeforeHeading => {
            let arrow = if history.before_open { "▾" } else { "▸" };
            let said = format!("{arrow} {}", before_said(s));
            text(said.clone())
                .role("button")
                .label(said)
                .w_full()
                .truncate()
                .px(6.0)
                .py(6.0)
                .font(theme.section_heading(kit))
                .color(theme.muted)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| {
                    st.history.set_cursor(ListCursor::Before);
                    st.toggle_before();
                })
        }
    };
    let drawn = drawn.radius(5.0);
    let drawn = match shows(cursor) {
        true => drawn.fill(theme.selected_bg),
        false => drawn.hover(theme.hover),
    };
    let on_cursor = *cursor == history.cursor && s.list_has_keyboard();
    match on_cursor {
        true => drawn.border(1.0, theme.border_focus),
        false => drawn,
    }
}

/// What the commits it builds on are called.
fn before_said(s: &AppState) -> String {
    let context = s.workspace.as_ref().map(|ws| &ws.context);
    match context.map(|context| short_ref(&context.base_ref)) {
        Some(base) if !base.is_empty() => format!("Earlier commits on {base}"),
        _ => "Earlier commits".to_string(),
    }
}

fn short_ref(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/"]
        .into_iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

/// What a row says of a commit.
struct Said<'a> {
    oid: &'a str,
    subject: &'a str,
    author: &'a str,
    at: i64,
    pull_request: Option<&'a glintdiff_core::references::Reference>,
}

fn commit_row(s: &AppState, said: Said<'_>, theme: &GuiTheme, kit: &Kit) -> El {
    let small = |said: String| text(said).font(theme.small(kit)).color(theme.muted);
    let author = small(said.author.to_string());
    let mut meta = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(author.truncate().shrink().min_w(0.0));
    if let Some(pr) = said.pull_request {
        meta = meta.child(
            crate::links_ui::link_label(pr.key.clone(), pr.url.as_deref(), theme)
                .key(format!("commit-pr-{}", said.oid))
                .font(theme.small(kit)),
        );
    }
    let date = said_date(s, said.at);
    let meta = meta
        .child(el().grow(1.0))
        .child(small(date.clone()).nowrap());
    let pressed = said.oid.to_string();
    let subject = crate::links_ui::linked_text(s, said.subject, theme)
        .truncate()
        .w_full()
        .min_w(0.0)
        .font(theme.small(kit))
        .color(theme.ink);
    col()
        .role("button")
        .label(format!("{}, {}, {date}", said.subject, said.author))
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(2.0)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.press_commit(&pressed))
        .child(subject)
        .child(meta)
}

/// A group or a folder of the files of a commit, as the list of the changes has it.
fn heading_row(heading: &NavRow, pressed: &ListCursor, theme: &GuiTheme, kit: &Kit) -> El {
    let drawn = match heading {
        NavRow::Bucket {
            bucket,
            count,
            collapsed,
        } => group_heading(*bucket, *count, *collapsed, theme, kit).pl(6.0 + FILE_INDENT),
        NavRow::Tree { row, .. } => folder_row(row, 6.0 + FILE_INDENT, theme, kit),
        NavRow::Entry { .. } => return el(),
    };
    let pressed = pressed.clone();
    drawn
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.history.set_cursor(pressed.clone());
            st.toggle_heading(&pressed);
        })
}

/// A file the commit changes: how, its name before its folder, and by how much. In a tree it
/// stands under its folder and has its name alone.
fn file_row(
    file: &FileChangeStat,
    in_tree: Option<&FlatTreeRow>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let path = file.path.clone();
    let (depth, name) = match in_tree {
        Some(FlatTreeRow::File { depth, name, .. }) => (
            // Past the arrow of its folder.
            8.0 + *depth as f32 * TREE_STEP,
            col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                text(name.clone())
                    .truncate()
                    .help_when_truncated(path.clone())
                    .font(theme.small(kit))
                    .color(theme.ink),
            ),
        ),
        _ => (0.0, name_and_folder(&file.path, theme, kit)),
    };
    let count = |said: String, color| text(said).font(theme.mono_small(kit)).color(color);
    let row = row()
        .role("button")
        .label(format!("{} {}", file.kind.badge(), file.path))
        .help_when_descendant_truncated(
            cut_part(&file.path),
            crate::tooltips::wrappable(&file.path),
            None,
        )
        .w_full()
        .pl(8.0 + FILE_INDENT + depth)
        .pr(8.0)
        .py(3.0)
        .gap(6.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.history.set_cursor(ListCursor::File(path.clone()));
            st.show_commit_file(&path);
        })
        .child(count(file.kind.badge().to_string(), theme.info))
        .child(name);
    if file.stats_pending {
        return row;
    }
    row.children(crate::submodule_ui::change_labels(file, theme, kit))
}

// ----- The commit over its diff -----------------------------------------------------------

/// The head over the diff: that it is one commit and which, and the way back.
pub(crate) fn commit_head(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.tab() != WindowTab::History {
        return None;
    }
    let detail = &s.history.inspector.as_ref()?.detail;
    let context = &s.workspace.as_ref()?.context;
    // The review names its newest commits only; the list here reads on past them.
    let own = s.history.own.iter().flat_map(|log| &log.entries);
    let of_review = (context.commits.iter().map(|commit| &commit.oid))
        .chain(own.map(|entry| &entry.oid))
        .any(|oid| *oid == detail.oid);
    let what = match (of_review, context.commits_cut) {
        (true, _) => "One commit of this review",
        (false, false) => "One commit, not part of this review",
        // It can be one of those that were not read.
        (false, true) => "One commit",
    };
    let small = |said: String, color| text(said).font(theme.small(kit)).color(color);
    let browsed = detail.oid.clone();
    let facts = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(
            small(what.to_string(), theme.info)
                .font(semibold(theme, kit))
                .nowrap(),
        )
        .child(
            text(detail.short_oid.clone())
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
        .child(
            small(detail.author_name.clone(), theme.ink_secondary)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(small(said_date(s, detail.authored_at), theme.muted).nowrap())
        .children(
            detail
                .is_merge()
                .then(|| small("Merge, against its first parent".to_string(), theme.muted)),
        );
    let subject = crate::links_ui::linked_text(s, &detail.subject, theme)
        .wrap()
        .grow(1.0)
        .min_w(180.0)
        .font(theme.ui_semibold(kit))
        .color(theme.ink);
    let browse = button(
        COMMIT_BROWSE_KEY,
        "Browse files here",
        "b",
        "Read the repository as this commit has it (b)",
        false,
        theme,
        kit,
    )
    .on_press(move |st: &mut AppState| st.browse_commit(&browsed));
    let line = || row().w_full().gap(8.0).items_start();
    Some(
        col()
            .key(COMMIT_HEAD_KEY)
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(6.0)
            .fill(theme.info.alpha(0.10))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
            // The way back keeps its place on the first line, however narrow the pane is: what
            // is said of the commit goes onto further lines beside it.
            .child(
                line()
                    .child(facts)
                    .children((!s.is_read_only_browse()).then(|| back_to_review(theme, kit))),
            )
            // In a narrow pane the button goes below the subject.
            .child(line().flex_wrap().child(subject).child(browse)),
    )
}

/// The button in the page's bar that shows the message of the open commit beside its diff.
pub(crate) fn message_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    s.history.inspector.as_ref()?;
    let shown = s.message_shown();
    Some(
        crate::frame_ui::bar_button(COMMIT_MESSAGE_KEY, "Message", shown, theme, kit)
            .role("button")
            .label("Message of the commit")
            .expanded(shown)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .help("The whole message, its trailers and its parents (i)")
            .on_press(|st: &mut AppState| st.toggle_commit_message()),
    )
}

/// The way back to the review, at the file, line and scroll position it was left at.
pub(crate) fn back_to_review(theme: &GuiTheme, kit: &Kit) -> El {
    button(
        BACK_TO_REVIEW_KEY,
        "Back to the review",
        "Esc",
        "Back to where you were in the changed files (Esc)",
        true,
        theme,
        kit,
    )
    .on_press(|st: &mut AppState, tx: &mut Tx| st.back_to_review(Some(tx)))
}

/// The main pane while no file of a commit is in it.
pub(crate) fn render_empty_pane(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let history = &s.history;
    let said = match (s.pending_load(), &history.inspector) {
        (Some(load), _) => format!("Loading {}…", load.path),
        (None, _) if history.opening.is_some() => "Reading the commit…".to_string(),
        (None, Some(commit)) if commit.detail.files.is_empty() => NO_FILES.to_string(),
        (None, None) if history.is_loading() => "Reading the commits…".to_string(),
        _ => "Choose a commit in the list to read what it changed.".to_string(),
    };
    let pane = col()
        .key(MAIN_PANE_EMPTY_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme.bg)
        .children(commit_head(s, theme, kit))
        .child(
            crate::unread_file::render(s, theme, kit).unwrap_or_else(|| {
                col()
                    .w_full()
                    .padding(24.0)
                    .child(text(said).font(theme.ui(kit)).color(theme.muted))
            }),
        );
    pane_region(pane, FocusPane::Diff, "Diff", s, theme)
}

/// The message of the open commit beside its diff, with the line that sizes it.
pub(crate) fn render_message(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let commit = s.history.inspector.as_ref().filter(|_| s.message_shown());
    let Some(commit) = commit else {
        return Vec::new();
    };
    vec![
        crate::pane_line::render(s, PaneLine::Commit, theme),
        message_pane(s, commit, theme, kit),
    ]
}

fn message_pane(s: &AppState, commit: &CommitInspector, theme: &GuiTheme, kit: &Kit) -> El {
    let estimate = theme.fonts.small.line_height + 8.0;
    let into = s.frame.commit_scroll.clone();
    let has_keyboard = s.focused_pane() == FocusPane::Inspector;
    let cursor = commit.cursor;
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let list = col()
        .key(COMMIT_INSPECTOR_KEY)
        .w_full()
        .padding(8.0)
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            commit.len(),
            estimate,
            move |_: &AppState, index| Cow::Owned(format!("commit-line-{index}")),
            move |st: &AppState, index| {
                let on = has_keyboard && index == cursor;
                commit_line(st, index, on, &row_theme, &row_kit)
            },
        )
        .virtual_rows_version(s.list_version(commit.version))
        .on_visible_rows(|st: &mut AppState, in_view| {
            st.history.inspector_in_view = in_view;
            false
        });
    let heading = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            text("Message")
                .grow(1.0)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            row()
                .key("commit-message-close")
                .role("button")
                .label("Close the message")
                .px(7.0)
                .py(2.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| st.toggle_commit_message())
                .child(text("×").font(theme.small(kit)).color(theme.muted)),
        );
    let subject = crate::links_ui::linked_text(s, &commit.detail.subject, theme)
        .wrap()
        .w_full()
        .px(12.0)
        .pt(8.0)
        .font(theme.ui_semibold(kit))
        .color(theme.ink);
    let pane = col()
        .key(COMMIT_PANE_KEY)
        .w(s.panes().panel.unwrap_or(COMMIT_WIDTH))
        .h_full()
        .fill(theme.panel)
        .child(heading)
        .child(subject)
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
    pane_region(pane, FocusPane::Inspector, "Message", s, theme)
}

/// A button of the side.
fn button(
    key: &'static str,
    label: &'static str,
    keys: &'static str,
    help: &'static str,
    primary: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let (fill, ink) = match primary {
        true => (theme.accent, theme.on_accent),
        false => (theme.bar, theme.ink),
    };
    row()
        .key(key)
        .role("button")
        .label(label)
        .help(help)
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(5.0)
        .fill(fill)
        .border(
            1.0,
            if primary {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .cursor(Cursor::Pointer)
        .child(text(label).font(theme.small(kit)).color(ink))
        .children((!keys.is_empty()).then(|| {
            text(keys)
                .font(theme.mono_small(kit))
                .color(if primary {
                    theme.on_accent
                } else {
                    theme.muted
                })
                .a11y_hidden()
        }))
}

fn semibold(theme: &GuiTheme, kit: &Kit) -> TextStyle {
    TextStyle {
        weight: 600.0,
        ..theme.small(kit)
    }
}

/// When a commit was written, with its time of day.
fn said_date(s: &AppState, seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|at| s.clock.date_time(at))
        .unwrap_or_default()
}

fn commit_line(s: &AppState, index: usize, on: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(commit) = &s.history.inspector else {
        return el();
    };
    let Some(line) = commit.get(index) else {
        return el();
    };
    let linked = |said: &str| {
        crate::links_ui::linked_text(s, said, theme)
            .wrap_anywhere()
            .grow(1.0)
            .min_w(0.0)
            .font(theme.small(kit))
            .color(theme.ink)
    };
    let base = match line {
        InspectorRow::Blank => row().w_full().h(theme.fonts.small.line_height * 0.6),
        InspectorRow::Text(said) => row().w_full().px(4.0).py(1.0).child(linked(said)),
        InspectorRow::Meta(said) => row()
            .w_full()
            .px(4.0)
            .py(2.0)
            .child(linked(said).color(theme.ink_secondary)),
        // The words of a trailer stand in one column, so a list of them reads as a table.
        InspectorRow::Trailer(name, said) => row()
            .w_full()
            .px(4.0)
            .py(2.0)
            .gap(8.0)
            .items_start()
            .child(
                text(name.clone())
                    .w(theme.text_width(112.0))
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
            .child(linked(said)),
        InspectorRow::Parent { oid, short } => {
            let parent = oid.clone();
            row()
                .key(format!("commit-parent-{short}"))
                .role("button")
                .label(format!("Parent {short}"))
                .w_full()
                .px(4.0)
                .py(3.0)
                .gap(6.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.open_commit(parent.clone(), None))
                .child(text("parent").font(theme.small(kit)).color(theme.muted))
                .child(
                    text(short.clone())
                        .font(theme.mono_small(kit))
                        .color(theme.info),
                )
        }
    };
    if on {
        base.radius(4.0)
            .fill(theme.selected_bg)
            .border(1.0, theme.border_focus)
    } else {
        base
    }
}
