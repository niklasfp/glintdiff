//! Repo View's `Branches` navigator in the terminal UI: the worktrees of the repository, its
//! local and remote branches, and its tags, with their filter, section headings and lazily
//! counted ahead/behind.
//!
//! The rows, their words and their order come from `glintdiff_core::refs`. This module decides
//! only what the terminal draws and which message a key sends; it never runs `gix`, counts a
//! walk or reads a ref itself.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use glintdiff_core::git::DiffTarget;
use glintdiff_core::history::{CommitLog, CommitScope};
use glintdiff_core::refs::{
    self, AHEAD_BEHIND_BATCH, AheadBehind, AheadBehindTip, BrowseRef, RefEntry, RefKind, RefList,
    WorktreeInfo,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::links::linked_spans;
use crate::mouse::Hit;
use crate::state::{AppModel, Effect, FocusPane, Msg, NavSubView, WorkspaceView};

/// The sections of the Branches navigator, in the order they are listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchSection {
    Worktrees,
    LocalBranches,
    RemoteBranches,
    Tags,
}

impl BranchSection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Worktrees => "Worktrees",
            Self::LocalBranches => RefKind::LocalBranch.label(),
            Self::RemoteBranches => RefKind::RemoteBranch.label(),
            Self::Tags => RefKind::Tag.label(),
        }
    }

    fn kind(self) -> Option<RefKind> {
        match self {
            Self::Worktrees => None,
            Self::LocalBranches => Some(RefKind::LocalBranch),
            Self::RemoteBranches => Some(RefKind::RemoteBranch),
            Self::Tags => Some(RefKind::Tag),
        }
    }
}

/// One row of the Branches navigator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchRow {
    /// The heading of a section that has rows.
    Section(BranchSection),
    /// A worktree, by its index in `AppModel::worktrees`.
    Worktree(usize),
    /// A branch or tag, by its index in `AppModel::branches.refs.rows`.
    Ref(usize),
    /// A sentence in place of rows: the list was cut, or there is nothing to show.
    Note(String),
}

/// What the `Branches` navigator holds.
pub struct BranchPane {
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
    pub scroll: usize,
    pub viewport: usize,
    pub filter_focused: bool,
    pub filter_draft: String,
    pub filter: String,
    pub rows: Vec<BranchRow>,
    /// The row the wheel left the view on: while the cursor stays there, the view stays.
    pub wheel_anchor: Option<usize>,
    /// The time the rows are read against, kept when the listing arrives so a frame never
    /// reads a clock.
    pub now: i64,
}

impl Default for BranchPane {
    fn default() -> Self {
        Self::new()
    }
}

impl BranchPane {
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
            scroll: 0,
            viewport: 20,
            filter_focused: false,
            filter_draft: String::new(),
            filter: String::new(),
            rows: Vec::new(),
            wheel_anchor: None,
            now: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// The row under the cursor, when it is one a key acts on.
    pub fn selected(&self) -> Option<BranchRow> {
        self.rows
            .get(self.cursor)
            .filter(|row| is_actionable(row))
            .cloned()
    }

    pub fn selected_ref(&self) -> Option<&RefEntry> {
        match self.selected() {
            Some(BranchRow::Ref(index)) => self.refs.rows.get(index),
            _ => None,
        }
    }

