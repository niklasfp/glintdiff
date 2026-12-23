//! The frame of the window: the title bar with the name of what is open, its four tabs and its
//! main button, the bar at the top of each tab's page, and which panes a page shows.
//!
//! A tab is not a state of its own. Overview and Changes are Review View, Code and History are
//! Repo View (`glintdiff_core::workspace_view`), and [`AppState::tab`] reads which one shows
//! from the view, the navigator's list and [`FrameUi::overview`]. Whatever changes one of
//! those, a jump, a ref to browse or a comparison, therefore shows the right tab.
//!
//! Each tab has one function that builds the bar of its page ([`page_bar`]): what a tab gets
//! for itself goes there or below it, never into the title bar, which is the same for every
//! tab. The strip on the left is `strip_ui`, the switcher under the name `switcher_ui`.

use std::cell::Cell;

use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::{DiffTarget, FileChangeKind};
use glintdiff_core::history::{FileHistory, HistorySubView};
use glintdiff_core::providers::publish_sends;
use glintdiff_core::pull_request::{review_phrase, review_title};
use glintdiff_core::store::{DerivedStatus, DiffSide};
use rune::{ChromeInsets, Cursor, El, Icon, ScrollAnchor, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use crate::focus_ui::{
    MAIN_PANE_KEY, NAV_PANE_KEY, NAV_SCROLL_KEY, OVERVIEW_SCROLL_KEY, SIDE_PANEL_KEY,
};
use crate::history_ui::{COMMIT_INSPECTOR_KEY, COMMIT_SCROLL_KEY, CommitInspector, ListRow};
use crate::links_ui::link_label;
use crate::open_items::HistoryPlace;
use crate::panel_toggle::{SidePanel, toggle_button};
use crate::places::MainPlace;
use crate::rows::NavRows;
use crate::strip_ui::{OpenKind, SETTINGS_ICON, STRIP_WIDTH};
use crate::theme::GuiTheme;
use crate::{
    AppState, InspectorTab, MIN_INSPECTOR_WIDTH, MIN_NAV_WIDTH, MainViewMode, NavScope,
    NavViewMode, PALETTE_INPUT_KEY, PUBLISH_INPUT_KEY, WorkspaceView,
};

/// The button with the name of what is open, which opens the switcher.
pub const NAME_BUTTON_KEY: &str = "titlebar-name";
/// The row of the four tabs.
pub const TABS_KEY: &str = "window-tabs";
/// The bar at the top of a tab's page.
pub const PAGE_BAR_KEY: &str = "page-bar";
/// The main button of what is open: Finish review, for a pull request.
pub const PRIMARY_ACTION_KEY: &str = "btn-primary-action";
/// What the main button of a pull request says.
const FINISH_REVIEW: &str = "Finish review";

/// The narrowest the main pane gets before a pane beside it folds away.
const MIN_MAIN_WIDTH: f32 = 340.0;
/// The line between two panes that is dragged to resize them.
pub(crate) const SPLITTER_WIDTH: f32 = 5.0;

/// The four tabs of whatever is open. Home and Settings have none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowTab {
    /// What the pull request, worktree or comparison is, and where it stands.
    Overview,
    /// The changed files and their diffs, with comments and the assistant beside them.
    Changes,
    /// Every file of the repository, with its outline and what is known about it.
    Code,
    /// The commits, branches, worktrees and tags of the repository.
    History,
}

impl WindowTab {
    pub const ALL: [Self; 4] = [Self::Overview, Self::Changes, Self::Code, Self::History];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Changes => "Changes",
            Self::Code => "Code",
            Self::History => "History",
        }
    }

    /// The element of the tab in the title bar.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Overview => "tab-overview",
            Self::Changes => "tab-changes",
            Self::Code => "tab-code",
            Self::History => "tab-history",
        }
    }

    /// The key that shows the tab.
    pub const fn digit(self) -> &'static str {
        match self {
            Self::Overview => "1",
            Self::Changes => "2",
            Self::Code => "3",
            Self::History => "4",
        }
    }

    pub fn from_digit(digit: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tab| tab.digit() == digit)
    }

    /// What the side panel holds beside the tab's page, in the order of its own tabs. Overview
    /// and History have no side panel.
    pub const fn panel_tabs(self) -> &'static [InspectorTab] {
        match self {
            Self::Changes => &[
                InspectorTab::Comments,
                InspectorTab::AstSymbols,
                InspectorTab::Assistant,
            ],
            Self::Code => &[
                InspectorTab::AstSymbols,
                InspectorTab::FileInfo,
                InspectorTab::Assistant,
            ],
            Self::Overview | Self::History => &[],
        }
    }
}

/// A step from Changes to Code or back with `\`: where it started, and the line it went to.
/// While the reader has not moved from that line, the next `\` goes back to the start.
#[derive(Clone, Debug, PartialEq)]
struct Crossing {
    from: WindowTab,
    origin: MainPlace,
    landed: (String, u32),
}

/// Where in the file list the selected file was, and the file after it.
#[derive(Clone, Debug)]
struct ListPlace {
    /// The rows it is of ([`AppState::nav_rows_versioned`]).
    version: u64,
    path: String,
    /// The review status it was listed with; a file that is not a change has none.
    status: Option<DerivedStatus>,
    row: usize,
    next: Option<String>,
}

/// The pane of each tab that had the keyboard when the tab was left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TabKeyboard([Option<FocusPane>; WindowTab::ALL.len()]);

impl TabKeyboard {
    fn keep(&mut self, tab: WindowTab, pane: FocusPane) {
        self.0[tab as usize] = Some(pane);
    }

    /// The pane that gets the keyboard when `tab` shows. The first time that is the one with
    /// what the tab is for; Changes and Code have it in all three and keep `before`.
    fn pane_of(&self, tab: WindowTab, before: FocusPane) -> FocusPane {
        self.0[tab as usize].unwrap_or(match tab {
            WindowTab::Overview => FocusPane::Diff,
            WindowTab::History => FocusPane::Files,
            WindowTab::Changes | WindowTab::Code => before,
        })
    }
}

/// A pane that is to have the keyboard.
#[derive(Clone, Debug)]
struct OwedKeyboard {
    pane: FocusPane,
    /// The text field that has it, and when that was seen: the frame after that shows whether
    /// the field is still on screen.
    field: Option<(&'static str, f64)>,
}

/// The text of a field.
type FieldText = fn(&mut AppState) -> &mut TextEdit;

/// The text fields of the panes: the key each has whatever review shows, and its text. A field
/// that is not here loses the keyboard to whatever arrives while the reader types.
pub(crate) const PANE_FIELDS: [(&str, FieldText); 6] = [
    (crate::TREE_FILTER_INPUT_KEY, |s| &mut s.tree_filter_path),
    (crate::history_ui::COMMIT_FILTER_KEY, |s| {
        &mut s.history.filter
    }),
    (crate::branches_ui::BRANCH_FILTER_KEY, |s| {
        &mut s.branches.filter
    }),
    (crate::FIND_INPUT_KEY, |s| &mut s.find_input),
    (crate::symbols_ui::SYMBOL_FILTER_INPUT_KEY, |s| {
        &mut s.symbol_filter
    }),
    (crate::ASSISTANT_INPUT_KEY, |s| &mut s.assistant_input),
];

/// The field of a pane that has the keyboard. The field of a dialog is none.
fn field_with_keyboard(tx: &Tx) -> Option<&'static str> {
    let keys = PANE_FIELDS.iter().map(|(key, _)| *key);
    keys.filter(|_| tx.text_focused())
        .find(|key| tx.focus_within(key))
}

/// The pane that holds what has the keyboard.
fn pane_with_keyboard(tx: &Tx) -> Option<FocusPane> {
    [
        (NAV_PANE_KEY, FocusPane::Files),
        (MAIN_PANE_KEY, FocusPane::Diff),
        (SIDE_PANEL_KEY, FocusPane::Inspector),
    ]
    .into_iter()
    .find_map(|(key, pane)| tx.focus_within(key).then_some(pane))
}

