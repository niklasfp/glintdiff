//! Repo View's history in the terminal UI: the `Commits` navigator sub-view, the commit
//! inspector in the main pane, and the `File Info` dossier.
//!
//! The rows, their words and their order come from `glintdiff_core::history`. This module
//! decides only what the terminal draws and which message a key sends; it never walks a
//! commit or reads a file itself.

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use glintdiff_core::history::{
    CommitDetail, CommitLog, CommitLogPage, CommitScope, FileDossier, FileHistory,
    FileHistoryEntry, FileHistoryPage, HistoryCursor, short_id,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::links::linked_spans;
use crate::mouse::Hit;
use glintdiff_core::git::DiffTarget;

use crate::state::{AppModel, Effect, FocusPane, InspectorTab, Msg, NavScope, WorkspaceView};

pub use glintdiff_core::history::HistorySubView as NavSubView;

/// What the commits navigator holds: the log or one file's history, where its cursor is, and
/// the commit inspector when one is open.
pub struct HistoryPane {
    pub sub_view: NavSubView,
    pub log: CommitLog,
    /// The history of one file, while the current-file toggle is on.
    pub file: Option<FileHistory>,
    pub cursor: usize,
    pub scroll: usize,
    pub viewport: usize,
    /// The filter line under the log's title has the keyboard, and the text typed into it
    /// until `Enter` applies it.
    pub filter_focused: bool,
    pub filter_draft: String,
    pub log_seq: u64,
    pub file_seq: u64,
    /// The revision the current log/file rows were read at.
    pub log_head: Option<String>,
    pub file_head: Option<String>,
    /// The row the wheel left the view on: while the cursor stays there, the view stays.
    pub wheel_anchor: Option<usize>,
    pub inspector: Option<CommitInspector>,
    pub inspector_seq: u64,
    /// The file to open after the commit's review has been reloaded.
    pub pending_commit_file: Option<(String, u32)>,
}

impl Default for HistoryPane {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryPane {
    pub fn new() -> Self {
        Self {
            sub_view: NavSubView::Files,
            log: CommitLog::new(CommitScope::Head),
            file: None,
            cursor: 0,
            scroll: 0,
            viewport: 24,
            filter_focused: false,
            filter_draft: String::new(),
            log_seq: 0,
            file_seq: 0,
            log_head: None,
            file_head: None,
            wheel_anchor: None,
            inspector: None,
            inspector_seq: 0,
            pending_commit_file: None,
        }
    }

    pub fn is_commits(&self) -> bool {
        self.sub_view == NavSubView::Commits
    }

    /// Whether a file's own history is shown rather than the log.
    pub fn file_only(&self) -> bool {
        self.file.is_some()
    }

    /// How many rows the list has: the commits and, while there are more, the row that asks
    /// for them.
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

    /// Whether the row at `index` is the "load more" row.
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

    /// The commit under the cursor, when the cursor is on one.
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
        let next = (self.cursor as isize + delta).clamp(0, len as isize - 1);
        self.cursor = next as usize;
    }

    pub fn ensure_visible(&mut self, height: usize) {
        let height = height.max(1);
        if self.wheel_anchor == Some(self.cursor) {
            self.scroll = self.scroll.min(self.len().saturating_sub(height));
            return;
        }
        self.wheel_anchor = None;
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + height {
            self.scroll = self.cursor + 1 - height;
        }
        self.scroll = self.scroll.min(self.len().saturating_sub(height));
    }

    /// The scope the log is in.
    pub fn scope(&self) -> &CommitScope {
        &self.log.query.scope
    }

    /// The rows the navigator draws above the commits: the filter line.
    pub const FILTER_ROWS: usize = 1;
}

/// The commit inspector in the main pane: one commit's detail, laid out once per width.
pub struct CommitInspector {
    pub detail: CommitDetail,
    pub rows: Vec<InspectorRow>,
    pub cursor: usize,
    pub scroll: usize,
    /// The width the rows were laid out for.
    width: u16,
}

/// One line of the commit inspector.
#[derive(Clone, Debug)]
pub enum InspectorRow {
    /// The action that opens the commit in Review View.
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
        let mut inspector = Self {
            rows: Vec::new(),
            detail,
            cursor: 0,
            scroll: 0,
            width: 0,
        };
        inspector.ensure_rows(80);
        inspector
    }

    /// Lays the rows out for `width`, when they were laid out for another one.
    pub fn ensure_rows(&mut self, width: u16) {
        if self.width == width && !self.rows.is_empty() {
            return;
        }
        self.width = width;
        self.rows = build_rows(&self.detail, width);
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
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

    pub fn ensure_visible(&mut self, height: usize) {
        let height = height.max(1);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + height {
            self.scroll = self.cursor + 1 - height;
        }
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(height));
    }

    /// The file the selected row is, when it is a file row.
    pub fn selected_file(&self) -> Option<&glintdiff_core::git::FileChangeStat> {
        match self.rows.get(self.cursor) {
            Some(InspectorRow::File(index)) => self.detail.files.get(*index),
            _ => None,
        }
    }

    /// The commit a selected parent row opens.
    pub fn selected_parent(&self) -> Option<&str> {
        match self.rows.get(self.cursor) {
            Some(InspectorRow::Parent { oid, .. }) => Some(oid),
            _ => None,
        }
    }

    /// Whether the action row is selected.
    pub fn on_open_row(&self) -> bool {
        matches!(self.rows.get(self.cursor), Some(InspectorRow::Open))
    }
}