    pub fn selected_worktree<'a>(&self, model: &'a AppModel) -> Option<&'a WorktreeInfo> {
        match self.selected() {
            Some(BranchRow::Worktree(index)) => model.worktrees.get(index),
            _ => None,
        }
    }

    /// Rebuilds the rows from the refs, the worktrees and the filter, keeping the cursor on
    /// the row it was on by its key.
    pub fn rebuild(&mut self, worktrees: &[WorktreeInfo]) {
        let old_key = self.row_key(worktrees);
        let needle = self.filter.to_lowercase();
        let matches = |text: &str| needle.is_empty() || text.to_lowercase().contains(&needle);

        let mut rows = Vec::new();
        let worktrees_section: Vec<usize> = worktrees
            .iter()
            .enumerate()
            .filter(|(_, worktree)| {
                matches(&worktree.name)
                    || worktree.head_branch.as_deref().is_some_and(matches)
                    || worktree.issue_keys.iter().any(|key| matches(key))
            })
            .map(|(index, _)| index)
            .collect();
        if !worktrees_section.is_empty() {
            rows.push(BranchRow::Section(BranchSection::Worktrees));
            rows.extend(worktrees_section.into_iter().map(BranchRow::Worktree));
        }

        for section in [
            BranchSection::LocalBranches,
            BranchSection::RemoteBranches,
            BranchSection::Tags,
        ] {
            let kind = section.kind();
            let indexes: Vec<usize> = self
                .refs
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| Some(row.kind) == kind)
                .filter(|(_, row)| matches(&row.short_name) || matches(&row.tip_subject))
                .map(|(index, _)| index)
                .collect();
            if indexes.is_empty() {
                continue;
            }
            rows.push(BranchRow::Section(section));
            rows.extend(indexes.into_iter().map(BranchRow::Ref));
        }

        if self.refs.truncated {
            rows.push(BranchRow::Note(
                "More refs exist than are listed.".to_string(),
            ));
        }
        if rows.is_empty() {
            rows.push(BranchRow::Note(if self.loading {
                "Loading branches…".to_string()
            } else if let Some(error) = &self.error {
                format!("Branches: {error}")
            } else if self.filter.is_empty() {
                "No branches or tags.".to_string()
            } else {
                "No branch or tag matches the filter.".to_string()
            }));
        }
        self.rows = rows;
        self.cursor = old_key
            .and_then(|key| {
                self.rows
                    .iter()
                    .position(|row| self.key_of(row, worktrees) == Some(key.clone()))
            })
            .or_else(|| self.rows.iter().position(is_actionable))
            .unwrap_or(0);
        self.ensure_visible();
    }

    /// The key of the row under the cursor, for keeping it across a rebuild.
    fn row_key(&self, worktrees: &[WorktreeInfo]) -> Option<String> {
        self.rows
            .get(self.cursor)
            .and_then(|row| self.key_of(row, worktrees))
    }

    fn key_of(&self, row: &BranchRow, worktrees: &[WorktreeInfo]) -> Option<String> {
        match row {
            BranchRow::Worktree(index) => worktrees.get(*index).map(|worktree| worktree.key()),
            BranchRow::Ref(index) => self
                .refs
                .rows
                .get(*index)
                .map(|entry| entry.key().to_string()),
            BranchRow::Section(section) => Some(format!("section:{}", section.label())),
            BranchRow::Note(_) => None,
        }
    }

    fn actionable(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| is_actionable(row))
            .map(|(index, _)| index)
            .collect()
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let indexes = self.actionable();
        if indexes.is_empty() {
            self.cursor = 0;
            return;
        }
        let position = indexes
            .iter()
            .position(|index| *index >= self.cursor)
            .unwrap_or(indexes.len() - 1);
        let next = (position as isize + delta).clamp(0, (indexes.len() - 1) as isize) as usize;
        self.cursor = indexes[next];
        self.wheel_anchor = None;
        self.ensure_visible();
    }

    pub fn move_to(&mut self, edge: Edge) {
        let indexes = self.actionable();
        let index = match edge {
            Edge::Top => indexes.first().copied(),
            Edge::Bottom => indexes.last().copied(),
        };
        let Some(index) = index else {
            return;
        };
        self.cursor = index;
        self.wheel_anchor = None;
        self.ensure_visible();
    }

    pub fn ensure_visible(&mut self) {
        let height = self.viewport.max(1);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + height {
            self.scroll = self.cursor + 1 - height;
        }
    }

    /// Asks for the listing again; an answer to the last one is dropped by its number.
    pub fn request_refs(&mut self) -> Effect {
        self.seq += 1;
        self.loading = true;
        self.refs = RefList::default();
        self.counts_seq += 1;
        self.counts_in_flight = false;
        self.counts_error = None;
        self.pending_keys.clear();
        self.base = None;
        Effect::ListRefs { seq: self.seq }
    }

    /// The next ahead/behind batch: the rows in view first, then the rest, at most
    /// [`AHEAD_BEHIND_BATCH`]. `None` while nothing waits or an answer is on its way.
    pub fn next_counts(&mut self) -> Option<Effect> {
        if self.counts_in_flight || self.refs.rows.is_empty() {
            return None;
        }
        let mut keys = Vec::new();
        let in_view = self.scroll..self.scroll.saturating_add(self.viewport.max(1));
        for index in in_view {
            self.collect_tip(index, &mut keys);
        }
        for index in 0..self.rows.len() {
            self.collect_tip(index, &mut keys);
        }
        if keys.is_empty() {
            return None;
        }
        keys.truncate(AHEAD_BEHIND_BATCH);
        self.counts_seq += 1;
        self.counts_in_flight = true;
        self.pending_keys = keys.iter().map(|tip| tip.key.clone()).collect();
        Some(Effect::AheadBehind {
            seq: self.counts_seq,
            tips: keys,
        })
    }

    fn collect_tip(&self, row_index: usize, keys: &mut Vec<AheadBehindTip>) {
        let Some(BranchRow::Ref(index)) = self.rows.get(row_index) else {
            return;
        };
        let Some(entry) = self.refs.rows.get(*index) else {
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

    /// Whether the filter field has the keyboard.
    pub fn filter_has_keyboard(&self) -> bool {
        self.filter_focused
    }
}

/// An edge `gg` / `G` go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
}