/// What the frame knows beyond the view on screen.
#[derive(Default)]
pub struct FrameUi {
    /// Review View shows the Overview instead of the changes.
    pub(crate) overview: bool,
    /// The width of the window, as the last view was built for it. `0.0` before the first.
    pub(crate) window_width: Cell<f32>,
    /// The file list was brought back in a window that has no room for it beside the side
    /// panel: it shows in the panel's place.
    list_brought_out: bool,
    /// The History tab shows the chosen commit without the list.
    pub(crate) history_list_hidden: bool,
    /// The list History showed last: commits or branches.
    history_list: Option<HistorySubView>,
    /// The commit History showed, while another tab does.
    history_commit: Option<CommitInspector>,
    /// The cursor of History's list and the file its commits are of, while another tab shows.
    history_cursor: ListRow,
    history_file: Option<FileHistory>,
    /// What History showed when this review was left for another one, until its tab is shown.
    history_again: Option<HistoryPlace>,
    /// Where the main pane was when Changes or Code was left.
    pub(crate) changes_place: Option<MainPlace>,
    pub(crate) code_place: Option<MainPlace>,
    crossing: Option<Crossing>,
    /// A pane is to get the keyboard ([`AppState::give_owed_keyboard`]).
    keyboard_owed: Option<OwedKeyboard>,
    /// The field of a pane that had the keyboard in the last poll, and the one that had it when
    /// the dialog that is open now was opened over it.
    field: Option<&'static str>,
    field_below_dialog: Option<&'static str>,
    /// The pane that had the keyboard on each tab.
    pub(crate) keyboard: TabKeyboard,
    /// How far the Overview is scrolled. Once it is gone from the screen this says nothing of
    /// it any more: `overview_again` does.
    pub(crate) overview_scroll: crate::focus_ui::TrackedScroll,
    /// How far the Overview is to be scrolled when it is on screen the next time.
    pub(crate) overview_again: Option<f32>,
    overview_on_screen: bool,
    /// How far the commit of History is scrolled.
    pub(crate) commit_scroll: crate::focus_ui::TrackedScroll,
    /// The commit in the pane, by the number of its rows, and the scroll offset at which its
    /// list was last asked for the row at the top.
    commit_on_screen: Option<u64>,
    commit_asked_at: Option<f32>,
    /// The next polls ask in any case: the app moved the pane, and Rune does not always report
    /// a scroll the app asked for.
    commit_ask_again: u8,
    /// The cursor's row of History's list is brought into view when the list is on screen.
    history_list_again: bool,
    list_place: Option<ListPlace>,
}

impl FrameUi {
    /// The frame for another review: how the window is laid out stays, and where the reader
    /// was in the review left behind goes.
    pub(crate) fn for_another_review(&self) -> Self {
        Self {
            window_width: self.window_width.clone(),
            list_brought_out: self.list_brought_out,
            history_list_hidden: self.history_list_hidden,
            field: self.field,
            field_below_dialog: self.field_below_dialog,
            // The element of the Overview is the same one: the new review starts at its top.
            overview_again: Some(0.0),
            ..Self::default()
        }
    }

    /// How far down the Overview is, or was when it was last on screen.
    pub(crate) fn overview_offset(&self) -> f32 {
        self.overview_again
            .unwrap_or_else(|| self.overview_scroll.get().offset[1])
    }

    /// The app moves the open commit: which row is at its top is asked in any case.
    pub(crate) fn commit_was_moved(&mut self) {
        self.commit_ask_again = 2;
    }

    #[cfg(test)]
    pub(crate) fn take_history_commit(&mut self) -> Option<CommitInspector> {
        self.history_commit.take()
    }
}

/// The panes beside the main one, each with the width it has when it shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Panes {
    pub list: Option<f32>,
    pub panel: Option<f32>,
}

/// Which panes fit beside the main pane in a page `room` points wide. When both are wanted and
/// do not fit, the file list folds away, or the side panel while the list was asked for
/// (`list_first`). The one that shows gives way until the main pane has its room.
fn fit_panes(room: f32, list: Option<f32>, panel: Option<f32>, list_first: bool) -> Panes {
    let taken = |width: Option<f32>| width.map_or(0.0, |w| w + SPLITTER_WIDTH);
    if room - taken(list) - taken(panel) >= MIN_MAIN_WIDTH {
        return Panes { list, panel };
    }
    let narrowed = |width: f32, least: f32| {
        width
            .min(room - MIN_MAIN_WIDTH - SPLITTER_WIDTH)
            .max(least.min(width))
    };
    match (list, panel) {
        (Some(list), Some(_)) if list_first => Panes {
            list: Some(narrowed(list, MIN_NAV_WIDTH)),
            panel: None,
        },
        (_, Some(panel)) => Panes {
            list: None,
            panel: Some(narrowed(panel, MIN_INSPECTOR_WIDTH)),
        },
        (Some(list), None) => Panes {
            list: Some(narrowed(list, MIN_NAV_WIDTH)),
            panel: None,
        },
        (None, None) => Panes::default(),
    }
}

impl AppState {
    // ----- Tabs ---------------------------------------------------------------------------

    /// The tab on screen, or under Home while it covers it.
    pub fn tab(&self) -> WindowTab {
        match self.view() {
            WorkspaceView::Review if self.frame.overview => WindowTab::Overview,
            WorkspaceView::Review => WindowTab::Changes,
            WorkspaceView::Repo if self.history.sub_view == HistorySubView::Files => {
                WindowTab::Code
            }
            WorkspaceView::Repo => WindowTab::History,
        }
    }

    /// Whether the main pane is a file: a diff or a source. Overview has none, and History
    /// shows commits.
    pub(crate) fn tab_shows_file(&self) -> bool {
        matches!(self.tab(), WindowTab::Changes | WindowTab::Code)
    }

    /// Shows `tab` as it was left: its file, line and scroll position, its list and its panel.
    pub fn show_tab(&mut self, tab: WindowTab, tx: Option<&mut Tx>) {
        if self.workspace.is_none() {
            return;
        }
        self.close_home();
        self.change_tab(tab, tx);
    }

    /// [`Self::show_tab`], but Home stays when it covers the review:
    /// for an answer that comes after the reader went there.
    pub(crate) fn change_tab(&mut self, tab: WindowTab, tx: Option<&mut Tx>) {
        let from = self.tab();
        if from == tab {
            return;
        }
        self.frame.crossing = None;
        self.keep_keyboard();
        match (from, tab) {
            (WindowTab::Overview, WindowTab::Changes) => {
                self.frame.overview = false;
                if self.frame.changes_place.is_none() && self.main_view_mode == MainViewMode::Source
                {
                    // Overview came after Code, and Changes has not been shown yet.
                    let shown = self.shown_path().map(str::to_string);
                    self.return_to_changes(shown, tx);
                } else {
                    self.show_changes_place_again();
                }
            }
            (WindowTab::Changes, WindowTab::Overview) => {
                self.remember_view_state();
                self.frame.overview = true;
            }
            (_, WindowTab::Overview) => {
                // No file is read for a tab that shows none: Changes opens its own.
                self.enter_view(WorkspaceView::Review);
                self.frame.overview = true;
            }
            (_, WindowTab::Changes) => {
                let shown = self.shown_path().map(str::to_string);
                self.enter_view(WorkspaceView::Review);
                self.return_to_changes(shown, tx);
            }
            (WindowTab::Code, WindowTab::History) => {
                self.remember_view_state();
                self.enter_history();
            }
            (WindowTab::History, WindowTab::Code) => {
                self.leave_history();
                self.nav_rows_changed();
                self.pending_nav_scroll = Some(self.views.memory().nav_scroll);
                self.return_to_code(None, tx);
            }
            (_, WindowTab::Code | WindowTab::History) => {
                let shown = self
                    .shown_path()
                    .map(str::to_string)
                    .zip(Some(self.cursor_line().map_or(1, |(_, line)| line)));
                self.enter_view(WorkspaceView::Repo);
                if tab == WindowTab::Code {
                    self.return_to_code(shown, tx);
                } else {
                    // No file is read for a tab that shows none: Code opens it.
                    self.pending_repo_handoff = shown;
                    self.enter_history();
                }
            }
        }
        self.keyboard_to_kept_pane();
        self.request_dossier_if_wanted();
    }