/// What the `File Info` tab is waiting for: the dossier of the file in the pane. Its rows
/// live in `AppModel::file_info`, built by [`rebuild_file_info`] when the source or the
/// dossier changes and never while a frame is drawn.
#[derive(Default)]
pub struct FileInfoPane {
    /// The path the dossier shown is for.
    pub path: Option<String>,
    /// The revision its history was read at, so a reload reads it again.
    pub head: Option<String>,
    pub dossier: Option<FileDossier>,
    pub loading: bool,
    /// The path a request was sent for, so a frame does not send another.
    pub requested: Option<String>,
    pub seq: u64,
    pub error: Option<String>,
    /// The first row drawn and how many fit: the cursor keeps itself in view.
    pub scroll: usize,
    pub viewport: usize,
}

/// Rebuilds the `File Info` rows from the source file in the pane and the dossier, if it is
/// already there. The source file's rows come from `workspace_view::file_info_rows`, and the
/// dossier adds the language, the triage bucket, the recent commits and the contributors.
pub fn rebuild_file_info(model: &mut AppModel) {
    let Some(source) = &model.source_view else {
        model.file_info.clear();
        return;
    };
    // A version of the file from another commit is not the review's row of it.
    let entry = model
        .entries
        .iter()
        .find(|entry| entry.stat.path == source.path)
        .filter(|_| model.source_rev.is_none());
    let mut rows =
        glintdiff_core::workspace_view::file_info_rows(source, entry.map(|entry| &entry.stat));
    if let Some(dossier) = &model.file_dossier.dossier
        && dossier.path == source.path
    {
        rows.extend(glintdiff_core::history::dossier_rows(dossier));
    }
    model.file_info = rows;
}

/// Messages the history surfaces send.
#[derive(Clone, Debug)]
pub enum HistoryMsg {
    /// `gc`: show the `Commits` list, or go back to `Files`.
    ToggleSubView,
    /// `f`: type into the log's text filter.
    FocusFilter,
    FilterChar(char),
    FilterBackspace,
    FilterDone,
    /// `a`: the next scope of the log.
    CycleScope,
    /// `m`: leave merge commits out, or show them again.
    ToggleMerges,
    /// `H`: show the history of the file in the pane, or the whole log.
    ToggleFileHistory,
    /// `Enter` on the row under the cursor.
    Activate,
    MoveDown,
    MoveUp,
    Top,
    Bottom,
    HalfPage(usize, bool),
    /// The selected commit opened in Review View.
    OpenInReview,
    /// `y`: the first link in the row under the cursor.
    CopyLink,
    /// `Esc`: close the inspector, or the filter.
    Close,
    /// A page of the log arrived.
    LogLoaded {
        seq: u64,
        append: bool,
        /// The query the page answers.
        query: Box<glintdiff_core::history::CommitLogQuery>,
        result: Result<Box<CommitLogPage>, String>,
    },
    /// A commit in full arrived.
    DetailLoaded {
        seq: u64,
        result: Result<Box<CommitDetail>, String>,
    },
    /// A page of a file's history arrived.
    FileLoaded {
        seq: u64,
        append: bool,
        result: Result<Box<FileHistoryPage>, String>,
    },
    /// A dossier arrived.
    DossierLoaded {
        seq: u64,
        path: String,
        result: Result<Box<FileDossier>, String>,
    },
}

/// The message a key sends to the history surfaces, when it belongs to them.
pub fn map_key(model: &AppModel, key: KeyEvent) -> Option<Msg> {
    if model.overlay != crate::state::Overlay::None || model.view() != WorkspaceView::Repo {
        return None;
    }
    if model.history.filter_focused {
        return Some(Msg::History(match key.code {
            KeyCode::Enter | KeyCode::Esc => HistoryMsg::FilterDone,
            KeyCode::Backspace => HistoryMsg::FilterBackspace,
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                HistoryMsg::FilterChar(ch)
            }
            _ => return None,
        }));
    }
    // The inspector owns its keys while it is open and the main pane has the keyboard,
    // whatever the navigator shows. `Esc` closes it from the navigator or the main pane, never
    // from the side panel (the AI tab's `Esc` stops the assistant), and a filter being typed
    // takes `Esc` first. Every other key is the navigator's, so it falls through below.
    if model.history.inspector.is_some() {
        if key.code == KeyCode::Esc
            && model.focus != FocusPane::Inspector
            && !model.branches.filter_focused
        {
            return Some(Msg::History(HistoryMsg::Close));
        }
        if key.code == KeyCode::Char('y') && model.focus == FocusPane::Diff {
            return Some(Msg::History(HistoryMsg::CopyLink));
        }
    }
    if !model.history.is_commits() || model.focus != FocusPane::Files {
        return None;
    }
    let msg = match key.code {
        KeyCode::Char('f') => HistoryMsg::FocusFilter,
        KeyCode::Char('a') => HistoryMsg::CycleScope,
        KeyCode::Char('m') => HistoryMsg::ToggleMerges,
        KeyCode::Char('H') => HistoryMsg::ToggleFileHistory,
        _ => return None,
    };
    Some(Msg::History(msg))
}

