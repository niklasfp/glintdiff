//! The mouse in the terminal UI: where a click or a turn of the wheel lands, and what it does.
//!
//! The renderers record what they drew where in a [`HitMap`] while they draw a frame, the way
//! links are registered: the panes, the side panel's tabs, the rows in view of each list and
//! the items of a dialog. A click or a wheel turn is looked up in the map of the frame on the
//! screen, never worked out again from the layout, so it lands on what the reader saw. What it
//! then does goes through the same state transitions as the keys: a click on a pane is `Tab`
//! to it, a click on a row moves that pane's cursor there, and a click on a folder, a hidden
//! gap or the selected row of a list is `Enter`.

use std::cell::RefCell;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use unicode_width::UnicodeWidthStr;

use crate::settings::SettingsSection;
use crate::state::{
    AppModel, DiffVisualRow, Effect, FocusPane, InspectorTab, Msg, NavRow, Overlay,
};

/// Rows the wheel scrolls per notch.
pub const WHEEL_ROWS: usize = 3;

/// What a cell of the frame on the screen belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// Anywhere in a pane, its border included.
    Pane(FocusPane),
    /// A tab label of the side panel.
    Tab(InspectorTab),
    /// A row of the file navigator: its index in `nav_rows`.
    NavRow(usize),
    /// A row of the Branches navigator: its index in its rows.
    BranchRow(usize),
    /// A line's gutter mark in Repo View's Source: the row the line is in and the line.
    Gutter { row: usize, line: u32 },
    /// A line's blame in Repo View's Source: the row the line is in and the line.
    Blame { row: usize, line: u32 },
    /// A row of the main pane: its index in `diff_rows`.
    DiffRow(usize),
    /// The 1-column overview rail on the right edge of the diff/source pane.
    OverviewRail { top: u16, height: u16 },
    /// A selectable row of the side panel's tab: the cursor position it stands for (a symbol
    /// row, a comment, an item of the PR tab, a draft or citation of the assistant).
    SideRow(usize),
    /// The filter row of the AST Symbols tab.
    SymbolFilter,
    /// A filter of the Comments tab: a click shows the comments it lets through.
    CommentFilter(glintdiff_core::review_threads::CommentFilter),
    /// Anywhere in a dialog: a click there does not reach the panes under it.
    Dialog,
    /// An item of a dialog's list: its index.
    DialogItem(usize),
    /// A section tab of Settings.
    SettingsSection(SettingsSection),
    /// A line of the body of Settings: its index among the section's lines.
    SettingsLine(usize),
    /// Text that names a key, such as a dialog's `Enter: publish`: a click is that key.
    Action(Action),
    /// A view's tab in the Review Queue: its index.
    QueueView(usize),
    /// The filter line of the Review Queue.
    QueueFilter,
    /// The list of what can be typed into a filter, which covers what is under it.
    FilterList,
    /// A line of that list: its index.
    FilterSuggestion(usize),
    /// What the card of a Code Mode request is about: the wheel scrolls it.
    PermissionRequest,
    /// The details of the Review Queue's selected pull request: the wheel scrolls them.
    QueueDetail,
}

/// What a click on text that names a key does: what that key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `Enter` in a dialog.
    Confirm,
    /// `Esc` in a dialog.
    Cancel,
    /// `Tab` in a dialog: the next choice.
    NextChoice,
    /// `!`: the report of the crash the banner names.
    OpenCrashReport,
    /// `y` in the crash report.
    CopyCrashReport,
    /// `o` in the crash report.
    ReportCrash,
    /// `d` in the crash report.
    DismissCrash,
    /// `r`, from the banner that says the files changed.
    Reload,
    /// `Esc`, from the banner that says another ref is browsed.
    ReturnToWorkingTree,
    /// `b`, from the header.
    ToggleFiles,
    /// `i`, from the header.
    ToggleSidePanel,
    /// A click on the header's `[Review | Repo]` switcher or its dirty summary.
    SetWorkspaceView(crate::state::WorkspaceView),
    /// `gw`, from the header's worktree badge: the Worktree Switcher.
    OpenWorktrees,
    /// "Discard and switch" in the question before a switch of review.
    DiscardSwitch,
    /// `r` in the Review Queue.
    QueueRefresh,
    /// `ga`, from the `AI` tab's `[Ask | Code]` toggle.
    ToggleAssistantMode,
    /// `gy`, from the footer's line about a request whose card is not on screen.
    ShowPermissionRequest,
    /// Settings at the Assistant section, from the `AI` tab's note about Code Mode's agent.
    OpenAssistantSettings,
    /// `o` in the About dialog: the repository's page.
    OpenAboutRepository,
    /// A button of the Code Mode permission card (`y`, `Y`, `n`).
    Permission {
        id: u64,
        decision: glintdiff_core::assistant::code_mode::PermissionDecision,
    },
}