    /// The tab on screen is about to be left: its pane that has the keyboard gets it again.
    pub(crate) fn keep_keyboard(&mut self) {
        let (tab, pane) = (self.tab(), self.focused_pane());
        self.frame.keyboard.keep(tab, pane);
    }

    /// The tab on screen has just come there: the pane it was left in gets the keyboard, or
    /// will have it once nothing covers the tab any more.
    pub(crate) fn keyboard_to_kept_pane(&mut self) {
        let tab = self.tab();
        let pane = self.frame.keyboard.pane_of(tab, self.focused_pane());
        // Without a commit there is nothing beside History's list to have it in.
        let no_commit = self.history_place().commit.is_none();
        self.keyboard_to(if tab == WindowTab::History && no_commit {
            FocusPane::Files
        } else {
            pane
        });
    }

    /// `pane` is to have the keyboard, for whatever reason but a press or a key that says so
    /// ([`Self::focus_pane`]): a tab, a commit or a review came on screen, or what covered them
    /// is gone. Whether it gets it, and when, is for [`Self::give_owed_keyboard`] to say.
    ///
    /// It overtakes what was asked for by name before, also for something that is gone by now:
    /// the page gives the keyboard to Home below it, and Home can be closed in the same moment.
    /// While something is on top, what was asked for is on top too and stays asked for.
    pub(crate) fn keyboard_to(&mut self, pane: FocusPane) {
        if !self.dialog_open() && !self.covers_review() {
            self.pending_focus = None;
        }
        self.focus = pane;
        self.frame.keyboard_owed = Some(OwedKeyboard { pane, field: None });
    }

    /// Decides who has the keyboard after [`Self::keyboard_to`]. Called by the poll of every
    /// frame, so what is on top and what has the keyboard at that moment is what counts:
    ///
    /// - a dialog, Home or Settings keeps it, and the pane waits until they are gone;
    /// - a control that was asked for by name in the meantime gets it;
    /// - a text field keeps it for as long as it is on screen: what is typed is text, whatever
    ///   arrives meanwhile. Whether it still is shows in the next frame. The field under a
    ///   dialog has it again when the dialog closes;
    /// - otherwise the pane has it.
    pub(crate) fn give_owed_keyboard(&mut self, now: f64, tx: &mut Tx) {
        if self.covers_review() {
            self.frame.field = None;
            self.frame.field_below_dialog = None;
            return;
        }
        if self.dialog_open() {
            let below = self.frame.field.take();
            self.frame.field_below_dialog = self.frame.field_below_dialog.or(below);
            return;
        }
        let below = self.frame.field_below_dialog.take();
        self.frame.field = field_with_keyboard(tx);
        let Some(owed) = self.frame.keyboard_owed.take() else {
            return;
        };
        if self.pending_focus.is_some() {
            return;
        }
        if let Some((field, asked_at)) = owed.field {
            if now <= asked_at {
                // The frame that shows whether the field is still there has not been built.
                self.frame.keyboard_owed = Some(owed);
                return;
            }
            if self.frame.field == Some(field) {
                self.focus = pane_with_keyboard(tx).unwrap_or(owed.pane);
                return;
            }
        } else if let Some(field) = self.frame.field.or(below) {
            self.focus = pane_with_keyboard(tx).unwrap_or(owed.pane);
            self.frame.keyboard_owed = Some(OwedKeyboard {
                field: Some((field, now)),
                ..owed
            });
            // The field of another review is another element under the same key.
            tx.focus(field, false);
            tx.wake_after(std::time::Duration::ZERO);
            return;
        }
        // A field that was gone from the screen while it had the keyboard still says it has it,
        // and Rune would give it the keyboard when it is back, whoever has it by then.
        for (_, text) in PANE_FIELDS {
            text(self).focused = false;
        }
        self.focus = owed.pane;
        self.pending_focus = Some(self.pane_element_key(self.focused_pane()));
    }

    // ----- Where Overview and History are scrolled ----------------------------------------

    /// Puts the Overview and the open commit back where they were scrolled when they come on
    /// screen again, and notes where they are while they show. Called by the poll of every
    /// frame, so nothing that shows or covers a tab has to think of it.
    pub(crate) fn keep_tab_scroll(&mut self, tx: &mut Tx) -> bool {
        let tab = (self.workspace.is_some() && !self.covers_review()).then(|| self.tab());
        let mut moved = false;
        if tab == Some(WindowTab::Overview) {
            self.frame.overview_on_screen = true;
            if let Some(offset) = self.frame.overview_again.take() {
                tx.scroll_to_instant(OVERVIEW_SCROLL_KEY, 0.0, offset);
                moved = true;
            }
        } else if std::mem::take(&mut self.frame.overview_on_screen) {
            self.frame.overview_again = Some(self.frame.overview_offset());
        }
        if tab == Some(WindowTab::History) && self.history.inspector.is_some() {
            moved |= self.keep_commit_scroll(tx);
        } else {
            self.frame.commit_on_screen = None;
        }
        if tab == Some(WindowTab::History)
            && self.frame.history_list_again
            && let Some(row) = self.history_cursor_row_key()
        {
            self.frame.history_list_again = false;
            tx.scroll_into_view_in(NAV_SCROLL_KEY, row);
            moved = true;
        }
        moved
    }

    /// The key of the cursor's row in History's list, once the list has rows.
    fn history_cursor_row_key(&self) -> Option<String> {
        if self.history_is_commits() {
            return (!self.history.is_empty()).then(|| self.history_row_key(self.history.cursor));
        }
        let rows = self.branch_rows();
        (self.branches.cursor < rows.len()).then(|| rows.key(self.branches.cursor, self))
    }

    /// The part of [`Self::keep_tab_scroll`] for the commit in the pane.
    fn keep_commit_scroll(&mut self, tx: &mut Tx) -> bool {
        let Some(commit) = &self.history.inspector else {
            return false;
        };
        let shown = commit.version;
        if self.frame.commit_on_screen != Some(shown) {
            // It comes into the pane, which may still be scrolled as the one before was.
            self.frame.commit_on_screen = Some(shown);
            self.frame.commit_was_moved();
            match commit.top.clone() {
                Some((row, into)) => tx.scroll_to_anchor(ScrollAnchor::new(row, into)),
                None => tx.scroll_to_instant(COMMIT_SCROLL_KEY, 0.0, 0.0),
            }
            return true;
        }
        let offset = self.frame.commit_scroll.get().offset[1];
        if self.frame.commit_asked_at == Some(offset) && self.frame.commit_ask_again == 0 {
            return false;
        }
        self.frame.commit_asked_at = Some(offset);
        self.frame.commit_ask_again = self.frame.commit_ask_again.saturating_sub(1);
        tx.read_anchors(COMMIT_INSPECTOR_KEY, 1, move |s: &mut AppState, rows, _| {
            // Another commit came into the pane between the question and the answer.
            if let Some(commit) = s.history.inspector.as_mut().filter(|c| c.version == shown)
                && let Some(row) = rows.into_iter().next()
            {
                commit.top = Some((row.key, row.local_offset));
            }
        });
        false
    }

    /// The file of Changes again, in the scroll position the pane had when it was left.
    pub(crate) fn show_changes_place_again(&mut self) {
        self.pending_nav_scroll = Some(self.views.memory().nav_scroll);
        if !self.changes_are_listed() {
            return;
        }
        let returned = match self.frame.changes_place.take() {
            Some(place) => self.open_place(place),
            None => false,
        };
        if !returned && self.shown_path().is_none() {
            self.show_first_file();
        }
    }