/// The history message a key of the navigator or the inspector stands for, when it has the
/// keyboard.
pub fn from_nav_msg(model: &AppModel, msg: &Msg) -> Option<HistoryMsg> {
    if model.overlay != crate::state::Overlay::None || model.view() != WorkspaceView::Repo {
        return None;
    }
    let on_inspector = model.focus == FocusPane::Diff && model.history.inspector.is_some();
    let on_list = model.focus == FocusPane::Files && model.history.is_commits();
    if !on_list && !on_inspector {
        return None;
    }
    Some(match msg {
        Msg::MoveDown => HistoryMsg::MoveDown,
        Msg::MoveUp => HistoryMsg::MoveUp,
        Msg::JumpTop => HistoryMsg::Top,
        Msg::JumpBottom => HistoryMsg::Bottom,
        Msg::HalfPageDown(rows) => HistoryMsg::HalfPage(*rows, true),
        Msg::HalfPageUp(rows) => HistoryMsg::HalfPage(*rows, false),
        Msg::SelectOrActivate => HistoryMsg::Activate,
        Msg::CopyLink if on_inspector => HistoryMsg::CopyLink,
        _ => return None,
    })
}

fn commit_log_effect(model: &mut AppModel) -> Effect {
    // A new filter (or a fresh list) starts from its own first page: a page that was on its
    // way belongs to the rows that were just cleared.
    model.history.log.entries.clear();
    model.history.log.next = None;
    model.history.log.truncated = false;
    model.history.cursor = 0;
    model.history.scroll = 0;
    model.history.log.loading = true;
    model.history.log_head = model.context.head_oid.clone();
    model.history.log_seq += 1;
    let seq = model.history.log_seq;
    let query = model.history.log.request();
    Effect::RequestCommitLog {
        seq,
        query,
        append: false,
    }
}

fn commit_log_more_effect(model: &mut AppModel) -> Option<Effect> {
    let query = model.history.log.more()?;
    model.history.log.loading = true;
    model.history.log_seq += 1;
    Some(Effect::RequestCommitLog {
        seq: model.history.log_seq,
        query,
        append: true,
    })
}

fn file_history_effect(
    model: &mut AppModel,
    path: String,
    cursor: Option<HistoryCursor>,
) -> Effect {
    model.history.file_seq += 1;
    model.history.file_head = model.context.head_oid.clone();
    if let Some(history) = &mut model.history.file {
        history.loading = true;
    }
    Effect::RequestFileHistory {
        seq: model.history.file_seq,
        path,
        cursor,
        append: false,
    }
}