impl Action {
    fn msg(self) -> Msg {
        match self {
            Self::Confirm => Msg::OverlayConfirm,
            Self::Cancel => Msg::OverlayCancel,
            Self::NextChoice => Msg::OverlayTab,
            Self::OpenCrashReport => Msg::OpenCrashReport,
            Self::CopyCrashReport => Msg::CopyCrashReport,
            Self::ReportCrash => Msg::ReportCrashOnGitHub,
            Self::DismissCrash => Msg::DismissCrashNotice,
            Self::Reload => Msg::RequestReload,
            Self::ReturnToWorkingTree => Msg::ReturnToWorkingTree,
            Self::ToggleFiles => Msg::ToggleNavPane,
            Self::ToggleSidePanel => Msg::ToggleInspector,
            Self::SetWorkspaceView(view) => Msg::SetWorkspaceView(view),
            Self::OpenWorktrees => Msg::OpenWorktreeSwitcher,
            Self::DiscardSwitch => Msg::DiscardReviewSwitch,
            Self::QueueRefresh => Msg::Queue(crate::queue_view::QueueMsg::Refresh),
            Self::ToggleAssistantMode => Msg::ToggleAssistantMode,
            Self::ShowPermissionRequest => Msg::ShowPermissionRequest,
            Self::OpenAssistantSettings => Msg::OpenAssistantSettings,
            Self::OpenAboutRepository => Msg::OpenAboutRepository,
            Self::Permission { id, decision } => Msg::AnswerPermission { id, decision },
        }
    }
}

/// What one frame drew where, in drawing order: a later entry lies on top of an earlier one.
#[derive(Debug, Default)]
struct Frame {
    area: Rect,
    hits: Vec<(Rect, Hit)>,
}

/// The hit regions of the last frame drawn. Filled by the renderers through `&self`, as some
/// of them only borrow the model.
#[derive(Debug, Default)]
pub struct HitMap {
    frame: RefCell<Frame>,
}

impl HitMap {
    /// Starts the map of a new frame of `area`, forgetting the last one.
    pub fn begin_frame(&self, area: Rect) {
        let mut frame = self.frame.borrow_mut();
        frame.area = area;
        frame.hits.clear();
    }

    /// Records that `rect` shows `hit`. An empty rect records nothing.
    pub fn add(&self, rect: Rect, hit: Hit) {
        if rect.width > 0 && rect.height > 0 {
            self.frame.borrow_mut().hits.push((rect, hit));
        }
    }

    /// Records that the row at `y` of `area` shows `hit`, `height` rows tall, cut to `area`.
    pub fn add_row(&self, area: Rect, y: u16, height: u16, hit: Hit) {
        let bottom = area.bottom();
        if y < area.y || y >= bottom {
            return;
        }
        let height = height.min(bottom - y);
        self.add(Rect { y, height, ..area }, hit);
    }

    /// Records text drawn as `segments`, one after another from column `x` of row `y` and
    /// cut at column `right`: each segment with an action can be clicked.
    pub fn add_segments(&self, x: u16, y: u16, right: u16, segments: &[(&str, Option<Action>)]) {
        let mut at = x;
        for (text, action) in segments {
            let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
            let end = at.saturating_add(width).min(right);
            if let Some(action) = action
                && at < end
            {
                self.add(
                    Rect {
                        x: at,
                        y,
                        width: end - at,
                        height: 1,
                    },
                    Hit::Action(*action),
                );
            }
            at = at.saturating_add(width);
        }
    }

    /// The size of the frame the map is of.
    pub fn area(&self) -> Rect {
        self.frame.borrow().area
    }

    /// Everything at the cell `(column, row)`, bottom first.
    pub fn at(&self, column: u16, row: u16) -> Vec<Hit> {
        let at = Position::new(column, row);
        self.frame
            .borrow()
            .hits
            .iter()
            .filter(|(rect, _)| rect.contains(at))
            .map(|(_, hit)| *hit)
            .collect()
    }
}