    /// Changes comes back from Code or History: the file it showed, else the one Code showed
    /// (`shown`) when the review changes it, else its first one.
    pub(crate) fn return_to_changes(&mut self, shown: Option<String>, tx: Option<&mut Tx>) {
        if !self.changes_are_listed() {
            // It keeps its place until then ([`Self::arrive`]).
            self.main_view_mode = MainViewMode::Diff;
            return;
        }
        if let Some(place) = self.frame.changes_place.take()
            && self.open_place(place)
        {
            return;
        }
        let changed = |path: &String| self.entries.iter().any(|e| &e.stat.path == path);
        let path = shown.filter(changed).or_else(|| self.first_visible_path());
        match path {
            Some(path) => self.navigate_to_diff_target(path, 1, DiffSide::New, false, true, tx),
            None => {
                self.status_message = Some(tab_words(
                    glintdiff_core::workspace_view::NO_CHANGED_FILE_MESSAGE,
                ));
            }
        }
    }

    /// Code comes back from another tab: the file it showed, or the first time the one that was
    /// on screen (`shown`).
    pub(crate) fn return_to_code(&mut self, shown: Option<(String, u32)>, tx: Option<&mut Tx>) {
        self.main_view_mode = MainViewMode::Source;
        let place = self.frame.code_place.take();
        self.pending_repo_handoff = match place {
            Some(place) if self.open_place(place.clone()) => None,
            _ => shown.or_else(|| self.pending_repo_handoff.take()),
        };
        self.ensure_repo_files_loaded();
        if self.repo_files_loaded && self.repo_files_target.as_ref() == Some(&self.repo_target()) {
            self.resolve_repo_handoff(tx);
        }
    }

    /// The list and commit History showed come back; the first time it is the commits.
    pub(crate) fn enter_history(&mut self) {
        let list = self.frame.history_list.unwrap_or(HistorySubView::Commits);
        let commit = self.frame.history_commit.take();
        let cursor = std::mem::take(&mut self.frame.history_cursor);
        let file = self.frame.history_file.take();
        self.history.close_commit();
        self.show_history_list(list);
        self.history.file = file;
        self.history.go_to_row(cursor);
        if commit.is_some() {
            self.history.inspector = commit;
        }
        self.frame.history_list_again = true;
        self.show_history_again();
    }

    /// Where History is, or was when another tab came on screen.
    pub(crate) fn history_place(&self) -> HistoryPlace {
        // What History was left at, when its tab has not been shown since.
        if let Some(place) = &self.frame.history_again {
            return place.clone();
        }
        let read = |commit: &Option<CommitInspector>| commit.as_ref().map(CommitInspector::place);
        let path = |file: &Option<FileHistory>| file.as_ref().map(|f| f.path.clone());
        if self.tab() == WindowTab::History {
            HistoryPlace {
                list: Some(self.history.sub_view),
                query: self.history.log.request(),
                filter: self.history.filter.text.clone(),
                cursor: self.history.row(),
                file: path(&self.history.file),
                // One that is on its way is what the reader asked for last.
                commit: (self.history.opening.clone()).or_else(|| read(&self.history.inspector)),
            }
        } else {
            HistoryPlace {
                list: self.frame.history_list,
                query: self.history.log.request(),
                filter: self.history.filter.text.clone(),
                cursor: self.frame.history_cursor.clone(),
                file: path(&self.frame.history_file),
                commit: read(&self.frame.history_commit),
            }
        }
    }

    /// History as it was in a review that is opened again, for when its tab is shown. The
    /// commits are read then.
    pub(crate) fn keep_history_place(&mut self, place: HistoryPlace) {
        self.frame.history_list = place.list;
        self.history.log.query = place.query.clone();
        self.history.filter = TextEdit::new(place.filter.clone());
        self.frame.history_again = Some(place);
    }

    /// What History showed when the review was left is asked for: the history of the file it
    /// was of, and the commit that was open. The cursor goes to its row when the list is there.
    fn show_history_again(&mut self) {
        let Some(place) = self.frame.history_again.take() else {
            return;
        };
        if let Some(path) = place.file {
            self.history.file = Some(FileHistory::new(path.clone()));
            self.request_file_history(path, None, false);
        }
        self.history.go_to_row(place.cursor);
        if let Some(commit) = place.commit {
            self.open_commit_at(commit);
        }
    }

    /// The next time History shows it is `list` from its top, with no commit open.
    pub(crate) fn start_history_at(&mut self, list: HistorySubView) {
        self.frame.history_list = Some(list);
        self.frame.history_commit = None;
        self.frame.history_cursor = ListRow::default();
        self.frame.history_file = None;
        self.frame.history_again = None;
    }

    /// Another tab than History comes on screen: its commit and its place in the list are put
    /// aside, and the navigator lists files again.
    pub(crate) fn leave_history(&mut self) {
        if self.view() != WorkspaceView::Repo || self.history.sub_view == HistorySubView::Files {
            return;
        }
        self.keep_keyboard();
        let reads_file = self.history.file.as_ref().is_some_and(|file| file.loading);
        if self.history.opening.is_some() || reads_file {
            // The answer is not waited for: it is asked for again when the tab is back.
            self.frame.history_again = Some(self.history_place());
            self.history.opening = None;
        }
        self.frame.history_list = Some(self.history.sub_view);
        self.frame.history_cursor = self.history_place().cursor;
        self.history.cursor_again = None;
        self.frame.history_commit = self.history.inspector.take();
        self.frame.history_file = self.history.file.take();
        self.history.inspector_seq += 1;
        self.history.sub_view = HistorySubView::Files;
        self.history.version += 1;
    }

    /// A file is about to come into the main pane: a tab that shows none gives way to the one
    /// of its view that does.
    pub(crate) fn show_file_tab(&mut self) {
        match self.tab() {
            WindowTab::Overview => {
                self.keep_keyboard();
                self.frame.overview = false;
                self.pending_nav_scroll = Some(self.views.memory().nav_scroll);
            }
            WindowTab::History => {
                self.leave_history();
                self.nav_rows_changed();
                self.pending_nav_scroll = Some(self.views.memory().nav_scroll);
            }
            WindowTab::Changes | WindowTab::Code => return,
        }
        // The pane that had it can be gone: Overview and History have others.
        self.keyboard_to_kept_pane();
    }

    /// Why a key or command that acts on the file in the pane does nothing on this tab. Returns
    /// whether it may act.
    pub(crate) fn acts_on_tab_file(&mut self) -> bool {
        if self.tab_shows_file() {
            return true;
        }
        self.status_message = Some(format!(
            "{} shows no file. Press 2 for the changes or 3 for the code.",
            self.tab().label()
        ));
        false
    }

    // ----- Changes and Code at the same line ----------------------------------------------

    /// `\`: from Changes to the same file and line in Code, and back. From the tabs without a
    /// file it goes to the one beside them.
    pub fn cross_over(&mut self, tx: Option<&mut Tx>) {
        match self.tab() {
            WindowTab::Changes => self.see_in_code(tx),
            WindowTab::Code => self.see_in_changes(tx),
            WindowTab::Overview => self.show_tab(WindowTab::Changes, tx),
            WindowTab::History => self.show_tab(WindowTab::Code, tx),
        }
    }

    /// Goes back to where the last `\` started, when the reader is still on the line it went
    /// to. Returns whether it did.
    fn cross_back(&mut self, to: WindowTab) -> bool {
        let Some(crossing) = self.frame.crossing.take() else {
            return false;
        };
        let here = self
            .shown_path()
            .map(str::to_string)
            .zip(self.cursor_line().map(|(_, line)| line));
        if crossing.from != to || here.as_ref() != Some(&crossing.landed) {
            return false;
        }
        self.enter_view(match to {
            WindowTab::Code | WindowTab::History => WorkspaceView::Repo,
            WindowTab::Overview | WindowTab::Changes => WorkspaceView::Review,
        });
        if self.view() == WorkspaceView::Repo {
            self.main_view_mode = MainViewMode::Source;
            self.ensure_repo_files_loaded();
        }
        self.open_place(crossing.origin)
    }