/// Applies one message to the history surfaces.
pub fn update(model: &mut AppModel, msg: HistoryMsg) -> Vec<Effect> {
    let mut effects = Vec::new();
    match msg {
        HistoryMsg::ToggleSubView => {
            if model.view() != WorkspaceView::Repo {
                model.switch_workspace_view(WorkspaceView::Repo, &mut effects);
                model.history.sub_view = NavSubView::Files;
            }
            match model.history.sub_view.toggled() {
                NavSubView::Commits => {
                    model.history.sub_view = NavSubView::Commits;
                    model.nav_scope = NavScope::AllFiles;
                    model.history.cursor = 0;
                    model.history.scroll = 0;
                    model.focus = FocusPane::Files;
                    if model.history.log.is_empty() && !model.history.log.loading {
                        effects.push(commit_log_effect(model));
                    }
                }
                NavSubView::Branches => {
                    model.history.sub_view = NavSubView::Branches;
                    model.history.file = None;
                    model.history.filter_focused = false;
                    model.history.inspector = None;
                    model.history.inspector_seq += 1;
                    model.nav_scope = NavScope::AllFiles;
                    model.focus = FocusPane::Files;
                    model.branches.scroll = 0;
                    model.branches.rebuild(&model.worktrees);
                    if model.branches.refs.is_empty() && !model.branches.loading {
                        effects.push(model.branches.request_refs());
                    }
                }
                NavSubView::Files => {
                    model.history.sub_view = NavSubView::Files;
                    model.history.file = None;
                    model.history.filter_focused = false;
                    model.history.inspector = None;
                    model.history.inspector_seq += 1;
                    model.rebuild_nav_rows();
                }
            }
        }
        HistoryMsg::FocusFilter => {
            if model.history.file.is_some() {
                model.status_message = Some(
                    "The file's history is shown. Press H for the whole log to filter it."
                        .to_string(),
                );
            } else {
                model.history.filter_focused = true;
                model.history.filter_draft = model.history.log.query.text.clone();
            }
        }
        HistoryMsg::FilterChar(ch) => {
            model.history.filter_draft.push(ch);
        }
        HistoryMsg::FilterBackspace => {
            model.history.filter_draft.pop();
        }
        HistoryMsg::FilterDone => {
            model.history.filter_focused = false;
            model.history.log.query.text = model.history.filter_draft.clone();
            model.history.file = None;
            model.history.cursor = 0;
            model.history.scroll = 0;
            effects.push(commit_log_effect(model));
        }
        HistoryMsg::CycleScope => {
            let next = model.history.log.query.scope.cycled();
            model.history.log.query.scope = next;
            model.history.file = None;
            effects.push(commit_log_effect(model));
        }
        HistoryMsg::ToggleMerges => {
            model.history.log.query.hide_merges = !model.history.log.query.hide_merges;
            model.history.file = None;
            effects.push(commit_log_effect(model));
        }
        HistoryMsg::ToggleFileHistory => {
            if model.history.file.is_some() {
                model.history.file = None;
                model.history.cursor = 0;
                model.history.scroll = 0;
                if model.history.log.is_empty() && !model.history.log.loading {
                    effects.push(commit_log_effect(model));
                }
            } else {
                let Some(path) = model.shown_path().map(str::to_string) else {
                    model.status_message = Some("Open a file to see its history.".to_string());
                    return effects;
                };
                model.history.file = Some(FileHistory::new(path.clone()));
                model.history.cursor = 0;
                model.history.scroll = 0;
                effects.push(file_history_effect(model, path, None));
            }
        }
        HistoryMsg::Activate => {
            if model.focus == FocusPane::Diff {
                return activate_inspector(model, &mut effects);
            }
            if model.history.is_more_row(model.history.cursor) {
                if let Some(history) = &mut model.history.file {
                    if history.loading {
                        model.status_message =
                            Some("The next page is already on its way.".to_string());
                        return effects;
                    }
                    if let Some(cursor) = history.more() {
                        let path = history.path.clone();
                        history.loading = true;
                        model.history.file_seq += 1;
                        effects.push(Effect::RequestFileHistory {
                            seq: model.history.file_seq,
                            path,
                            cursor: Some(cursor),
                            append: true,
                        });
                    }
                } else if let Some(effect) = commit_log_more_effect(model) {
                    effects.push(effect);
                }
                return effects;
            }
            let Some(oid) = model.history.selected_oid().map(str::to_string) else {
                return effects;
            };
            model.history.inspector_seq += 1;
            effects.push(Effect::RequestCommitDetail {
                seq: model.history.inspector_seq,
                rev: oid,
            });
            model.status_message = Some("Loading the commit…".to_string());
        }
        HistoryMsg::MoveDown => {
            if model.focus == FocusPane::Diff {
                if let Some(inspector) = &mut model.history.inspector {
                    inspector.move_cursor(1);
                }
            } else {
                model.history.move_cursor(1);
                model.history.wheel_anchor = None;
            }
        }
        HistoryMsg::MoveUp => {
            if model.focus == FocusPane::Diff {
                if let Some(inspector) = &mut model.history.inspector {
                    inspector.move_cursor(-1);
                }
            } else {
                model.history.move_cursor(-1);
                model.history.wheel_anchor = None;
            }
        }
        HistoryMsg::Top => {
            if model.focus == FocusPane::Diff {
                if let Some(inspector) = &mut model.history.inspector {
                    inspector.cursor = 0;
                }
            } else {
                model.history.cursor = 0;
                model.history.wheel_anchor = None;
            }
        }
        HistoryMsg::Bottom => {
            if model.focus == FocusPane::Diff {
                if let Some(inspector) = &mut model.history.inspector {
                    inspector.cursor = inspector.len().saturating_sub(1);
                }
            } else {
                model.history.cursor = model.history.len().saturating_sub(1);
                model.history.wheel_anchor = None;
            }
        }
        HistoryMsg::HalfPage(rows, down) => {
            if model.focus == FocusPane::Diff {
                if let Some(inspector) = &mut model.history.inspector {
                    inspector.move_cursor(if down {
                        rows as isize
                    } else {
                        -(rows as isize)
                    });
                }
            } else {
                model.history.move_cursor(if down {
                    rows as isize
                } else {
                    -(rows as isize)
                });
                model.history.wheel_anchor = None;
            }
        }
        HistoryMsg::OpenInReview => {
            open_in_review(model, &mut effects, None);
        }
        HistoryMsg::CopyLink => {
            let text = model
                .history
                .inspector
                .as_ref()
                .and_then(|inspector| inspector.get(model.history.inspector.as_ref()?.cursor))
                .map(inspector_row_text)
                .unwrap_or_default();
            match model.external.links.links_in_text(&text).first() {
                Some(link) => {
                    effects.push(Effect::CopyText(link.url.clone()));
                    model.status_message = Some(format!("Copied {}.", link.url));
                }
                None => model.status_message = Some("No link in this row.".to_string()),
            }
        }
        HistoryMsg::Close => {
            if model.history.filter_focused {
                model.history.filter_focused = false;
            } else if model.history.inspector.take().is_some() {
                model.history.inspector_seq += 1;
                model.status_message = Some("Back to the commit list.".to_string());
            }
        }
        HistoryMsg::LogLoaded {
            seq,
            append,
            query,
            result,
        } => {
            if seq != model.history.log_seq {
                // A newer request is on its way and owns `loading`.
                return effects;
            }
            // A page of another filter than the one shown is dropped, however it arrived.
            if !model.history.log.query.same_filters(&query) {
                model.history.log.loading = false;
                return effects;
            }
            model.history.log.loading = false;
            match result {
                Ok(page) => {
                    if append {
                        model.history.log.append(*page);
                    } else {
                        // A refresh (`r`) keeps the reader on the commit they were on.
                        let oid = model
                            .history
                            .log
                            .get(model.history.cursor)
                            .map(|entry| entry.oid.clone());
                        model.history.log.replace(*page);
                        model.history.cursor = oid
                            .and_then(|oid| {
                                model
                                    .history
                                    .log
                                    .entries
                                    .iter()
                                    .position(|entry| entry.oid == oid)
                            })
                            .unwrap_or(0);
                        model.history.scroll = model.history.cursor.saturating_sub(2);
                    }
                }
                Err(message) => model.status_message = Some(format!("Commits: {message}")),
            }
        }
        HistoryMsg::DetailLoaded { seq, result } => {
            // A late answer for an inspector that was closed, or for a view that left Repo
            // View, opens nothing.
            if seq != model.history.inspector_seq || model.view() != WorkspaceView::Repo {
                return effects;
            }
            match result {
                Ok(detail) => {
                    model.history.inspector = Some(CommitInspector::new(*detail));
                    model.focus = FocusPane::Diff;
                    model.status_message = None;
                }
                Err(message) => {
                    model.history.inspector = None;
                    model.status_message = Some(format!("Commit: {message}"));
                }
            }
        }
        HistoryMsg::FileLoaded {
            seq,
            append,
            result,
        } => {
            if seq != model.history.file_seq {
                return effects;
            }
            match result {
                Ok(page) => {
                    let Some(history) = &mut model.history.file else {
                        return effects;
                    };
                    if append {
                        history.append(*page);
                    } else {
                        history.replace(*page);
                        model.history.cursor = 0;
                        model.history.scroll = 0;
                    }
                }
                Err(message) => {
                    if let Some(history) = &mut model.history.file {
                        history.loading = false;
                    }
                    model.status_message = Some(format!("File history: {message}"));
                }
            }
        }
        HistoryMsg::DossierLoaded { seq, path, result } => {
            if seq != model.file_dossier.seq {
                return effects;
            }
            model.file_dossier.loading = false;
            match result {
                Ok(dossier) => {
                    model.file_dossier.path = Some(path);
                    model.file_dossier.head = model.context.head_oid.clone();
                    model.file_dossier.dossier = Some(*dossier);
                    model.file_dossier.error = None;
                }
                Err(message) => {
                    model.file_dossier.path = Some(path);
                    model.file_dossier.dossier = None;
                    model.file_dossier.error = Some(message);
                }
            }
            rebuild_file_info(model);
        }
    }
    effects
}