fn is_actionable(row: &BranchRow) -> bool {
    matches!(row, BranchRow::Worktree(_) | BranchRow::Ref(_))
}

/// The message a key sends to the Branches navigator, when it belongs to it.
pub fn map_key(model: &AppModel, key: KeyEvent) -> Option<Msg> {
    if model.overlay != crate::state::Overlay::None || model.view() != WorkspaceView::Repo {
        return None;
    }
    if model.branches.filter_focused {
        return Some(Msg::Branch(match key.code {
            KeyCode::Enter | KeyCode::Esc => BranchMsg::FilterDone,
            KeyCode::Backspace => BranchMsg::FilterBackspace,
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                BranchMsg::FilterChar(ch)
            }
            _ => return None,
        }));
    }
    // A `g` prefix is resolved by the general key map, not by the row keys: `gc` and `gv`
    // must still work from the Branches navigator.
    if model.pending_g {
        return None;
    }
    // Esc is the one step back from Browse-at-Ref the banner promises, unless the side panel
    // has the keyboard: there it belongs to the tab (the AI tab's `Esc` stops the assistant).
    if key.code == KeyCode::Esc
        && model.is_read_only_browse()
        && model.focus != FocusPane::Inspector
    {
        return Some(Msg::ReturnToWorkingTree);
    }
    if model.history.sub_view != NavSubView::Branches || model.focus != FocusPane::Files {
        return None;
    }
    // Plain keys only: `Ctrl-C` still quits, `Ctrl-F` and `⌘F` still find, and `Alt-r` /
    // `Alt-c` belong to the search dialogs.
    if !key.modifiers.difference(KeyModifiers::SHIFT).is_empty() {
        return None;
    }
    match key.code {
        KeyCode::Enter => Some(Msg::Branch(BranchMsg::Activate)),
        KeyCode::Char('c') => Some(Msg::Branch(BranchMsg::Compare)),
        KeyCode::Char('v') => Some(Msg::Branch(BranchMsg::ViewCommits)),
        KeyCode::Char('f') => Some(Msg::Branch(BranchMsg::FocusFilter)),
        _ => None,
    }
}