    /// The new line that stands where line `old` was removed: the next one the diff keeps, or
    /// the last one above it.
    fn new_line_for_deleted(&self, old: u32) -> u32 {
        let Some(focused) = &self.focused else {
            return old;
        };
        let lines = || focused.diff.hunks.iter().flat_map(|hunk| hunk.lines.iter());
        let at = lines().position(|line| line.old_line == Some(old));
        at.and_then(|at| {
            lines()
                .skip(at)
                .find_map(|line| line.new_line)
                .or_else(|| lines().take(at).filter_map(|line| line.new_line).last())
        })
        .unwrap_or(1)
    }

    /// Opens the file and line of Changes in Code.
    fn see_in_code(&mut self, tx: Option<&mut Tx>) {
        let Some(path) = self.shown_path().map(str::to_string) else {
            self.show_tab(WindowTab::Code, tx);
            return;
        };
        if let Some(entry) = self.entries.iter().find(|e| e.stat.path == path) {
            if entry.stat.kind == FileChangeKind::Deleted {
                self.status_message = Some(format!(
                    "{path} was deleted: there is no file to show in Code."
                ));
                return;
            }
            if entry.stat.is_submodule() {
                self.status_message = Some(format!(
                    "{path} is a submodule pointer: Code has no file to show."
                ));
                return;
            }
        }
        if self.cross_back(WindowTab::Code) {
            return;
        }
        let origin = self.main_place();
        let line = match self.cursor_line() {
            Some((DiffSide::Old, old)) if self.main_view_mode == MainViewMode::Diff => {
                self.new_line_for_deleted(old)
            }
            Some((_, line)) => line,
            None => 1,
        };
        self.enter_view(WorkspaceView::Repo);
        self.main_view_mode = MainViewMode::Source;
        self.pending_repo_handoff = Some((path.clone(), line));
        self.ensure_repo_files_loaded();
        if self.repo_files_loaded && self.repo_files_target.as_ref() == Some(&self.repo_target()) {
            self.resolve_repo_handoff(tx);
        }
        self.frame.crossing = origin.map(|origin| Crossing {
            from: WindowTab::Changes,
            origin,
            landed: (path, line),
        });
    }

    /// Opens the file and line of Code in Changes: the diff of a changed file, with more
    /// context when the line is outside it, or the source of an unchanged one.
    pub(crate) fn see_in_changes(&mut self, tx: Option<&mut Tx>) {
        let Some(path) = self.shown_path().map(str::to_string) else {
            self.show_tab(WindowTab::Changes, tx);
            return;
        };
        if self.cross_back(WindowTab::Changes) {
            return;
        }
        let origin = self.main_place();
        let line = self.cursor_line().map_or(1, |(_, line)| line);
        self.enter_view(WorkspaceView::Review);
        self.navigate_to_diff_target(path.clone(), line, DiffSide::New, false, false, tx);
        self.frame.crossing = origin.map(|origin| Crossing {
            from: WindowTab::Code,
            origin,
            landed: (path, line),
        });
    }

    // ----- The panes beside the main one --------------------------------------------------

    /// The panes beside the main pane as the tab and the width of the window have them.
    pub fn panes(&self) -> Panes {
        let width = self.frame.window_width.get();
        let room = if width > 0.0 {
            width - STRIP_WIDTH
        } else {
            f32::INFINITY
        };
        let (list, panel) = match self.tab() {
            WindowTab::Overview => (false, false),
            WindowTab::Changes | WindowTab::Code => (self.nav_open, self.inspector_open),
            WindowTab::History => (!self.frame.history_list_hidden, false),
        };
        fit_panes(
            room,
            list.then_some(self.nav_width),
            panel.then_some(self.inspector_width),
            self.frame.list_brought_out,
        )
    }

    /// Whether the main pane is too narrow for the path of its file beside the header's
    /// buttons: the path then has a line of its own, and the buttons as many as they need.
    pub(crate) fn main_pane_is_narrow(&self, theme: &GuiTheme) -> bool {
        let width = self.frame.window_width.get();
        let beside = self.panes();
        let taken = |pane: Option<f32>| pane.map_or(0.0, |w| w + SPLITTER_WIDTH);
        width > 0.0
            && width - STRIP_WIDTH - taken(beside.list) - taken(beside.panel)
                < 50.0 * theme.fonts.small.size
    }

    /// The width of the list on the left, as it shows or would show.
    pub(crate) fn list_width(&self) -> f32 {
        self.panes().list.unwrap_or(self.nav_width)
    }

    /// The width of the side panel, as it shows or would show.
    pub(crate) fn panel_width(&self) -> f32 {
        self.panes().panel.unwrap_or(self.inspector_width)
    }

    /// Whether the file list, or History's list, is on screen.
    pub fn list_shown(&self) -> bool {
        self.panes().list.is_some()
    }

    /// Whether the side panel is on screen.
    pub fn panel_shown(&self) -> bool {
        self.panes().panel.is_some()
    }

    /// `b` / `⌘B`: hides or shows the list on the left. In a window too narrow for the list
    /// beside the side panel, it takes the panel's place and gives it back.
    pub fn toggle_file_list(&mut self) {
        match self.tab() {
            WindowTab::Overview => {
                self.status_message =
                    Some("The file list is beside the changes (2) and the code (3).".to_string());
            }
            WindowTab::History => {
                self.frame.history_list_hidden = !self.frame.history_list_hidden;
            }
            WindowTab::Changes | WindowTab::Code => {
                if !self.list_shown() {
                    self.nav_open = true;
                    self.frame.list_brought_out = true;
                } else if self.inspector_open && !self.panel_shown() {
                    self.frame.list_brought_out = false;
                } else {
                    self.nav_open = false;
                }
            }
        }
        self.settle_focus();
    }

    /// Hides or shows the side panel. Overview and History have none: Changes comes with it.
    pub fn toggle_side_panel(&mut self) {
        if !self.tab_shows_file() {
            self.show_panel(InspectorTab::Comments);
        } else if self.panel_shown() {
            self.inspector_open = false;
        } else {
            self.inspector_open = true;
            self.frame.list_brought_out = false;
        }
        self.settle_focus();
        self.request_dossier_if_wanted();
    }

    /// `i`: the comments beside the changes, or away with them. Code has no comments: there it
    /// is the side panel.
    pub fn toggle_comments(&mut self) {
        if self.tab() == WindowTab::Changes
            && !(self.panel_shown() && self.inspector_tab == InspectorTab::Comments)
        {
            self.show_panel(InspectorTab::Comments);
        } else {
            self.toggle_side_panel();
        }
    }

    /// Shows `tab` in the side panel, on the page that has it: this one, or the one beside it.
    pub(crate) fn show_panel(&mut self, tab: InspectorTab) {
        if tab == InspectorTab::PrAndIssues {
            self.show_tab(WindowTab::Overview, None);
            return;
        }
        match self.tab() {
            WindowTab::Overview => self.show_tab(WindowTab::Changes, None),
            WindowTab::History if tab == InspectorTab::Comments => {
                self.show_tab(WindowTab::Changes, None);
            }
            WindowTab::History => self.show_tab(WindowTab::Code, None),
            WindowTab::Changes | WindowTab::Code => {}
        }
        let tabs = self.tab().panel_tabs();
        self.inspector_open = true;
        self.frame.list_brought_out = false;
        self.inspector_tab = if tabs.contains(&tab) { tab } else { tabs[0] };
    }

    /// The side panel tab after or before the one that shows (`gt`, `gT`).
    pub(crate) fn step_panel_tab(&mut self, back: bool) {
        let tabs = self.tab().panel_tabs();
        let Some(last) = tabs.len().checked_sub(1) else {
            self.status_message = Some(format!("{} has no side panel.", self.tab().label()));
            return;
        };
        let at = tabs.iter().position(|t| *t == self.inspector_tab);
        let to = match (at, back) {
            (None, _) => 0,
            (Some(at), false) => (at + 1) % tabs.len(),
            (Some(0), true) => last,
            (Some(at), true) => at - 1,
        };
        self.show_inspector_tab(tabs[to]);
    }

    // ----- The next file ------------------------------------------------------------------