/// `Enter` in the commit inspector: the action row opens the commit in Review View, a file
/// row opens that file's diff there, through the same review handoff the view switcher uses.
fn activate_inspector(model: &mut AppModel, effects: &mut Vec<Effect>) -> Vec<Effect> {
    let Some(inspector) = &model.history.inspector else {
        return std::mem::take(effects);
    };
    if inspector.on_open_row() {
        open_in_review(model, effects, None);
        return std::mem::take(effects);
    }
    if let Some(oid) = inspector.selected_parent().map(str::to_string) {
        model.history.inspector_seq += 1;
        effects.push(Effect::RequestCommitDetail {
            seq: model.history.inspector_seq,
            rev: oid,
        });
        return std::mem::take(effects);
    }
    let Some(path) = inspector.selected_file().map(|stat| stat.path.clone()) else {
        return std::mem::take(effects);
    };
    open_in_review(model, effects, Some(path));
    std::mem::take(effects)
}

/// The action row "Open commit in Review View", or the entry a dossier row asks for: the
/// commit's review, with `file` on the pane when one is named.
pub fn open_in_review(model: &mut AppModel, effects: &mut Vec<Effect>, file: Option<String>) {
    let Some(rev) = model
        .history
        .inspector
        .as_ref()
        .map(|inspector| inspector.detail.oid.clone())
    else {
        return;
    };
    model.history.inspector = None;
    model.history.filter_focused = false;
    let target = DiffTarget::SingleCommit { rev };
    // A pull request review is another session: the mode switcher's switch is the only path
    // that leaves it, so a mark cannot land in the pull request's review. The checked-out
    // branch keeps its session and reloads the commit's target.
    if target.range_head() != model.target.range_head() {
        // The review that starts opens in Review View, as the action says.
        model.views.set_active(WorkspaceView::Review);
        effects.push(Effect::SwitchReview {
            target,
            notice: Some("Reviewing the commit.".to_string()),
            repository: None,
            file: file.map(|path| (path, 1)),
        });
        return;
    }
    // The review handoff the `\` / `gv` switcher uses; the reload below is the commit's
    // target, and the file asked for is opened from the new review's entries.
    model.switch_workspace_view(WorkspaceView::Review, effects);
    model.target = target;
    model.switching_review = true;
    model.reload_seq += 1;
    model.reading.ask_to_reread();
    model.history.pending_commit_file = file.map(|path| (path, 1));
    effects.push(Effect::RequestReload);
    model.status_message = Some("Reviewing the commit.".to_string());
}

/// Asks for the dossier when the `File Info` tab shows a file it has none for. Called from
/// the one place a frame or a message can change what the tab shows.
pub fn request_dossier_if_wanted(model: &mut AppModel, effects: &mut Vec<Effect>) {
    if !model.inspector_open || model.view() != WorkspaceView::Repo {
        return;
    }
    if model.inspector_tab != InspectorTab::FileInfo {
        return;
    }
    let Some(path) = model.shown_path().map(str::to_string) else {
        model.file_dossier.dossier = None;
        model.file_dossier.path = None;
        rebuild_file_info(model);
        return;
    };
    let ready = model.file_dossier.path.as_deref() == Some(path.as_str())
        && model.file_dossier.dossier.is_some();
    if ready || model.file_dossier.loading && model.file_dossier.requested.as_deref() == Some(&path)
    {
        return;
    }
    model.file_dossier.seq += 1;
    model.file_dossier.loading = true;
    model.file_dossier.requested = Some(path.clone());
    model.file_dossier.error = None;
    effects.push(Effect::RequestFileDossier {
        seq: model.file_dossier.seq,
        path,
    });
}