/// The Branches message a key of the navigator stands for, when it has the keyboard.
pub fn from_nav_msg(model: &AppModel, msg: &Msg) -> Option<BranchMsg> {
    if model.overlay != crate::state::Overlay::None || model.view() != WorkspaceView::Repo {
        return None;
    }
    if model.history.sub_view != NavSubView::Branches || model.focus != FocusPane::Files {
        return None;
    }
    match msg {
        Msg::MoveDown => Some(BranchMsg::MoveDown),
        Msg::MoveUp => Some(BranchMsg::MoveUp),
        Msg::JumpTop => Some(BranchMsg::Top),
        Msg::JumpBottom => Some(BranchMsg::Bottom),
        Msg::HalfPageDown(rows) => Some(BranchMsg::MoveDownBy(*rows)),
        Msg::HalfPageUp(rows) => Some(BranchMsg::MoveUpBy(*rows)),
        Msg::SelectOrActivate => Some(BranchMsg::Activate),
        _ => None,
    }
}

/// Messages of the Branches navigator.
#[derive(Clone, Debug)]
pub enum BranchMsg {
    MoveDown,
    MoveUp,
    MoveDownBy(usize),
    MoveUpBy(usize),
    Top,
    Bottom,
    /// `Enter`: browse the selected worktree or ref.
    Activate,
    /// `c`: compare the selected row with the review's base.
    Compare,
    /// `v`: show the commits of the selected row.
    ViewCommits,
    FocusFilter,
    FilterChar(char),
    FilterBackspace,
    FilterDone,
    /// A listing arrived.
    RefsLoaded {
        seq: u64,
        refs: RefList,
        error: Option<String>,
    },
    /// Ahead/behind counts arrived.
    CountsLoaded {
        seq: u64,
        base: Option<String>,
        counts: Vec<(String, AheadBehind)>,
        error: Option<String>,
    },
}

/// Applies one Branches message.
pub fn update(model: &mut AppModel, msg: BranchMsg) -> Vec<Effect> {
    let mut effects = Vec::new();
    match msg {
        BranchMsg::MoveDown => model.branches.move_cursor(1),
        BranchMsg::MoveUp => model.branches.move_cursor(-1),
        BranchMsg::MoveDownBy(rows) => model.branches.move_cursor(rows as isize),
        BranchMsg::MoveUpBy(rows) => model.branches.move_cursor(-(rows as isize)),
        BranchMsg::Top => model.branches.move_to(Edge::Top),
        BranchMsg::Bottom => model.branches.move_to(Edge::Bottom),
        BranchMsg::FocusFilter => {
            model.branches.filter_focused = true;
            model.branches.filter_draft = model.branches.filter.clone();
        }
        BranchMsg::FilterChar(ch) => model.branches.filter_draft.push(ch),
        BranchMsg::FilterBackspace => {
            model.branches.filter_draft.pop();
        }
        BranchMsg::FilterDone => {
            model.branches.filter_focused = false;
            model.branches.filter = model.branches.filter_draft.clone();
            model.branches.scroll = 0;
            model.branches.rebuild(&model.worktrees);
        }
        BranchMsg::Activate => activate(model, &mut effects),
        BranchMsg::Compare => compare(model, &mut effects),
        BranchMsg::ViewCommits => view_commits(model, &mut effects),
        BranchMsg::RefsLoaded { seq, refs, error } => {
            if seq < model.branches.seq {
                return effects;
            }
            model.branches.loading = false;
            model.branches.refs = refs;
            model.branches.error = error;
            model.branches.now = chrono::Utc::now().timestamp();
            model.branches.counts_seq += 1;
            model.branches.counts_in_flight = false;
            model.branches.counts_error = None;
            model.branches.base = None;
            model.branches.rebuild(&model.worktrees);
        }
        BranchMsg::CountsLoaded {
            seq,
            base,
            counts,
            error,
        } => {
            if seq != model.branches.counts_seq {
                return effects;
            }
            let requested = std::mem::take(&mut model.branches.pending_keys);
            model.branches.counts_in_flight = false;
            match base {
                Some(base) => model.branches.base = Some(base),
                // There is no default branch to compare with: no later batch can find one.
                None => model.branches.refs.mark_all_counts_unavailable(),
            }
            if let Some(error) = error {
                model.branches.counts_error = Some(error);
            }
            model.branches.refs.apply_counts(&counts);
            let missing: Vec<String> = requested
                .into_iter()
                .filter(|key| !counts.iter().any(|(counted, _)| counted == key))
                .collect();
            model.branches.refs.mark_counts_unavailable(&missing);
        }
    }
    effects.extend(after_update(model));
    effects
}