    /// `]`: opens the file after the selected one in the list, on Overview the one the review
    /// goes on with.
    pub fn open_next_file(&mut self, tx: &mut Tx) {
        match self.tab() {
            WindowTab::Overview => {
                self.show_tab(WindowTab::Changes, Some(tx));
                return;
            }
            WindowTab::History => {
                self.acts_on_tab_file();
                return;
            }
            WindowTab::Changes | WindowTab::Code => {}
        }
        let rows = self.nav_rows();
        let next = self.next_file_row(&rows);
        match next {
            Some(row) => self.set_nav_cursor(row, &rows, tx),
            None => self.status_message = Some("That was the last file of the list.".to_string()),
        }
    }

    /// The row of the file that follows the selected one in the list.
    ///
    /// A mark can take the selected file out of the list, or to another place in it. The next
    /// file then is the one that followed it before.
    fn next_file_row(&self, rows: &NavRows) -> Option<usize> {
        let row_of = |path: &str| {
            (0..rows.len()).find(|&row| rows.file_path(row, &self.entries) == Some(path))
        };
        let first_from =
            |from: usize| (from..rows.len()).find(|&r| rows.file_path(r, &self.entries).is_some());
        let selected = self.selected_path.as_deref()?;
        let at = row_of(selected);
        let was = self.frame.list_place.as_ref().filter(|was| {
            let moved = self.nav_mode == NavViewMode::FlatUnreviewed
                && was.status != self.status_of(selected);
            was.path == selected && (at.is_none() || moved)
        });
        match (was, at) {
            (Some(was), _) => {
                let next = was.next.as_deref()?;
                // Without it, what stands in its place now.
                row_of(next).or_else(|| first_from(was.row))
            }
            (None, Some(at)) => first_from(at + 1),
            (None, None) => first_from(0),
        }
    }

    fn status_of(&self, path: &str) -> Option<DerivedStatus> {
        let entry = self.entries.iter().find(|entry| entry.stat.path == path)?;
        Some(entry.status)
    }

    /// Notes where in the list the selected file is and what follows it, for as long as it has
    /// the status it was selected with. Called by the poll of every frame; it looks again only
    /// when the list or the selection has changed.
    pub(crate) fn track_list_place(&mut self) {
        let Some(path) = self.selected_path.clone().filter(|_| self.tab_shows_file()) else {
            return;
        };
        let (rows, version) = self.nav_rows_versioned();
        let before = self
            .frame
            .list_place
            .as_ref()
            .filter(|was| was.path == path);
        if before.is_some_and(|was| was.version == version) {
            return;
        }
        let status = self.status_of(&path);
        if before.is_some_and(|was| was.status != status) {
            return;
        }
        let file = |row: usize| rows.file_path(row, &self.entries);
        let Some(row) = (0..rows.len()).find(|&row| file(row) == Some(&path)) else {
            return;
        };
        let next = (row + 1..rows.len()).find_map(file).map(str::to_string);
        self.frame.list_place = Some(ListPlace {
            version,
            path,
            status,
            row,
            next,
        });
    }

    // ----- What the title bar says --------------------------------------------------------

    /// How many comments the pull request's Finish review sends: the ones that are not on the
    /// host yet.
    fn comments_to_send(&self) -> usize {
        self.all_comments
            .iter()
            .filter(|comment| publish_sends(comment))
            .count()
    }
}

// ----- Icons ------------------------------------------------------------------------------

/// Two commits of a branch and the arrow that brings them to another: a pull request.
pub(crate) static PULL_REQUEST_ICON: Icon = Icon {
    name: "glintdiff-pull-request",
    view: 15.0,
    body: concat!(
        r#"<circle cx="4" cy="3.5" r="1.7" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<circle cx="4" cy="11.5" r="1.7" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<circle cx="11" cy="11.5" r="1.7" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<path d="M4 5.2V9.8M11 9.8V6A2 2 0 0 0 9 4H7M8.6 2.2 6.8 4 8.6 5.8" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
    ),
};

/// A branch that leaves a line of commits.
pub(crate) static BRANCH_ICON: Icon = Icon {
    name: "glintdiff-branch",
    view: 15.0,
    body: concat!(
        r#"<circle cx="4.5" cy="3.5" r="1.7" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<circle cx="4.5" cy="11.5" r="1.7" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<circle cx="10.5" cy="4.5" r="1.7" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<path d="M4.5 5.2V9.8M10.5 6.2C10.5 8.4 4.5 7.4 4.5 9.8" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round"/>"#
    ),
};

/// Two lines side by side: a comparison.
pub(crate) static COMPARE_ICON: Icon = Icon {
    name: "glintdiff-compare",
    view: 15.0,
    body: concat!(
        r#"<path d="M2 4.5H11M8.8 2.3 11 4.5 8.8 6.7" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
        r#"<path d="M13 10.5H4M6.2 8.3 4 10.5 6.2 12.7" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
    ),
};

/// A magnifying glass: the command palette.
static SEARCH_ICON: Icon = Icon {
    name: "glintdiff-search",
    view: 15.0,
    body: concat!(
        r#"<circle cx="6.5" cy="6.5" r="4" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<path d="M9.5 9.5 13 13" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round"/>"#
    ),
};

/// The shortcut `key` with the platform's modifier, as a tooltip says it.
pub(crate) fn shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

// ----- The title bar ----------------------------------------------------------------------

/// The least room the name of what is open keeps; a longer one is cut.
const NAME_MIN_WIDTH: f32 = 90.0;
/// The room at both ends of the title bar and between its parts.
const TITLE_BAR_PADDING: f32 = 8.0;
const TITLE_BAR_GAP: f32 = 8.0;
/// The room inside a tab and inside the main button, on each side of its label.
const TAB_PADDING: f32 = 12.0;
/// The room between two tabs.
const TAB_GAP: f32 = 2.0;

/// The title bar: the name of what is open, its tabs, the palette and the main button. Where
/// they do not fit side by side, with large fonts in a narrow window, the tabs have a line of
/// their own below the rest.
pub(crate) fn render_title_bar(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    insets: ChromeInsets,
) -> El {
    // Clear of the macOS window controls, and of the caption buttons Rune draws at the other
    // end on Windows and Linux.
    let (leading, trailing) = (insets.leading.max(0.0), insets.trailing.max(0.0));
    let inset = |key: &'static str, width: f32| {
        (width > 0.0).then(|| el().key(key).w(width).h(1.0).window_drag())
    };
    let tabs = (s.workspace.is_some() && !s.covers_review()).then(|| tabs(s, theme, kit));
    let window = s.frame.window_width.get();
    let one_line = window <= 0.0 || title_bar_width(s, theme, kit) + leading + trailing <= window;
    let slot = |key: &'static str, child: El| col().key(key).pb(6.0).child(child);

    let mut line = row()
        .key("titlebar-line")
        .w_full()
        .min_h(insets.height.max(40.0))
        .px(TITLE_BAR_PADDING)
        .gap(TITLE_BAR_GAP)
        .items_end()
        .window_drag()
        .children(inset("titlebar-leading-inset", leading))
        .child(
            slot("titlebar-name-slot", name_button(s, theme, kit))
                .min_w(NAME_MIN_WIDTH)
                .shrink()
                .window_drag(),
        );
    let mut below = None;
    match tabs {
        Some(tabs) if one_line => line = line.child(tabs),
        Some(tabs) => {
            below = Some(
                row()
                    .key("titlebar-tabs-line")
                    .w_full()
                    .px(TITLE_BAR_PADDING)
                    .items_end()
                    .window_drag()
                    .child(tabs),
            );
        }
        None => {}
    }
    line = line
        .child(
            el().key("titlebar-space")
                .grow(1.0)
                .min_w(0.0)
                .h(1.0)
                .window_drag(),
        )
        .child(slot("titlebar-palette-slot", palette_button(s, theme)))
        .children(primary_action(s, theme, kit).map(|action| slot("titlebar-action-slot", action)))
        .children(inset("titlebar-trailing-inset", trailing));
    col()
        .key("top-toolbar")
        .w_full()
        .window_drag()
        .fill(theme.bar)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
        .child(line)
        .children(below)
}