/// Hands the selected recent commit of the `File Info` tab to the commit inspector.
pub fn dossier_activate(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let Some(row) = model.file_info.get(model.inspector_cursor) else {
        return;
    };
    if row.file_history {
        show_file_history(model, effects);
        return;
    }
    if row.blame {
        // The File Info tab's quick jump to the gutter.
        effects.extend(crate::blame_view::update(
            model,
            crate::blame_view::BlameMsg::FromFileInfo,
        ));
        return;
    }
    let Some(oid) = row.commit.clone() else {
        return;
    };
    model.history.inspector_seq += 1;
    effects.push(Effect::RequestCommitDetail {
        seq: model.history.inspector_seq,
        rev: oid,
    });
}

/// Shows the commits list on the history of the file in the pane.
fn show_file_history(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let Some(path) = model.shown_path().map(str::to_string) else {
        model.status_message = Some("Open a file to see its history.".to_string());
        return;
    };
    model.history.sub_view = NavSubView::Commits;
    model.history.file = Some(FileHistory::new(path.clone()));
    model.history.cursor = 0;
    model.history.scroll = 0;
    model.history.wheel_anchor = None;
    model.focus = FocusPane::Files;
    effects.push(file_history_effect(model, path, None));
}

fn build_rows(detail: &CommitDetail, width: u16) -> Vec<InspectorRow> {
    let width = width.max(20) as usize;
    let wrap_width = width.saturating_sub(3).max(10);
    let mut rows = vec![InspectorRow::Open, InspectorRow::Blank];
    rows.push(InspectorRow::Heading("Message".to_string()));
    for (index, line) in detail.message.lines().enumerate() {
        if line.trim().is_empty() {
            rows.push(InspectorRow::Blank);
            continue;
        }
        for piece in wrap(line, wrap_width) {
            if index == 0 {
                rows.push(InspectorRow::Strong(piece));
            } else {
                rows.push(InspectorRow::Text(piece));
            }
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
    rows.push(InspectorRow::Meta(full_date(detail.authored_at)));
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
        let refs: Vec<String> = detail
            .refs
            .iter()
            .map(|reference| reference.name.clone())
            .collect();
        rows.push(InspectorRow::Meta(refs.join("  ")));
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

/// Wraps `text` to `width` characters, breaking at spaces where it can.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        if !line.is_empty() && line.chars().count() + 1 + word_len > width {
            out.push(std::mem::take(&mut line));
        }
        if word_len > width && line.is_empty() {
            // One word longer than the pane: cut it, keeping characters whole.
            let mut rest = word;
            while rest.chars().count() > width {
                let cut = rest
                    .char_indices()
                    .nth(width)
                    .map_or(rest.len(), |(at, _)| at);
                out.push(rest[..cut].to_string());
                rest = &rest[cut..];
            }
            line.push_str(rest);
            continue;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

fn full_date(seconds: i64) -> String {
    DateTime::from_timestamp(seconds, 0)
        .map(|at: DateTime<Utc>| at.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default()
}

fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let body: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{body}…")
}

/// Draws the `Commits` navigator, its filter line, and its rows in view.
pub fn render_navigator(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = model.tui_theme.clone();
    let active = model.focus == FocusPane::Files;
    let title = if model.history.file_only() {
        format!(
            " Commits [{}] ",
            cut(
                model
                    .history
                    .file
                    .as_ref()
                    .map_or("", |history| history.path.as_str()),
                18
            )
        )
    } else {
        format!(" Commits [{}] ", scope_label(model))
    };
    let block = ratatui::widgets::Block::default()
        .title(title)
        .borders(ratatui::widgets::Borders::ALL)
        .style(t.panel_style())
        .border_style(t.border_style(active));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let width = inner.width as usize;
    let filter_line = if model.history.filter_focused {
        let text = if model.history.filter_draft.is_empty() {
            "type to filter".to_string()
        } else {
            model.history.filter_draft.clone()
        };
        format!("filter: {text}_")
    } else {
        let merges = if model.history.log.query.hide_merges {
            "no merges"
        } else {
            "merges"
        };
        let text = if model.history.log.query.text.is_empty() {
            String::new()
        } else {
            format!(" · \"{}\"", cut(&model.history.log.query.text, 10))
        };
        let file = if model.history.file_only() {
            " · current file"
        } else {
            ""
        };
        format!("f filter · a scope · m {merges}{text}{file}")
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            cut(&format!(" {filter_line}"), width),
            Style::default().fg(if model.history.filter_focused {
                t.accent
            } else {
                t.muted
            }),
        ))
        .style(t.panel_style()),
        Rect { height: 1, ..inner },
    );

    let list = Rect {
        y: inner.y + 1,
        height: inner.height.saturating_sub(1),
        ..inner
    };
    let height = list.height as usize;
    model.history.viewport = height;
    model.history.ensure_visible(height);

    if model.history.is_empty() {
        let sentence = if model.history.log.loading {
            " Loading commits…"
        } else {
            " No commits match."
        };
        frame.render_widget(
            Paragraph::new(Line::styled(sentence, Style::default().fg(t.muted)))
                .style(t.panel_style()),
            list,
        );
        return;
    }

    let start = model.history.scroll;
    let end = (start + height).min(model.history.len());
    let mut lines = Vec::with_capacity(end - start);
    for (offset, index) in (start..end).enumerate() {
        let is_cursor = index == model.history.cursor;
        model
            .hits
            .add_row(list, list.y + offset as u16, 1, Hit::NavRow(index));
        let line = if model.history.is_more_row(index) {
            let sentence = match &model.history.file {
                Some(history) if !history.can_load_more() => {
                    " More commits touch this file than are shown."
                }
                Some(_) => " Load more commits…",
                None if !model.history.log.can_load_more() => {
                    " More commits follow than are shown."
                }
                None => " Load more commits…",
            };
            Line::from(Span::styled(
                sentence,
                Style::default().fg(t.info).add_modifier(Modifier::ITALIC),
            ))
        } else {
            match &model.history.file {
                Some(history) => {
                    let entry = &history.entries[index];
                    file_history_line(model, entry, width)
                }
                None => {
                    let entry = &model.history.log.entries[index];
                    commit_log_line(model, entry, width)
                }
            }
        };
        let line = if is_cursor {
            crate::view::fill_row(line, t.cursor_style(), inner.width)
        } else {
            line
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines).style(t.panel_style()), list);
    crate::view::render_scrollbar(
        frame,
        &t,
        crate::view::border_track(area, inner),
        t.border_style(active),
        model.history.len(),
        height,
        model.history.scroll,
    );
}

/// The text of an inspector row, for the link `y` copies.
fn inspector_row_text(row: &InspectorRow) -> String {
    match row {
        InspectorRow::Open | InspectorRow::Blank => String::new(),
        InspectorRow::Heading(text)
        | InspectorRow::Strong(text)
        | InspectorRow::Text(text)
        | InspectorRow::Meta(text)
        | InspectorRow::Note(text) => text.clone(),
        InspectorRow::File(_) => String::new(),
        InspectorRow::Parent { short, .. } => short.clone(),
    }
}

/// What the log's scope is called: the review's branch for its head, or the scope's name.
fn scope_label(model: &AppModel) -> String {
    match model.history.scope() {
        glintdiff_core::history::CommitScope::Head => glintdiff_core::pull_request::review_branch(
            &model.context,
            model.external.pull_request.as_ref(),
        )
        .to_string(),
        scope => scope.label(),
    }
}

fn commit_log_line(
    model: &AppModel,
    entry: &glintdiff_core::history::CommitLogEntry,
    width: usize,
) -> Line<'static> {
    let t = &model.tui_theme;
    // The id and the pull request key come before the subject, so the subject is cut to
    // what is left rather than the key being cut at the pane's edge.
    let pr_len = entry
        .pull_request
        .as_ref()
        .map_or(0, |pr| pr.key.chars().count() + 1);
    // A narrow pane keeps the subject and the pull request key; a ref pill only joins them
    // when what is left of the subject is still readable.
    let room_for_ref = width.saturating_sub(13 + pr_len) >= 26;
    let display_ref = room_for_ref
        .then(|| {
            entry
                .refs
                .iter()
                .find(|reference| reference.kind != glintdiff_core::history::RefKind::RemoteBranch)
        })
        .flatten();
    let ref_len = display_ref.map_or(0, |first| first.name.chars().count().min(12) + 1);
    let subject = cut(&entry.subject, width.saturating_sub(13 + pr_len + ref_len));
    let mut spans = vec![Span::styled(
        format!(" {} ", entry.short_oid),
        Style::default().fg(t.muted),
    )];
    spans.extend(crate::links::linked_spans(
        model,
        &subject,
        Style::default().fg(t.ink),
    ));
    if let Some(pr) = &entry.pull_request {
        spans.push(Span::raw(" "));
        spans.push(crate::links::key_span(
            model,
            &pr.key,
            pr.url.as_deref(),
            Style::default().fg(t.accent),
        ));
    }
    if let Some(first) = display_ref {
        spans.push(Span::styled(
            format!(" {}", cut(&first.name, 12)),
            Style::default().fg(t.info),
        ));
    }
    Line::from(spans)
}