/// Maps a `crossterm` mouse event to a message. A press of the left button, the wheel and a
/// move mean anything; dragging and releasing a button are dropped here, so they neither
/// reach the reducer nor wake a redraw. A move becomes a message only when the runtime sees
/// it take the pointer onto another link or off one, for the link's preview card.
pub fn map_mouse_event(event: MouseEvent) -> Option<Msg> {
    let (column, row) = (event.column, event.row);
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => Some(Msg::Click { column, row }),
        // The runtime keeps a move only when it takes the pointer onto another link or off
        // one (`link_card::hover_changes`), for the link's preview card.
        MouseEventKind::Moved => Some(Msg::PointerMoved { column, row }),
        MouseEventKind::ScrollDown => Some(Msg::Wheel {
            column,
            row,
            down: true,
        }),
        MouseEventKind::ScrollUp => Some(Msg::Wheel {
            column,
            row,
            down: false,
        }),
        _ => None,
    }
}

/// A click of the left button at `(column, row)`.
pub(crate) fn click(model: &mut AppModel, column: u16, row: u16) -> Vec<Effect> {
    // A link opens, as `Enter` on it does: the terminal sends the click here instead of
    // opening it while the mouse is taken.
    if let Some(url) = model
        .links
        .frame
        .iter()
        .find(|link| {
            link.y == row && column >= link.x && usize::from(column - link.x) < link.cells.len()
        })
        .map(|link| link.url.clone())
    {
        return vec![Effect::OpenUrl(url)];
    }
    let hits = model.hits.at(column, row);
    if let Some(Hit::Action(action)) = hits.iter().rev().find(|hit| matches!(hit, Hit::Action(_))) {
        return crate::state::update(model, action.msg());
    }
    if model.overlay != Overlay::None {
        if model.overlay == Overlay::FindInFile
            && let Some(Hit::OverviewRail { top, height }) = hits
                .iter()
                .rev()
                .find(|hit| matches!(hit, Hit::OverviewRail { .. }))
                .copied()
        {
            model.focus = FocusPane::Diff;
            let bucket = usize::from(row.saturating_sub(top));
            model.overview_rail_jump(bucket, usize::from(height));
            return Vec::new();
        }
        return click_dialog(model, &hits);
    }
    let mut effects = Vec::new();
    let target = hits
        .iter()
        .rev()
        .find(|hit| !matches!(hit, Hit::Pane(_)))
        .copied();
    if model.symbol_filter_has_keyboard() && target != Some(Hit::SymbolFilter) {
        // The field lets go of the keyboard and keeps what was typed.
        model.symbol_filter_focused = false;
    }
    // The pane first, as `Tab` would; then what in it was clicked.
    let pane = hits.iter().find_map(|hit| match hit {
        Hit::Pane(pane) => Some(*pane),
        _ => None,
    });
    let had_keyboard = pane == Some(model.focus);
    if let Some(pane) = pane {
        model.focus = pane;
        // So do the navigator's filters, when another pane takes the keyboard: what is typed
        // next is that pane's.
        if pane != FocusPane::Files {
            if model.history.filter_focused {
                effects.extend(crate::state::update(
                    model,
                    Msg::History(crate::history_view::HistoryMsg::FilterDone),
                ));
            }
            if model.branches.filter_focused {
                effects.extend(crate::state::update(
                    model,
                    Msg::Branch(crate::branches_view::BranchMsg::FilterDone),
                ));
            }
        }
    }
    let Some(target) = target else {
        return effects;
    };
    match target {
        Hit::Tab(tab) => {
            if model.inspector_tab != tab {
                effects.extend(crate::state::update(model, Msg::ShowInspectorTab(tab)));
            }
        }
        Hit::BranchRow(index) => {
            let was = model.branches.cursor == index;
            model.branches.cursor = index;
            model.branches.wheel_anchor = None;
            if was && had_keyboard {
                effects.extend(crate::state::update(
                    model,
                    Msg::Branch(crate::branches_view::BranchMsg::Activate),
                ));
            }
            return effects;
        }
        Hit::NavRow(index) => {
            if model.view() == crate::state::WorkspaceView::Repo
                && model.history.sub_view == glintdiff_core::history::HistorySubView::Branches
            {
                return effects;
            }
            if model.view() == crate::state::WorkspaceView::Repo && model.history.is_commits() {
                let was = model.history.cursor == index;
                model.history.cursor = index;
                model.history.wheel_anchor = None;
                if was && had_keyboard {
                    effects.extend(crate::state::update(
                        model,
                        Msg::History(crate::history_view::HistoryMsg::Activate),
                    ));
                }
                return effects;
            }
            let Some(row) = model.nav_rows.get(index) else {
                return effects;
            };
            let folder = matches!(row, NavRow::GroupHeader { .. } | NavRow::DirHeader { .. });
            model.nav_cursor = index;
            if folder {
                // Open or close it, as `Enter` does; the keyboard stays in the navigator.
                effects.extend(crate::state::update(model, Msg::SelectOrActivate));
            } else {
                // Select the file, as moving the cursor onto it does.
                crate::state::maybe_request_selected_file(model, &mut effects);
            }
        }
        Hit::DiffRow(index) => {
            if let Some(inspector) = &mut model.history.inspector {
                inspector.cursor = index.min(inspector.len().saturating_sub(1));
                return effects;
            }
            let Some(row) = model.diff_rows.get(index) else {
                return effects;
            };
            let gap = matches!(row, DiffVisualRow::ExpandGap { .. });
            model.diff_cursor = index;
            if gap {
                effects.extend(crate::state::update(model, Msg::SelectOrActivate));
            }
        }
        Hit::OverviewRail { top, height } => {
            let bucket = usize::from(row.saturating_sub(top));
            model.overview_rail_jump(bucket, usize::from(height));
        }
        Hit::Gutter { row, .. } => {
            model.diff_cursor = row;
            effects.extend(crate::state::update(model, Msg::OpenReviewAtLine));
        }
        Hit::Blame { row, .. } => {
            model.diff_cursor = row;
            model.focus = FocusPane::Diff;
            effects.extend(crate::state::update(
                model,
                Msg::Blame(crate::blame_view::BlameMsg::OpenCommit),
            ));
        }
        Hit::SideRow(index) => {
            let selected = if model.inspector_tab == InspectorTab::AstSymbols {
                let was = model.symbols.cursor() == index;
                model.symbols.set_cursor(index);
                was
            } else {
                let was = model.inspector_cursor == index;
                model.inspector_cursor = index;
                was
            };
            // A second click on the selected row is `Enter` on it. A first click into the
            // pane only shows where its cursor is.
            if selected && had_keyboard {
                effects.extend(crate::state::update(model, Msg::SelectOrActivate));
            }
        }
        Hit::SymbolFilter => {
            effects.extend(crate::state::update(
                model,
                Msg::SymbolFilter(crate::symbols_view::SymbolFilterMsg::Focus),
            ));
        }
        Hit::CommentFilter(filter) => {
            effects.extend(crate::state::update(model, Msg::SetCommentFilter(filter)));
        }
        Hit::Pane(_)
        | Hit::Dialog
        | Hit::DialogItem(_)
        | Hit::SettingsSection(_)
        | Hit::SettingsLine(_)
        | Hit::Action(_)
        | Hit::QueueView(_)
        | Hit::QueueFilter
        | Hit::FilterList
        | Hit::FilterSuggestion(_)
        | Hit::PermissionRequest
        | Hit::QueueDetail => {}
    }
    effects
}