/// Asks for the rows' counts once a listing has arrived or the reader moved, rows in view
/// first. A no-op when nothing waits or an answer is on its way.
pub fn after_update(model: &mut AppModel) -> Vec<Effect> {
    if model.view() != WorkspaceView::Repo || model.history.sub_view != NavSubView::Branches {
        return Vec::new();
    }
    model.branches.next_counts().into_iter().collect()
}

fn activate(model: &mut AppModel, effects: &mut Vec<Effect>) {
    match model.branches.selected() {
        Some(BranchRow::Worktree(index)) => {
            let worktree = model.worktrees.get(index).cloned();
            match worktree {
                Some(worktree) if worktree.is_switchable() => {
                    let Some(path) = worktree.path.clone() else {
                        return;
                    };
                    model.request_review_switch(
                        DiffTarget::BranchAndWorkingTree,
                        Some(path),
                        Some(format!("Switched to worktree {}.", worktree.name)),
                        None,
                        effects,
                    );
                }
                Some(worktree) if worktree.is_current => {
                    model.status_message = Some(format!(
                        "This is the worktree already open ({}).",
                        worktree.name
                    ));
                }
                Some(worktree) if worktree.is_prunable => {
                    model.status_message = Some(format!(
                        "{} is gone or its registration points nowhere: Git would prune it, so \
                         it cannot be opened.",
                        worktree.name
                    ));
                }
                Some(worktree) => {
                    model.status_message =
                        Some(format!("{} has no working tree to open.", worktree.name));
                }
                None => {}
            }
        }
        Some(BranchRow::Ref(_)) => {
            let browse = model.branches.selected_ref().and_then(BrowseRef::of_entry);
            match browse {
                Some(browse) => {
                    let label = browse.label.clone();
                    model.set_browse_ref(Some(browse), effects);
                    model.status_message = Some(format!("Browsing {label} · read-only."));
                }
                None => {
                    model.status_message =
                        Some("This branch has no commit to browse yet.".to_string());
                }
            }
        }
        _ => {}
    }
}

fn compare(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let base = model.review_base();
    match model.branches.selected() {
        Some(BranchRow::Worktree(index)) => {
            let target = model
                .worktrees
                .get(index)
                .filter(|worktree| worktree.is_comparable())
                .and_then(|worktree| {
                    refs::comparison_target(&base, worktree)
                        .map(|target| (worktree.clone(), target))
                });
            match target {
                Some((worktree, target)) => model.request_review_switch_in_view(
                    target,
                    WorkspaceView::Review,
                    None,
                    Some(format!(
                        "Comparing {} with {}.",
                        worktree.head_label(),
                        base
                    )),
                    None,
                    effects,
                ),
                None => {
                    model.status_message = Some(
                        "Only another worktree's branch or commit can be compared.".to_string(),
                    )
                }
            }
        }
        Some(BranchRow::Ref(_)) => {
            let target = model
                .branches
                .selected_ref()
                .and_then(|entry| entry.compare_target(&base).map(|target| (entry, target)));
            match target {
                Some((entry, target)) => {
                    let name = entry.short_name.clone();
                    model.request_review_switch_in_view(
                        target,
                        WorkspaceView::Review,
                        None,
                        Some(format!("Comparing {name} with {base}.")),
                        None,
                        effects,
                    );
                }
                None => {
                    model.status_message =
                        Some("This branch has no commit to compare yet.".to_string());
                }
            }
        }
        _ => {}
    }
}