fn file_history_line(model: &AppModel, entry: &FileHistoryEntry, width: usize) -> Line<'static> {
    let t = &model.tui_theme;
    let badge = entry.kind.badge();
    let path = match &entry.old_path {
        Some(old) => format!("{old} → {}", entry.path),
        None => entry.path.clone(),
    };
    let subject = cut(
        &entry.subject,
        width.saturating_sub(
            15 + entry
                .pull_request
                .as_ref()
                .map_or(0, |pr| pr.key.chars().count() + 1),
        ),
    );
    let mut spans = vec![
        Span::styled(
            format!(" {} ", entry.short_oid),
            Style::default().fg(t.muted),
        ),
        Span::styled(format!("{badge} "), Style::default().fg(t.accent)),
    ];
    spans.extend(crate::links::linked_spans(
        model,
        &subject,
        Style::default().fg(t.ink),
    ));
    if entry.old_path.is_some() {
        spans.push(Span::styled(
            format!(" {}", cut(&path, 16)),
            Style::default().fg(t.muted),
        ));
    }
    if let Some(pr) = &entry.pull_request {
        spans.push(Span::raw(" "));
        spans.push(crate::links::key_span(
            model,
            &pr.key,
            pr.url.as_deref(),
            Style::default().fg(t.accent),
        ));
    }
    Line::from(spans)
}