/// A click while a dialog is open. Only the dialog's own items answer; a click anywhere else
/// does nothing, so a dialog is never closed or acted under by a stray click.
fn click_dialog(model: &mut AppModel, hits: &[Hit]) -> Vec<Effect> {
    let mut effects = Vec::new();
    if model.overlay == Overlay::ReviewQueue {
        return match crate::queue_view::click(hits) {
            Some(msg) => crate::state::update(model, Msg::Queue(msg)),
            None => effects,
        };
    }
    match hits.iter().rev().find(|hit| !matches!(hit, Hit::Dialog)) {
        Some(Hit::DialogItem(index)) => {
            let Some(selected) = dialog_selected(&model.overlay) else {
                return effects;
            };
            if selected == *index {
                return crate::state::update(model, Msg::OverlayConfirm);
            }
            // Step there as the keys do, so a dialog that acts on every step (the theme
            // picker previews each theme) does so for the one clicked.
            let (step, count) = if *index > selected {
                (Msg::MoveDown, index - selected)
            } else {
                (Msg::MoveUp, selected - index)
            };
            for _ in 0..count {
                effects.extend(crate::state::update(model, step.clone()));
            }
        }
        Some(Hit::SettingsLine(line)) => {
            let Overlay::Settings(st) = &model.overlay else {
                return effects;
            };
            if st.searching || st.editing.is_some() || st.confirm_remove.is_some() {
                return effects;
            }
            let Some(field) = crate::settings::field_at_line(model, st, *line) else {
                return effects;
            };
            let selected = st.field_index;
            // A click on the selected row is `Enter` on it; on another row it goes there.
            if field == selected {
                return crate::state::update(model, Msg::OverlayConfirm);
            }
            let (step, count) = if field > selected {
                (Msg::MoveDown, field - selected)
            } else {
                (Msg::MoveUp, selected - field)
            };
            for _ in 0..count {
                effects.extend(crate::state::update(model, step.clone()));
            }
        }
        Some(Hit::SettingsSection(section)) => {
            for _ in 0..SettingsSection::ALL.len() {
                match &model.overlay {
                    Overlay::Settings(st)
                        if st.section != *section
                            && st.search_query.trim().is_empty()
                            && !st.searching
                            && st.editing.is_none()
                            && st.confirm_remove.is_none() => {}
                    _ => break,
                }
                effects.extend(crate::state::update(model, Msg::OverlayTab));
            }
        }
        _ => {}
    }
    effects
}