/// The width the parts of the title bar need side by side, without the window's own controls.
/// Every tab counts as the active one, whose label is bolder, so that the bar does not change
/// its shape with the tab.
fn title_bar_width(s: &AppState, theme: &GuiTheme, kit: &Kit) -> f32 {
    let strong = |label: &str| rune::text::advance(label, theme.ui_semibold(kit));
    let count = |n: usize, gap: f32| match n {
        0 => 0.0,
        n => gap + rune::text::advance(&n.to_string(), theme.small(kit)),
    };
    let tabs: f32 = WindowTab::ALL
        .map(|tab| strong(tab.label()) + 2.0 * TAB_PADDING)
        .iter()
        .sum::<f32>()
        + TAB_GAP * (WindowTab::ALL.len() - 1) as f32
        + count(s.summary.total_files, 6.0);
    let palette = theme.fonts.ui.line_height + 10.0;
    let mut width = 2.0 * TITLE_BAR_PADDING + NAME_MIN_WIDTH + tabs + palette;
    // Between the name, the tabs, the space, the palette and the insets at both ends.
    let mut gaps = 5.0;
    if s.external.pull_request.is_some() {
        width += strong(FINISH_REVIEW) + 2.0 * TAB_PADDING + count(s.comments_to_send(), 8.0);
        gaps += 1.0;
    }
    width + gaps * TITLE_BAR_GAP
}

/// The name of what is open, or of the page over it. A press opens the switcher.
fn name_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let side = theme.fonts.small.line_height;
    let mut name = row().gap(6.0).center_y().min_w(0.0).shrink();
    let strong = |label: String| {
        text(label)
            .truncate()
            .min_w(0.0)
            .font(theme.ui_semibold(kit))
            .color(theme.ink)
    };
    let quiet = |label: String| {
        text(label)
            .truncate()
            .min_w(0.0)
            .font(theme.ui(kit))
            .color(theme.muted)
    };
    let spoken = match s.open_title() {
        _ if s.settings.open => {
            name = name
                .child(icon(&SETTINGS_ICON, side).color(theme.muted).a11y_hidden())
                .child(strong("Settings".to_string()));
            "Settings".to_string()
        }
        _ if s.home.open => {
            name = name.child(strong("Home".to_string()));
            "Home".to_string()
        }
        None => {
            name = name.child(strong("Home".to_string()));
            "Home".to_string()
        }
        Some(title) => {
            let mut spoken = title.spoken();
            name = name
                .child(
                    icon(title.kind.icon(), side)
                        .color(theme.muted)
                        .a11y_hidden(),
                )
                .child(quiet(title.repository));
            if let OpenKind::PullRequest(number) = title.kind {
                name = name.child(quiet(format!("#{number}")));
            }
            name = name.child(strong(title.name));
            if let Some(badge) = s.worktree_badge() {
                spoken = format!("{spoken}, {badge}");
                name = name.child(
                    text(badge)
                        .key("toolbar-worktree-badge")
                        .truncate()
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.accent),
                );
            }
            spoken
        }
    };
    row()
        .key(NAME_BUTTON_KEY)
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label(format!("{spoken}: switch to something else"))
        .help(format!("Switch to something else ({})", shortcut("L")))
        .min_w(0.0)
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if s.open_pr.open {
            theme.selected_bg
        } else {
            theme.bar
        })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState| st.toggle_switcher())
        .child(name)
        .child(
            text("▾")
                .font(theme.small(kit))
                .color(theme.muted)
                .a11y_hidden(),
        )
}

/// The four tabs. The one that shows is joined to the page below it.
fn tabs(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = s.tab();
    let mut tabs = row()
        .key(TABS_KEY)
        .role("tablist")
        .label("Overview, Changes, Code, History")
        .focus_group()
        .focus_group_active(shown.key())
        .gap(TAB_GAP)
        .items_end();
    for tab in WindowTab::ALL {
        let active = tab == shown;
        let mut label = row().gap(6.0).center_y().child(
            text(tab.label())
                .font(if active {
                    theme.ui_semibold(kit)
                } else {
                    theme.ui(kit)
                })
                .color(if active {
                    theme.ink
                } else {
                    theme.ink_secondary
                }),
        );
        let mut spoken = tab.label().to_string();
        if tab == WindowTab::Changes && s.summary.total_files > 0 {
            spoken = match s.summary.total_files {
                1 => "Changes, 1 file".to_string(),
                n => format!("Changes, {n} files"),
            };
            label = label.child(
                text(s.summary.total_files.to_string())
                    .font(theme.small(kit))
                    .color(theme.muted),
            );
        }
        let button = row()
            .key(tab.key())
            .role("tab")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .label(spoken)
            .a11y_selected(active)
            .help(format!("{} ({})", tab.label(), tab.digit()))
            .px(TAB_PADDING)
            .py(7.0)
            .radius(7.0)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState, tx: &mut Tx| st.show_tab(tab, Some(tx)))
            .child(label);
        tabs = tabs.child(if active {
            button
                .fill(theme.panel)
                .border_sides([1.0, 1.0, 0.0, 1.0], theme.border)
        } else {
            button.hover(theme.hover)
        });
    }
    tabs
}

fn palette_button(s: &AppState, theme: &GuiTheme) -> El {
    let side = theme.fonts.ui.line_height;
    row()
        .key("btn-palette")
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label("Command palette")
        .help(format!("Command palette ({})", shortcut("K")))
        .padding(5.0)
        .radius(6.0)
        .fill(if s.palette_open {
            theme.selected_bg
        } else {
            theme.bar
        })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState, tx: &mut Tx| {
            if st.palette_open {
                st.palette_open = false;
            } else {
                st.open_palette();
                tx.focus_when_shown(PALETTE_INPUT_KEY, false);
            }
        })
        .child(
            icon(&SEARCH_ICON, side)
                .color(theme.ink_secondary)
                .a11y_hidden(),
        )
}

/// The one main button of what is open: Finish review for a pull request. Local work has none
/// yet; what it gets goes here.
fn primary_action(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.covers_review() {
        return None;
    }
    s.external.pull_request.as_ref()?;
    let count = s.comments_to_send();
    let mut label = row().gap(8.0).center_y().child(
        text(FINISH_REVIEW)
            .font(theme.ui_semibold(kit))
            .color(theme.on_accent),
    );
    if count > 0 {
        label = label.child(
            text(count.to_string())
                .font(theme.small(kit))
                .color(theme.on_accent),
        );
    }
    Some(
        row()
            .key(PRIMARY_ACTION_KEY)
            .role("button")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .label(match count {
                0 => "Finish review".to_string(),
                1 => "Finish review, 1 comment to send".to_string(),
                n => format!("Finish review, {n} comments to send"),
            })
            .help("Finish review (P)")
            .px(TAB_PADDING)
            .py(5.0)
            .radius(6.0)
            .fill(theme.accent)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState, tx: &mut Tx| {
                st.open_publish_modal();
                if st.publish_open {
                    tx.focus_when_shown(PUBLISH_INPUT_KEY, false);
                }
            })
            .child(label),
    )
}

/// A sentence of the core with this window's names: the core speaks of the two views the
/// terminal app shows, and this window has tabs in their place.
pub(crate) fn tab_words(sentence: &str) -> String {
    sentence
        .replace("Review View", "the Changes tab")
        .replace("Repo View", "the Code tab")
}

// ----- The bar of a page ------------------------------------------------------------------