fn view_commits(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let scope = match model.branches.selected() {
        Some(BranchRow::Ref(index)) => model
            .branches
            .refs
            .rows
            .get(index)
            .map(|entry| CommitScope::Ref(entry.full_name.clone())),
        Some(BranchRow::Worktree(index)) => model.worktrees.get(index).and_then(|worktree| {
            worktree
                .head_branch
                .as_ref()
                .map(|branch| CommitScope::Ref(format!("refs/heads/{branch}")))
                .or_else(|| worktree.head_oid.clone().map(CommitScope::Ref))
        }),
        _ => None,
    };
    let Some(scope) = scope else {
        model.status_message =
            Some("This row has no commit whose history can be shown.".to_string());
        return;
    };
    model.history.sub_view = NavSubView::Commits;
    model.history.file = None;
    model.history.log = CommitLog::new(scope);
    model.history.cursor = 0;
    model.history.scroll = 0;
    model.history.filter_focused = false;
    model.history.inspector = None;
    model.history.inspector_seq += 1;
    model.nav_scope = crate::state::NavScope::AllFiles;
    model.focus = FocusPane::Files;
    model.history.log_seq += 1;
    let query = model.history.log.request();
    let seq = model.history.log_seq;
    model.history.log.loading = true;
    effects.push(Effect::RequestCommitLog {
        seq,
        query,
        append: false,
    });
}

fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The Branches navigator: a filter line and the sections in view.
pub fn render_navigator(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = model.tui_theme.clone();
    let active = model.focus == FocusPane::Files;
    let title = if model.branches.refs.truncated {
        " Branches [cut] ".to_string()
    } else {
        " Branches ".to_string()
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
    let filter_line = if model.branches.filter_focused {
        let text = if model.branches.filter_draft.is_empty() {
            "type to filter".to_string()
        } else {
            model.branches.filter_draft.clone()
        };
        format!("filter: {text}_")
    } else if let Some(error) = &model.branches.counts_error {
        format!("counts: {error}")
    } else {
        let base = model.branches.base.as_deref().unwrap_or("default branch");
        format!("f filter · Enter browse · c compare · v commits · vs {base}")
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            cut(&format!(" {filter_line}"), width),
            Style::default().fg(if model.branches.filter_focused {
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
    model.branches.viewport = height;
    model.branches.ensure_visible();

    if model.branches.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " No branches or tags.".to_string(),
                Style::default().fg(t.muted),
            ))
            .style(t.panel_style()),
            list,
        );
        return;
    }

    let start = model.branches.scroll;
    let end = (start + height).min(model.branches.len());
    let mut lines = Vec::with_capacity(end - start);
    for (offset, index) in (start..end).enumerate() {
        let is_cursor = index == model.branches.cursor;
        if is_actionable(&model.branches.rows[index]) {
            model
                .hits
                .add_row(list, list.y + offset as u16, 1, Hit::BranchRow(index));
        }
        let row = model.branches.rows[index].clone();
        let line = match &row {
            BranchRow::Section(section) => Line::from(Span::styled(
                format!(" {}", section.label()),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            )),
            BranchRow::Worktree(index) => model
                .worktrees
                .get(*index)
                .map(|worktree| worktree_line(model, worktree, width))
                .unwrap_or_default(),
            BranchRow::Ref(index) => model
                .branches
                .refs
                .rows
                .get(*index)
                .map(|entry| ref_line(model, entry, width))
                .unwrap_or_default(),
            BranchRow::Note(note) => Line::from(Span::styled(
                format!(" {}", cut(note, width.saturating_sub(1))),
                Style::default().fg(t.muted),
            )),
        };
        let line = if is_cursor && is_actionable(&row) {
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
        model.branches.len(),
        height,
        model.branches.scroll,
    );
}

fn worktree_line(model: &AppModel, worktree: &WorktreeInfo, width: usize) -> Line<'static> {
    let t = &model.tui_theme;
    let base = Style::default().fg(t.ink);
    let mut spans = Vec::new();
    let marker = if worktree.is_current { "● " } else { "  " };
    spans.push(Span::styled(
        marker,
        Style::default().fg(if worktree.is_current {
            t.accent
        } else {
            t.muted
        }),
    ));
    spans.extend(linked_spans(model, &worktree.name, base));
    spans.push(Span::styled(
        format!(
            " · {}",
            cut(&worktree.head_label(), width.saturating_sub(12))
        ),
        Style::default().fg(t.muted),
    ));
    if worktree.is_current {
        spans.push(Span::styled(" current", Style::default().fg(t.accent)));
    }
    if worktree.is_locked {
        spans.push(Span::styled(" L", Style::default().fg(t.warn)));
    }
    if worktree.is_prunable {
        spans.push(Span::styled(" gone", Style::default().fg(t.warn)));
    }
    Line::from(spans)
}