/// The selected item of a dialog that is a list.
fn dialog_selected(overlay: &Overlay) -> Option<usize> {
    match overlay {
        Overlay::ModeSwitcher { selected, .. }
        | Overlay::ThemePicker { selected, .. }
        | Overlay::FuzzyJump { selected, .. }
        | Overlay::WorktreeSwitcher { selected }
        | Overlay::DefinitionPicker { selected, .. } => Some(*selected),
        _ => None,
    }
}

/// A turn of the wheel at `(column, row)`: the pane or dialog under the pointer scrolls, and
/// the keyboard stays where it is.
pub(crate) fn wheel(model: &mut AppModel, column: u16, row: u16, down: bool) -> Vec<Effect> {
    let hits = model.hits.at(column, row);
    if model.overlay == Overlay::ReviewQueue {
        if !hits.contains(&Hit::Dialog) {
            return Vec::new();
        }
        let mut effects = Vec::new();
        for msg in crate::queue_view::wheel(&hits, down) {
            effects.extend(crate::state::update(model, Msg::Queue(msg)));
        }
        return effects;
    }
    if model.overlay != Overlay::None {
        if !hits.contains(&Hit::Dialog) || !scrolls_with_keys(&model.overlay) {
            return Vec::new();
        }
        let step = if down { Msg::MoveDown } else { Msg::MoveUp };
        let mut effects = Vec::new();
        for _ in 0..WHEEL_ROWS {
            effects.extend(crate::state::update(model, step.clone()));
        }
        return effects;
    }
    let Some(pane) = hits.iter().find_map(|hit| match hit {
        Hit::Pane(pane) => Some(*pane),
        _ => None,
    }) else {
        return Vec::new();
    };
    match pane {
        FocusPane::Files => {
            if model.view() == crate::state::WorkspaceView::Repo && model.history.is_commits() {
                let max = model
                    .history
                    .len()
                    .saturating_sub(model.history.viewport.max(1));
                model.history.scroll = step(model.history.scroll, down).min(max);
                model.history.wheel_anchor = Some(model.history.cursor);
                return Vec::new();
            }
            if model.branches_shown() {
                let max = model
                    .branches
                    .len()
                    .saturating_sub(model.branches.viewport.max(1));
                model.branches.scroll = step(model.branches.scroll, down).min(max);
                model.branches.wheel_anchor = Some(model.branches.cursor);
                return Vec::new();
            }
            scroll_nav(model, down);
            Vec::new()
        }
        FocusPane::Diff if !model.preview.active => {
            if model.view() == crate::state::WorkspaceView::Repo
                && let Some(inspector) = &mut model.history.inspector
            {
                inspector.move_cursor(if down {
                    WHEEL_ROWS as isize
                } else {
                    -(WHEEL_ROWS as isize)
                });
                return Vec::new();
            }
            scroll_diff(model, down);
            Vec::new()
        }
        // The assistant's transcript scrolls from the bottom, and what the card of a request
        // that waits is about on its own, whichever of them the pointer is on.
        FocusPane::Inspector if model.inspector_tab == InspectorTab::Assistant => {
            if hits.contains(&Hit::PermissionRequest) {
                crate::code_mode_view::scroll_request(model, WHEEL_ROWS, down);
            } else if down {
                model.assistant_scroll = model.assistant_scroll.saturating_sub(WHEEL_ROWS);
            } else {
                model.assistant_scroll = model.assistant_scroll.saturating_add(WHEEL_ROWS);
            }
            Vec::new()
        }
        // The preview and the side panel's tabs scroll as their keys scroll them, with the
        // keyboard lent to them for the turn.
        FocusPane::Diff | FocusPane::Inspector => {
            let step = if down { Msg::MoveDown } else { Msg::MoveUp };
            if pane == FocusPane::Inspector && model.symbol_filter_has_keyboard() {
                return Vec::new();
            }
            let focus = model.focus;
            model.focus = pane;
            let mut effects = Vec::new();
            for _ in 0..WHEEL_ROWS {
                effects.extend(crate::state::update(model, step.clone()));
            }
            model.focus = focus;
            effects
        }
    }
}