/// Draws the commit inspector in the main pane, whose block `render_diff_pane` already drew.
pub fn render_inspector(model: &mut AppModel, frame: &mut Frame<'_>, inner: Rect) {
    let height = inner.height as usize;
    if height == 0 {
        return;
    }
    {
        let Some(inspector) = model.history.inspector.as_mut() else {
            return;
        };
        inspector.ensure_rows(inner.width);
        inspector.ensure_visible(height);
    }
    let Some(inspector) = model.history.inspector.as_ref() else {
        return;
    };
    let t = model.tui_theme.clone();
    let start = inspector.scroll;
    let end = (start + height).min(inspector.len());
    let rows: Vec<InspectorRow> = inspector.rows[start..end].to_vec();
    let cursor = inspector.cursor;
    let mut lines = Vec::with_capacity(rows.len());
    for (offset, row) in rows.into_iter().enumerate() {
        let index = start + offset;
        model
            .hits
            .add_row(inner, inner.y + offset as u16, 1, Hit::DiffRow(index));
        let line = match row {
            InspectorRow::Open => Line::from(vec![
                Span::styled(" ▸ ", Style::default().fg(t.accent)),
                Span::styled(
                    "Open commit in Review View",
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled("   Enter", Style::default().fg(t.muted)),
            ]),
            InspectorRow::Blank => Line::default(),
            InspectorRow::Heading(text) => Line::from(Span::styled(
                format!(" {text}"),
                Style::default()
                    .fg(t.ink_secondary)
                    .add_modifier(Modifier::BOLD),
            )),
            InspectorRow::Strong(text) => {
                let mut spans = vec![Span::raw(" ")];
                spans.extend(linked_spans(
                    model,
                    &text,
                    Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
                ));
                Line::from(spans)
            }
            InspectorRow::Text(text) | InspectorRow::Meta(text) => {
                let mut spans = vec![Span::raw(" ")];
                spans.extend(linked_spans(model, &text, Style::default().fg(t.ink)));
                Line::from(spans)
            }
            InspectorRow::File(file_index) => {
                let file = &inspector.detail.files[file_index];
                Line::from(vec![
                    Span::styled(
                        format!("  {} ", file.kind.badge()),
                        Style::default().fg(t.accent),
                    ),
                    Span::styled(file.path.clone(), Style::default().fg(t.ink)),
                    Span::styled(
                        format!("  {}", glintdiff_core::preview::changed_text(file)),
                        Style::default().fg(t.muted),
                    ),
                ])
            }
            InspectorRow::Parent { short, .. } => Line::from(vec![
                Span::styled("  Parent ", Style::default().fg(t.muted)),
                Span::styled(short, Style::default().fg(t.ink)),
                Span::styled("  Enter", Style::default().fg(t.muted)),
            ]),
            InspectorRow::Note(text) => Line::from(Span::styled(
                format!(" {text}"),
                Style::default().fg(t.warn),
            )),
        };
        let line = if index == cursor {
            crate::view::fill_row(line, t.cursor_style(), inner.width)
        } else {
            line
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines).style(t.surface_style()), inner);
    crate::view::render_scrollbar(
        frame,
        &t,
        inner,
        t.border_style(model.focus == FocusPane::Diff),
        inspector.len(),
        height,
        inspector.scroll,
    );
}

/// Draws the `File Info` tab from the one row model both frontends share
/// (`workspace_view::file_info_rows` plus the dossier rows). Only the rows in view are drawn.
pub fn render_file_info(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = model.tui_theme.clone();
    if model.file_info.is_empty() {
        let sentence = if model.file_dossier.loading {
            format!(
                " Reading {}…",
                model
                    .file_dossier
                    .requested
                    .as_deref()
                    .unwrap_or("the file")
            )
        } else if let Some(error) = &model.file_dossier.error {
            format!(" {error}")
        } else {
            " Select a repository file to see what it is.".to_string()
        };
        frame.render_widget(
            Paragraph::new(Line::styled(sentence, Style::default().fg(t.muted)))
                .style(t.panel_style()),
            area,
        );
        return;
    }
    let height = area.height as usize;
    let len = model.file_info.len();
    model.file_dossier.viewport = height;
    let cursor = model.inspector_cursor.min(len.saturating_sub(1));
    if cursor < model.file_dossier.scroll {
        model.file_dossier.scroll = cursor;
    } else if cursor >= model.file_dossier.scroll + height.max(1) {
        model.file_dossier.scroll = (cursor + 1).saturating_sub(height.max(1));
    }
    model.file_dossier.scroll = model
        .file_dossier
        .scroll
        .min(len.saturating_sub(height.max(1)));
    let start = model.file_dossier.scroll;
    let end = (start + height).min(len);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(end - start);
    for (offset, index) in (start..end).enumerate() {
        let row = &model.file_info[index];
        let line = if row.heading {
            Line::from(Span::styled(
                format!(" {}", row.value),
                Style::default()
                    .fg(t.ink_secondary)
                    .add_modifier(Modifier::BOLD),
            ))
        } else {
            let width = if row.file_history { 13 } else { 10 };
            let mut spans = vec![Span::styled(
                // The action row's label is the widest; a column of 13 keeps a space after it.
                format!(" {:<width$}", row.label),
                Style::default().fg(t.muted),
            )];
            if row.commit.is_some() {
                spans.extend(crate::links::linked_spans(
                    model,
                    &row.value,
                    Style::default().fg(t.ink),
                ));
                model
                    .hits
                    .add_row(area, area.y + (offset as u16), 1, Hit::SideRow(index));
            } else if row.file_history {
                spans.push(Span::styled(
                    row.value.clone(),
                    Style::default().fg(t.accent),
                ));
                model
                    .hits
                    .add_row(area, area.y + (offset as u16), 1, Hit::SideRow(index));
            } else {
                spans.push(Span::styled(row.value.clone(), Style::default().fg(t.ink)));
            }
            Line::from(spans)
        };
        let line = if index == cursor && !row.heading {
            crate::view::fill_row(line, t.cursor_style(), area.width)
        } else {
            line
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines).style(t.panel_style()), area);
}