/// The bar at the top of the tab's page, with what belongs to the page: the list's and the side
/// panel's toggles at its ends and the tab's own controls between them, which go onto further
/// lines in a narrow window.
pub(crate) fn page_bar(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let controls = row()
        .key("page-controls")
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .flex_wrap();
    let controls = match s.tab() {
        WindowTab::Overview => overview_bar(controls, s, theme, kit),
        WindowTab::Changes => changes_bar(controls, s, theme, kit),
        WindowTab::Code => code_bar(controls, s, theme, kit),
        WindowTab::History => history_bar(controls, s, theme, kit),
    };
    let mut bar = row()
        .key(PAGE_BAR_KEY)
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(8.0)
        .items_start()
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle);
    if s.tab() != WindowTab::Overview {
        bar = bar.child(toggle_button(SidePanel::Navigator, s, theme));
    }
    bar = bar.child(controls);
    if s.tab_shows_file() {
        bar = bar.child(toggle_button(SidePanel::Inspector, s, theme));
    }
    bar
}

/// A button of a page's bar.
fn bar_button(
    key: &'static str,
    label: impl Into<String>,
    active: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .key(key)
        .px(8.0)
        .py(4.0)
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .fill(if active {
            theme.selected_bg
        } else {
            theme.panel
        })
        .border(
            1.0,
            if active {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .child(text(label.into()).font(theme.small(kit)).color(if active {
            theme.accent
        } else {
            theme.ink_secondary
        }))
}

/// What is compared with what, and the pull request and issue it is about as links.
fn review_facts(controls: El, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(ws) = &s.workspace else {
        return controls;
    };
    let branch = review_title(&ws.context, s.external.pull_request.as_ref());
    let mut controls = controls.child(
        text(format!("{branch} -> {}", ws.context.base_ref))
            .key("review-branches")
            .truncate()
            .min_w(0.0)
            .font(theme.small(kit))
            .color(theme.ink_secondary),
    );
    if let Some(pr) = &s.external.pull_request {
        controls = controls.child(
            link_label(format!("PR #{}", pr.number), Some(&pr.url), theme)
                .key("toolbar-pr-link")
                .font(theme.small(kit))
                .color(theme.ink),
        );
    }
    if let Some(issue) = &s.external.primary_issue {
        controls = controls.child(
            link_label(issue.key.clone(), issue.url.as_deref(), theme)
                .key("toolbar-issue-link")
                .font(theme.small(kit))
                .color(theme.ink),
        );
    }
    controls
}

/// How far the review has come.
fn progress_text(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    text(format!(
        "{}/{} reviewed · {} stale · {} notes",
        s.summary.reviewed_files,
        s.summary.total_files,
        s.summary.stale_files,
        s.summary.open_comments + s.summary.addressed_comments
    ))
    .key("toolbar-progress-text")
    .font(theme.small(kit))
    .color(theme.muted)
}

fn overview_bar(controls: El, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    review_facts(controls, s, theme, kit).child(progress_text(s, theme, kit))
}

/// The bar of Changes: what is compared, the progress, what part of the work the list holds,
/// and how a diff is drawn.
fn changes_bar(controls: El, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut controls = review_facts(controls, s, theme, kit)
        .child(progress_text(s, theme, kit))
        .child(el().grow(1.0).min_w(0.0).h(1.0));
    // A pull request or a comparison is not one of the checked-out branch's modes: it has its
    // own pill, and the mode buttons next to it go back to the checked-out branch.
    if !s.config.target.is_checked_out() {
        controls = controls.child(
            row()
                .key("mode-pull-request")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.selected_bg)
                .border(1.0, theme.accent)
                .child(
                    text(s.config.target.label())
                        .font(theme.small(kit))
                        .color(theme.accent),
                ),
        );
    }
    for (key, label, target) in [
        ("mode-branch", "Branch+WT", DiffTarget::BranchAndWorkingTree),
        ("mode-committed", "Committed", DiffTarget::CommittedOnly),
        (
            "mode-uncommitted",
            "Uncommitted",
            DiffTarget::UncommittedOnly,
        ),
        ("mode-since", "Since Review", DiffTarget::SinceLastReview),
    ] {
        let active = s.config.target == target;
        controls = controls.child(bar_button(key, label, active, theme, kit).on_press(
            move |st: &mut AppState| {
                st.request_target_switch(target.clone());
            },
        ));
    }
    controls
        .child(
            bar_button("btn-layout", s.diff_layout.label(), false, theme, kit)
                .on_press(|st: &mut AppState| st.diff_layout = st.diff_layout.toggle()),
        )
        .child(
            bar_button("btn-ws", "-w", s.diff_opts.ignore_whitespace, theme, kit)
                .on_press(|st: &mut AppState| st.toggle_whitespace()),
        )
}

/// Says that the files are read from the object database, for a review that is not of the
/// checked-out branch.
fn snapshot_badge(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let ws = s.workspace.as_ref()?;
    if s.config.target.is_checked_out() {
        return None;
    }
    let phrase = review_phrase(&ws.context);
    Some(
        row()
            .key("repo-snapshot-badge")
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(theme.panel)
            .border(1.0, theme.border_subtle)
            .child(
                text(format!("{phrase} snapshot · read-only"))
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            ),
    )
}

/// The bar of Code: whether the files are read-only, and the way to what the review changes.
fn code_bar(controls: El, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let chip = glintdiff_core::workspace_view::repo_chip_label(
        s.summary.total_files,
        s.summary.total_additions,
        s.summary.total_deletions,
    )
    .replace("Review", WindowTab::Changes.label());
    review_facts(controls, s, theme, kit)
        .children(snapshot_badge(s, theme, kit))
        .child(el().grow(1.0).min_w(0.0).h(1.0))
        .child(
            bar_button("repo-review-chip", chip, false, theme, kit)
                .help("Show the changes (2)")
                .on_press(|st: &mut AppState, tx: &mut Tx| {
                    st.show_tab(WindowTab::Changes, Some(tx));
                }),
        )
}

fn history_bar(controls: El, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    review_facts(controls, s, theme, kit).children(snapshot_badge(s, theme, kit))
}

/// What History shows beside its list while no commit is chosen.
pub(crate) fn no_commit_pane(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let hint = match s.history.sub_view {
        HistorySubView::Branches => {
            "Enter browses the files of a branch or tag, c compares it, v lists its commits."
        }
        _ => "Choose a commit and press Enter to read it.",
    };
    let pane = col()
        .key(crate::focus_ui::MAIN_PANE_EMPTY_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .padding(24.0)
        .child(text(hint).wrap().font(theme.ui(kit)).color(theme.muted));
    crate::focus_ui::pane_region(pane, FocusPane::Diff, "Commit", s, theme)
}

/// The navigator lists the files `tab` shows.
pub(crate) const fn nav_scope_of(view: WorkspaceView) -> NavScope {
    match view {
        WorkspaceView::Repo => NavScope::AllFiles,
        WorkspaceView::Review => NavScope::Changed,
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn the_file_list_folds_away_first_and_comes_back_in_the_panels_place() {
        let (list, panel) = (Some(290.0), Some(310.0));
        // A wide window has room for everything.
        assert_eq!(fit_panes(1264.0, list, panel, false), Panes { list, panel });
        // 760 points without the strip: the panel stays, the list folds away.
        let narrow = 760.0 - STRIP_WIDTH;
        assert_eq!(
            fit_panes(narrow, list, panel, false),
            Panes { list: None, panel }
        );
        // Asked for, the list shows in the panel's place.
        assert_eq!(
            fit_panes(narrow, list, panel, true),
            Panes { list, panel: None }
        );
        // On its own the list fits, also when it was not asked for.
        assert_eq!(
            fit_panes(narrow, list, None, false),
            Panes { list, panel: None }
        );
    }

    #[test]
    fn a_pane_gives_way_to_the_main_pane_but_never_below_its_least_width() {
        let shown = fit_panes(700.0, Some(560.0), None, false).list.unwrap();
        assert_eq!(shown, 700.0 - MIN_MAIN_WIDTH - SPLITTER_WIDTH);
        let shown = fit_panes(400.0, None, Some(560.0), false).panel.unwrap();
        assert_eq!(shown, MIN_INSPECTOR_WIDTH);
    }

    #[test]
    fn every_tab_has_its_digit() {
        for tab in WindowTab::ALL {
            assert_eq!(WindowTab::from_digit(tab.digit()), Some(tab));
        }
        assert_eq!(WindowTab::from_digit("5"), None);
    }
}