/// Whether the arrow keys scroll or move through this dialog, so the wheel can too.
fn scrolls_with_keys(overlay: &Overlay) -> bool {
    matches!(
        overlay,
        Overlay::ModeSwitcher { .. }
            | Overlay::ThemePicker { .. }
            | Overlay::FuzzyJump { .. }
            | Overlay::WorktreeSwitcher { .. }
            | Overlay::DefinitionPicker { .. }
            | Overlay::DefinitionPeek { .. }
            | Overlay::CrashReport { .. }
            | Overlay::Settings(_)
            | Overlay::ReviewQueue
            | Overlay::Help { .. }
            | Overlay::CodeModeTrust { .. }
    )
}

/// Scrolls the navigator's view without moving its cursor: moving the cursor would select
/// another file. The view stays where the wheel left it until the cursor moves.
fn scroll_nav(model: &mut AppModel, down: bool) {
    let max = model
        .nav_rows
        .len()
        .saturating_sub(model.nav_viewport.max(1));
    model.nav_scroll = step(model.nav_scroll, down).min(max);
    model.nav_wheel_anchor = Some(model.nav_cursor);
}

/// Scrolls the main pane's view, taking the cursor along where it would leave the view, as
/// `less` and vim do: a key never acts on a line the reader cannot see. Moving that cursor
/// selects nothing.
fn scroll_diff(model: &mut AppModel, down: bool) {
    let len = model.diff_rows.len();
    if len == 0 {
        return;
    }
    let viewport = model.diff_viewport.max(1);
    model.diff_scroll = step(model.diff_scroll, down).min(len.saturating_sub(viewport));
    let last = (model.diff_scroll + viewport - 1).min(len - 1);
    model.diff_cursor = model.diff_cursor.clamp(model.diff_scroll, last);
}

fn step(scroll: usize, down: bool) -> usize {
    if down {
        scroll.saturating_add(WHEEL_ROWS)
    } else {
        scroll.saturating_sub(WHEEL_ROWS)
    }
}

/// Resolves the overview rail cell `(bucket, height)` under `(column, row)`, if any.
fn overview_rail_cell_at(model: &AppModel, column: u16, row: u16) -> Option<(usize, usize)> {
    if !matches!(model.overlay, Overlay::None | Overlay::FindInFile) {
        return None;
    }
    model
        .hits
        .at(column, row)
        .into_iter()
        .rev()
        .find_map(|hit| match hit {
            Hit::OverviewRail { top, height } if height > 0 => {
                Some((usize::from(row.saturating_sub(top)), usize::from(height)))
            }
            _ => None,
        })
}

/// Whether moving the pointer to `(column, row)` enters, leaves, or changes cells on the
/// overview rail.
pub(crate) fn overview_rail_hover_changes(model: &AppModel, column: u16, row: u16) -> bool {
    let next = overview_rail_cell_at(model, column, row).map(|(bucket, _)| bucket);
    next != model.overview_hover_cell
}

/// Updates overview rail hover status for `(column, row)`.
pub(crate) fn hover_overview_rail(model: &mut AppModel, column: u16, row: u16) {
    let cell = overview_rail_cell_at(model, column, row);
    model.overview_rail_hover(cell);
}