fn ref_line(model: &AppModel, entry: &RefEntry, width: usize) -> Line<'static> {
    let t = &model.tui_theme;
    let base = Style::default().fg(t.ink);
    let mut spans = Vec::new();
    let marker = if entry.is_head { "● " } else { "  " };
    spans.push(Span::styled(
        marker,
        Style::default().fg(if entry.is_head { t.accent } else { t.muted }),
    ));
    spans.extend(linked_spans(model, &entry.short_name, base));
    if let Some(age) = entry.age_label(model.branches.now) {
        spans.push(Span::styled(
            format!(" {age}"),
            Style::default().fg(t.muted),
        ));
    }
    if entry.stale {
        spans.push(Span::styled(" stale", Style::default().fg(t.warn)));
    }
    match entry.ahead {
        Some(count) => spans.push(Span::styled(
            format!(" {}", count.label_compact()),
            Style::default().fg(t.info),
        )),
        None if entry.counts_unavailable => {
            spans.push(Span::styled(" n/a", Style::default().fg(t.muted)))
        }
        None if entry.is_branch() && entry.tip_oid.is_some() => {
            spans.push(Span::styled(" …", Style::default().fg(t.muted)))
        }
        None => {}
    }
    if entry.is_tag() {
        if let Some(target) = entry.target_label() {
            spans.push(Span::styled(
                format!(" → {target}"),
                Style::default().fg(t.muted),
            ));
        }
        if let Some(tagger) = &entry.tagger {
            spans.push(Span::styled(
                format!(" {}", cut(tagger, 16)),
                Style::default().fg(t.info),
            ));
        }
    }
    let subject = if entry.is_tag() {
        entry.annotation.as_deref().unwrap_or(&entry.tip_subject)
    } else {
        &entry.tip_subject
    };
    if !subject.is_empty() {
        let room = width.saturating_sub(24);
        if room >= 8 {
            spans.push(Span::styled(" · ", Style::default().fg(t.muted)));
            spans.extend(linked_spans(
                model,
                &cut(subject, room),
                Style::default().fg(t.muted),
            ));
        }
    }
    Line::from(spans)
}

/// Rows for the headless scenes: the sample refs of a repository, read at the sample clock.
#[doc(hidden)]
pub fn sample_pane() -> BranchPane {
    let mut pane = BranchPane::new();
    pane.refs = refs::sample_refs();
    pane.now = refs::SAMPLE_NOW;
    pane.base = Some("main".to_string());
    pane.viewport = 18;
    pane
}
