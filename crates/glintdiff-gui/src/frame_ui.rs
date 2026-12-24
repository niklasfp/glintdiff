//! The frame of the window: the title bar with the name of what is open, its two tabs and its
//! main button, the bar at the top of each tab's page, and which panes a page shows.
//!
//! The window shows two tabs, Overview and Code, and Code has three sides: what the review
//! changes, its commits, and all files. A side has everything a tab has (its own place, its
//! own keyboard, its own bar), so [`WindowTab`] names the Overview and the three sides alike;
//! `code_sides` draws the switch between the sides. In the code Changes is the side Changed,
//! History the side Commits and Code the side All files.
//!
//! A tab is not a state of its own. Overview and Changes are Review View, Code and History are
//! Repo View (`glintdiff_core::workspace_view`), and [`AppState::tab`] reads which one shows
//! from the view, whether History is open and [`FrameUi::overview`]. Whatever changes one of
//! those, a jump or a link, therefore shows the right one.
//!
//! Each tab has one function that builds the bar of its page ([`page_bar`]): what a tab gets
//! for itself goes there or below it, never into the title bar, which is the same for every
//! tab. The strip on the left is `strip_ui`, the switcher under the name `switcher_ui`.

use std::cell::Cell;

use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::FileChangeKind;
use glintdiff_core::pull_request::{review_phrase, review_title};
use glintdiff_core::store::{DerivedStatus, DiffSide};
use rune::{ChromeInsets, Cursor, El, Icon, ScrollAnchor, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use crate::changes_ui::BarLines;
use crate::commits_ui::{COMMIT_PANE_KEY, ListCursor};
use crate::finish_ui::SideForm;
use crate::focus_ui::{
    MAIN_PANE_KEY, NAV_PANE_KEY, NAV_SCROLL_KEY, OVERVIEW_SCROLL_KEY, SIDE_PANEL_KEY,
};
use crate::history_ui::{COMMIT_INSPECTOR_KEY, COMMIT_SCROLL_KEY, CommitFile, CommitInspector};
use crate::links_ui::link_label;
use crate::open_items::HistoryPlace;
use crate::panel_toggle::{SidePanel, toggle_button};
use crate::places::MainPlace;
use crate::rows::NavRows;
use crate::split_room::PutAway;
use crate::strip_ui::{OpenKind, SETTINGS_ICON};
use crate::switcher_folders::SwitcherFrom;
use crate::theme::GuiTheme;
use crate::{
    AppState, InspectorTab, MIN_INSPECTOR_WIDTH, MIN_NAV_WIDTH, MainViewMode, NavScope,
    NavViewMode, PALETTE_INPUT_KEY, WorkspaceView,
};

/// The button with the name of what is open, which opens the switcher.
pub const NAME_BUTTON_KEY: &str = "titlebar-name";
/// The row of the two tabs.
pub const TABS_KEY: &str = "window-tabs";
/// The Code tab in the title bar, whichever of its sides shows.
pub const CODE_TAB_KEY: &str = "tab-code";
/// The bar at the top of a tab's page.
pub const PAGE_BAR_KEY: &str = "page-bar";
/// The main button of what is open: Finish review for a pull request, else Hand off.
pub const PRIMARY_ACTION_KEY: &str = "btn-primary-action";

/// The narrowest the main pane gets before a pane beside it folds away.
pub(crate) const MIN_MAIN_WIDTH: f32 = 340.0;
/// The room of the line between two panes (`pane_line.rs`), which takes the pointer.
pub(crate) const SPLITTER_WIDTH: f32 = 9.0;

/// The Overview and the three sides of the Code tab. Home and Settings have none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowTab {
    /// What the pull request, worktree or comparison is, and where it stands.
    Overview,
    /// The side Changed: the files the review changes and their diffs, with comments and the
    /// assistant beside them.
    Changes,
    /// The side Commits: the commits of the review, and what each of them changed.
    History,
    /// The side All files: every file of the repository, with its outline and what is known
    /// about it.
    Code,
}

impl WindowTab {
    pub const ALL: [Self; 4] = [Self::Overview, Self::Changes, Self::History, Self::Code];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Changes => "Changed",
            Self::History => "Commits",
            Self::Code => "All files",
        }
    }

    /// What it shows, for the tooltip.
    pub const fn help(self) -> &'static str {
        match self {
            Self::Overview => "What this is and where it stands",
            Self::Changes => "The files the review changes",
            Self::History => "The commits of the review",
            Self::Code => "Every file of the repository",
        }
    }

    /// The element that shows it: a tab of the title bar, or a part of the switch between the
    /// sides of Code.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Overview => "tab-overview",
            Self::Changes => "side-changed",
            Self::History => "side-commits",
            Self::Code => "side-files",
        }
    }

    /// The key that shows the tab.
    pub const fn digit(self) -> &'static str {
        match self {
            Self::Overview => "1",
            Self::Changes => "2",
            Self::History => "3",
            Self::Code => "4",
        }
    }

    /// Whether the tab is about a review: the files at a commit have none.
    pub const fn is_of_review(self) -> bool {
        matches!(self, Self::Overview | Self::Changes)
    }

    pub fn from_digit(digit: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tab| tab.digit() == digit)
    }

    /// What the side panel holds beside the tab's page, in the order of its own tabs. Overview
    /// and History have no side panel.
    pub const fn panel_tabs(self) -> &'static [InspectorTab] {
        match self {
            Self::Changes => &[InspectorTab::Comments, InspectorTab::Assistant],
            Self::Code => &[InspectorTab::FileInfo, InspectorTab::Assistant],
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
pub(crate) const PANE_FIELDS: [(&str, FieldText); 7] = [
    (crate::TREE_FILTER_INPUT_KEY, |s| &mut s.tree_filter_path),
    (crate::SEARCH_INPUT_KEY, |s| &mut s.search_input),
    (crate::history_ui::COMMIT_FILTER_KEY, |s| {
        &mut s.history.filter
    }),
    (crate::FIND_INPUT_KEY, |s| &mut s.find_input),
    (crate::symbols_ui::SYMBOL_FILTER_INPUT_KEY, |s| {
        &mut s.symbol_filter
    }),
    (crate::ASSISTANT_INPUT_KEY, |s| &mut s.assistant_input),
    (crate::PUBLISH_INPUT_KEY, |s| &mut s.publish_summary),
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
        (COMMIT_PANE_KEY, FocusPane::Inspector),
    ]
    .into_iter()
    .find_map(|(key, pane)| tx.focus_within(key).then_some(pane))
}

/// What the frame knows beyond the view on screen.
#[derive(Default)]
pub struct FrameUi {
    /// Review View shows the Overview instead of the changes.
    pub(crate) overview: bool,
    /// The side of Code that showed last ([`AppState::code_side`]).
    pub(crate) side: Option<WindowTab>,
    /// The width of the window, as the last view was built for it. `0.0` before the first.
    pub(crate) window_width: Cell<f32>,
    /// The tab the last view was built for: a page that is another one now is at its place at
    /// once and does not slide there from where the page before it was.
    pub(crate) drawn_tab: Cell<Option<WindowTab>>,
    /// The file list was brought back in a window that has no room for it beside the side
    /// panel: it shows in the panel's place.
    pub(crate) list_brought_out: bool,
    /// How wide the message of a commit is, once it was changed by hand.
    pub(crate) commit_width: Option<f32>,
    /// Where the main pane was when Changes or Code was left.
    pub(crate) changes_place: Option<MainPlace>,
    pub(crate) code_place: Option<MainPlace>,
    /// Where it was in the diff of a commit when Commits was left.
    pub(crate) commits_place: Option<MainPlace>,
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
    /// How far the message of the open commit is scrolled.
    pub(crate) commit_scroll: crate::focus_ui::TrackedScroll,
    /// The commit whose message shows, by the number of its rows, and the scroll offset at which its
    /// list was last asked for the row at the top.
    commit_on_screen: Option<u64>,
    commit_asked_at: Option<f32>,
    /// The next polls ask in any case: the app moved the pane, and Rune does not always report
    /// a scroll the app asked for.
    commit_ask_again: u8,
    /// The cursor's row of the list of commits is brought into view when that is on screen.
    commit_list_again: bool,
    /// The file whose row is brought into view when the list of changed files is on screen,
    /// and at which moment that is due ([`AppState::bring_list_to_file`]).
    list_comes_at: Option<(String, ListComes)>,
    list_place: Option<ListPlace>,
}

/// When the list of changed files is brought to the file that was opened.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListComes {
    Now,
    WithFile,
    Last,
}

impl FrameUi {
    /// The frame for another review: how the window is laid out stays, and where the reader
    /// was in the review left behind goes.
    pub(crate) fn for_another_review(&self) -> Self {
        Self {
            window_width: self.window_width.clone(),
            drawn_tab: self.drawn_tab.clone(),
            list_brought_out: self.list_brought_out,
            commit_width: self.commit_width,
            field: self.field,
            field_below_dialog: self.field_below_dialog,
            // The element of the Overview is the same one: the new review starts at its top.
            overview_again: Some(0.0),
            ..Self::default()
        }
    }

    /// What tells the noted place of the selected file in the list from another one.
    pub(crate) fn list_place_key(&self) -> Option<(u64, usize)> {
        self.list_place.as_ref().map(|was| (was.version, was.row))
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

    /// The rows of the list of commits have moved: the one of its cursor comes into view.
    pub(crate) fn bring_commit_list(&mut self) {
        self.commit_list_again = true;
    }
}

/// The panes beside the main one, each with the width it has when it shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Panes {
    pub list: Option<f32>,
    pub panel: Option<f32>,
}

/// Which panes fit beside the main pane in a page `room` points wide. When both are wanted and
/// do not fit, the file list gets narrower, down to its least width. Where that is not enough
/// it folds away, or the side panel while the list was asked for (`list_first`). The one that
/// shows gives way until the main pane has its room.
pub(crate) fn fit_panes(
    room: f32,
    list: Option<f32>,
    panel: Option<f32>,
    list_first: bool,
) -> Panes {
    let taken = |width: Option<f32>| width.map_or(0.0, |w| w + SPLITTER_WIDTH);
    if room - taken(list) - taken(panel) >= MIN_MAIN_WIDTH {
        return Panes { list, panel };
    }
    if let (Some(wanted), Some(_)) = (list, panel) {
        let left = room - taken(panel) - SPLITTER_WIDTH - MIN_MAIN_WIDTH;
        let least = MIN_NAV_WIDTH.min(wanted);
        // The line of the panel stops where the list has its least width, give or take what
        // rounding does: the list must not fold away there.
        if left > least - 0.5 {
            return Panes {
                list: Some(left.max(least)),
                panel,
            };
        }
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
            WorkspaceView::Repo if !self.history.is_open() => WindowTab::Code,
            WorkspaceView::Repo => WindowTab::History,
        }
    }

    /// Whether the main pane is a file: a diff, a source, or on Commits what one commit changed
    /// in one. Overview has none.
    pub(crate) fn tab_shows_file(&self) -> bool {
        self.tab() != WindowTab::Overview
    }

    /// Shows `tab` as it was left: its file, line and scroll position, its list and its panel.
    pub fn show_tab(&mut self, tab: WindowTab, tx: Option<&mut Tx>) {
        if self.workspace.is_none() || tab.is_of_review() && self.refuses_review_of_files() {
            return;
        }
        self.close_home();
        self.change_tab(tab, tx);
    }

    /// [`Self::show_tab`], but Home stays when it covers the review:
    /// for an answer that comes after the reader went there.
    pub(crate) fn change_tab(&mut self, tab: WindowTab, tx: Option<&mut Tx>) {
        let from = self.tab();
        if from == tab || tab.is_of_review() && self.is_read_only_browse() {
            return;
        }
        self.frame.crossing = None;
        self.note_code_side();
        self.leave_line_open();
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
                self.leave_commits();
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
                    // It is read when All files shows.
                    self.pending_repo_handoff = shown;
                    self.enter_history();
                }
            }
        }
        self.keyboard_to_kept_pane();
        self.request_dossier_if_wanted();
        self.ask_for_overview();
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
        self.keyboard_to(pane);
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

    // ----- Where Overview and Commits are scrolled ----------------------------------------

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
        if self.message_shown() && tab.is_some() {
            moved |= self.keep_commit_scroll(tx);
        } else {
            self.frame.commit_on_screen = None;
        }
        if tab == Some(WindowTab::History)
            && self.frame.commit_list_again
            && self.list_shown()
            && let Some(row) = self.commit_cursor_key()
        {
            self.frame.commit_list_again = false;
            tx.scroll_into_view_in(NAV_SCROLL_KEY, row);
            moved = true;
        }
        if tab == Some(WindowTab::Changes) && self.list_shown() {
            moved |= self.bring_list_to_file(tx);
        }
        moved
    }

    /// Brings the row of the file that was opened from another tab into view: when the list
    /// comes on screen, and again when the file does and in the frame after it, because the
    /// symbols of the file take room from the list once both have been laid out.
    fn bring_list_to_file(&mut self, tx: &mut Tx) -> bool {
        let Some((path, stage)) = self.frame.list_comes_at.take() else {
            return false;
        };
        if self.selected_path.as_deref() != Some(path.as_str()) {
            return false;
        }
        let shown = self.shown_path() == Some(path.as_str());
        let next = match stage {
            ListComes::Now if !shown => Some(ListComes::WithFile),
            ListComes::WithFile if !shown => {
                self.frame.list_comes_at = Some((path, stage));
                return false;
            }
            ListComes::Now | ListComes::WithFile => Some(ListComes::Last),
            ListComes::Last => None,
        };
        let rows = self.nav_rows();
        let row = rows.row_of_file(&path, &self.entries);
        if let Some(row) = row {
            tx.scroll_into_view_in(NAV_SCROLL_KEY, rows.key(row, &self.entries));
            self.frame.list_comes_at = next.map(|next| (path, next));
        }
        row.is_some()
    }

    /// The list of changed files comes on screen with the row of `path` in view.
    pub(crate) fn list_comes_at(&mut self, path: &str) {
        self.frame.list_comes_at = Some((path.to_string(), ListComes::Now));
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
        let place = self.frame.code_place.take();
        self.main_view_mode = place
            .as_ref()
            .map_or(MainViewMode::Source, |place| place.view);
        if self.main_view_mode == MainViewMode::Diff && !self.changes_are_listed() {
            // The diff of a change that is not known yet ([`Self::arrive`]).
            self.frame.code_place = place;
            self.ensure_repo_files_loaded();
            return;
        }
        self.pending_repo_handoff = match place {
            Some(place) if self.waits_for_listing(&place) => Some((place.path, place.line)),
            Some(place) if self.open_place(place.clone()) => None,
            // Its diff showed, and it is no change any more.
            Some(place) => Some((place.path, place.line.max(1))),
            None => shown.or_else(|| self.pending_repo_handoff.take()),
        };
        self.ensure_repo_files_loaded();
        if self.repo_files_loaded && self.repo_files_target.as_ref() == Some(&self.repo_target()) {
            self.resolve_repo_handoff(tx);
        }
    }

    /// The commits come on screen: the list as it was left, and the diff that was in the pane.
    pub(crate) fn enter_history(&mut self) {
        self.park_pane();
        self.history.open();
        self.nav_scope = NavScope::AllFiles;
        self.frame.commit_list_again = true;
        self.refresh_commit_log();
        let again = self.history.again.take();
        let asked = again.as_ref().or(self.history.opening.as_ref());
        if asked.is_some_and(|commit| commit.file != CommitFile::Kept) {
            // The file in the pane was one of another commit.
            self.frame.commits_place = None;
        }
        if let Some(commit) = again {
            self.open_commit_at(commit);
        }
        if let Some(place) = self.frame.commits_place.take() {
            self.open_place(place);
        } else if self.history.opening.is_none() {
            self.show_newest_commit();
        }
    }

    /// Where the list of commits is, or was when another side came on screen.
    pub(crate) fn history_place(&self) -> HistoryPlace {
        let history = &self.history;
        let asked = history.again.clone().or_else(|| history.opening.clone());
        HistoryPlace {
            all_branches: history.all_branches,
            query: history.log.request(),
            filter: history.filter.text.clone(),
            cursor: history.cursor.clone(),
            cursor_at: history.cursor_at,
            // One that is on its way is what the reader asked for last.
            commit: asked.or_else(|| history.inspector.as_ref().map(CommitInspector::place)),
            before_open: history.before_open,
            files_folded: history.files_folded,
            every_file: history.every_file,
            folds: history.folds.clone(),
            message_open: history.message_open,
        }
    }

    /// The list of commits as it was in a review that is opened again, for when it is shown.
    /// The commits are read then.
    pub(crate) fn keep_history_place(&mut self, place: HistoryPlace) {
        self.history.all_branches = place.all_branches;
        self.history.log.query = place.query;
        self.history.filter = TextEdit::new(place.filter);
        self.history.cursor = place.cursor;
        self.history.cursor_at = place.cursor_at;
        self.history.before_open = place.before_open;
        self.history.files_folded = place.files_folded;
        self.history.every_file = place.every_file;
        self.history.folds = place.folds;
        self.history.message_open = place.message_open;
        self.history.again = place.commit;
    }

    /// Another side than Commits comes on screen: the diff in the pane is a place until it is
    /// back, and the pane has the file of the review again.
    pub(crate) fn leave_commits(&mut self) {
        self.remember_view_state();
        self.leave_history();
    }

    /// All files comes on screen in place of the commits, for a caller that says itself what
    /// the pane shows then.
    pub(crate) fn leave_commits_for_files(&mut self) {
        if self.tab() == WindowTab::History {
            self.keep_keyboard();
            self.leave_commits();
            self.nav_rows_changed();
            self.keyboard_to(FocusPane::Files);
        }
    }

    /// The part of [`Self::leave_commits`] for a caller that has remembered the view.
    pub(crate) fn leave_history(&mut self) {
        if self.tab() == WindowTab::History {
            self.history.close();
            self.unpark_pane();
        }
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
                self.leave_commits();
                self.nav_rows_changed();
                self.pending_nav_scroll = Some(self.views.memory().nav_scroll);
            }
            WindowTab::Changes | WindowTab::Code => return,
        }
        // The pane that had it can be gone: Overview and Commits have others.
        self.keyboard_to_kept_pane();
    }

    /// Why a key or command that acts on the file in the pane does nothing on this tab. Returns
    /// whether it may act.
    pub(crate) fn acts_on_tab_file(&mut self) -> bool {
        if self.tab_shows_file() {
            return true;
        }
        self.status_message = Some(format!(
            "{} shows no file. Press 2 for the changed files or 4 for all files.",
            self.tab().label()
        ));
        false
    }

    // ----- Changes and Code at the same line ----------------------------------------------

    /// `\`: from Changes to the same file and line in Code, and back. From the tabs without a
    /// file it goes to the one beside them.
    pub fn cross_over(&mut self, tx: Option<&mut Tx>) {
        if self.refuses_review_of_files() {
            return;
        }
        match self.tab() {
            WindowTab::Changes => self.see_in_code(tx),
            WindowTab::Code => self.see_in_changes(tx),
            WindowTab::Overview => self.show_tab(WindowTab::Changes, tx),
            WindowTab::History => self.see_commit_file_in_review(tx),
        }
    }

    /// From the diff of a commit to the same file and line as the review has it.
    /// The commit has the line where it was then: which one of the review it is, the worker
    /// says.
    fn see_commit_file_in_review(&mut self, tx: Option<&mut Tx>) {
        let shown = self.commit_file_shown().map(str::to_string);
        let commit = self.history.open_oid().map(str::to_string);
        let (Some(path), Some(rev)) = (shown, commit) else {
            self.show_tab(WindowTab::Changes, tx);
            return;
        };
        let now = self.path_in_review(&path);
        if !self.is_change(&now) {
            self.show_tab(WindowTab::Changes, tx);
            self.status_message = Some(format!("The review as a whole does not change {now}."));
            return;
        }
        let line = match self.cursor_line() {
            Some((DiffSide::Old, old)) => self.new_line_for_deleted(old),
            Some((_, line)) => line,
            None => 1,
        };
        self.ask_line_of_commit_for_changes(path, rev, line, now);
    }

    /// The review comes on screen from the diff of a commit, for a caller that says itself what
    /// the pane shows then.
    fn enter_view_from_commit(&mut self) {
        if let Some(here) = self.current_jump_location() {
            self.jump_history.push(here);
        }
        self.keep_keyboard();
        self.enter_view(WorkspaceView::Review);
        self.keyboard_to(FocusPane::Diff);
    }

    /// Goes back to where the last `\` started, when the reader is still on the line it went
    /// to. Returns whether it did.
    fn cross_back(&mut self, to: WindowTab, here: Option<(String, u32)>) -> bool {
        let Some(crossing) = self.frame.crossing.take() else {
            return false;
        };
        if crossing.from != to || here.as_ref() != Some(&crossing.landed) {
            return false;
        }
        self.enter_view(match to {
            WindowTab::Code | WindowTab::History => WorkspaceView::Repo,
            WindowTab::Overview | WindowTab::Changes => WorkspaceView::Review,
        });
        if self.view() == WorkspaceView::Repo {
            self.main_view_mode = crossing.origin.view;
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
                self.status_message =
                    Some(format!("{path} was deleted: All files has no such file."));
                return;
            }
            if entry.stat.is_submodule() {
                self.status_message = Some(format!(
                    "{path} is a submodule pointer: there is no file to show."
                ));
                return;
            }
        }
        let line = self.cursor_line().map(|(_, line)| line);
        if self.cross_back(WindowTab::Code, Some(path.clone()).zip(line)) {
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

    /// Opens the file and line of All files in the review: the diff of a changed file, with
    /// more context when the line is outside it. From a file the review does not change it is
    /// the way back to where the review was left.
    pub(crate) fn see_in_changes(&mut self, tx: Option<&mut Tx>) {
        if self.main_view_mode == MainViewMode::Diff {
            return self.see_diff_in_changes(tx);
        }
        match self.place_for_changes() {
            None => self.show_tab(WindowTab::Changes, tx),
            Some((path, _)) if !self.is_change(&path) => {
                self.show_tab(WindowTab::Changes, tx);
                self.status_message = Some(format!("{path} is not part of this review."));
            }
            Some((path, Some(line))) => self.cross_to_changes(path, line, tx),
            // The line is of another version of the file: it is worked out first.
            Some((path, None)) => self.ask_line_for_changes(path),
        }
    }

    /// The diff All files shows, in the review: the same lines at the same place.
    fn see_diff_in_changes(&mut self, tx: Option<&mut Tx>) {
        let Some(place) = self.main_place() else {
            self.show_tab(WindowTab::Changes, tx);
            return;
        };
        let landed = (place.path.clone(), place.line);
        if self.cross_back(WindowTab::Changes, Some(landed.clone())) {
            return;
        }
        self.enter_view(WorkspaceView::Review);
        if !self.open_place(place.clone()) {
            self.show_changes_place_again();
            return;
        }
        self.frame.crossing = Some(Crossing {
            from: WindowTab::Code,
            origin: place,
            landed,
        });
    }

    /// Shows line `line` of the file at `path`, as the review has it, in Changes.
    pub(crate) fn cross_to_changes(&mut self, path: String, line: u32, tx: Option<&mut Tx>) {
        if self.reads_commit() {
            // `Ctrl-o` leads back to the commit.
            self.enter_view_from_commit();
            self.navigate_to_diff_target(path, line, DiffSide::New, false, true, tx);
            return;
        }
        if self.tab() != WindowTab::Code
            || self.cross_back(WindowTab::Changes, Some((path.clone(), line)))
        {
            return;
        }
        let origin = self.main_place();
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
        self.panes_without(PutAway::default())
    }

    /// [`Self::panes`] as they would be with `away` put away.
    fn panes_without(&self, away: PutAway) -> Panes {
        let width = self.frame.window_width.get();
        let room = if width > 0.0 {
            width - self.strip_width_without(away)
        } else {
            f32::INFINITY
        };
        let panel_width = match self.tab() {
            WindowTab::Overview => return Panes::default(),
            WindowTab::Changes | WindowTab::Code => self.inspector_width,
            WindowTab::History => self.commit_width(),
        };
        fit_panes(
            room,
            (self.nav_open && !away.list).then_some(self.nav_width),
            (self.right_pane_wanted() && !away.panel).then_some(panel_width),
            self.frame.list_brought_out,
        )
    }

    /// Whether something is to show on the right of the main pane where there is room.
    pub(crate) fn right_pane_wanted(&self) -> bool {
        match self.tab() {
            WindowTab::Overview => false,
            WindowTab::Changes | WindowTab::Code => self.panel_wanted(),
            WindowTab::History => self.message_wanted(),
        }
    }

    /// Whether the page's bar has too little room for its controls between the switch of the
    /// sides and the buttons at its end: they then go below both.
    fn controls_go_below_switch(&self, theme: &GuiTheme) -> bool {
        /// The switch and the buttons, at the usual size of the interface font.
        const ENDS: f32 = 440.0;
        const LEAST: f32 = 220.0;
        let window = self.frame.window_width.get();
        let room = window - self.strip_width();
        window > 0.0 && room < ENDS * theme.fonts.interface_scale + LEAST
    }

    /// How wide the main pane is beside the list and the panel; `None` before the first frame,
    /// which says how wide the window is.
    pub(crate) fn main_pane_width(&self) -> Option<f32> {
        self.main_pane_width_without(PutAway::default())
    }

    /// [`Self::main_pane_width`] as it would be with `away` put away.
    pub(crate) fn main_pane_width_without(&self, away: PutAway) -> Option<f32> {
        let window = self.frame.window_width.get();
        let beside = self.panes_without(away);
        let taken = |pane: Option<f32>| pane.map_or(0.0, |w| w + SPLITTER_WIDTH);
        let strip = self.strip_width_without(away);
        (window > 0.0).then(|| window - strip - taken(beside.list) - taken(beside.panel))
    }

    /// The width of the list on the left, as it shows or would show.
    pub(crate) fn list_width(&self) -> f32 {
        self.panes().list.unwrap_or(self.nav_width)
    }

    /// The width of the side panel, as it shows or would show.
    pub(crate) fn panel_width(&self) -> f32 {
        self.panes().panel.unwrap_or(self.inspector_width)
    }

    /// Whether the list on the left is on screen.
    pub fn list_shown(&self) -> bool {
        self.panes().list.is_some()
    }

    /// Whether something is to show beside the main pane where there is room: the side panel,
    /// or a form in its place, which leaves the panel open or closed as it was.
    fn panel_wanted(&self) -> bool {
        self.inspector_open || self.side_form().is_some()
    }

    /// Whether the side panel is on screen. Commits has a message in its place.
    pub fn panel_shown(&self) -> bool {
        self.tab() != WindowTab::History && self.panes().panel.is_some()
    }

    /// `b` / `⌘B`: hides or shows the list on the left. In a window too narrow for the list
    /// beside the side panel, it takes the panel's place and gives it back.
    pub fn toggle_file_list(&mut self) {
        let had = self.focused_pane();
        match self.tab() {
            WindowTab::Overview => {
                self.status_message = Some("The list of files is on the Code tab (2).".to_string());
            }
            WindowTab::Changes | WindowTab::History | WindowTab::Code => {
                let folded = match self.tab() {
                    WindowTab::History => self.history.message_open && !self.message_shown(),
                    _ => self.panel_wanted() && !self.panel_shown(),
                };
                if !self.list_shown() {
                    self.nav_open = true;
                    self.frame.list_brought_out = true;
                } else if folded {
                    self.frame.list_brought_out = false;
                } else {
                    self.nav_open = false;
                }
            }
        }
        self.settle_focus();
        if self.focus != had {
            // Rune would hand the keyboard of the list to a control beside it.
            self.keyboard_to(self.focus);
        }
    }

    /// Hides or shows the side panel, on Commits the message of the open one. Overview has
    /// none: Changes comes with it.
    pub fn toggle_side_panel(&mut self) {
        if self.tab() == WindowTab::History {
            return self.toggle_commit_message();
        }
        if !self.tab_shows_file() {
            self.show_panel(InspectorTab::Comments);
        } else if self.panel_shown() {
            self.close_side_form();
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
        if self.tab() == WindowTab::Changes && !self.shows_panel_tab(InspectorTab::Comments) {
            self.show_panel(InspectorTab::Comments);
        } else {
            self.toggle_side_panel();
        }
    }

    /// Shows `tab` in the side panel, on the page that has it: this one, or the one beside it.
    pub(crate) fn show_panel(&mut self, tab: InspectorTab) {
        let of_review = matches!(tab, InspectorTab::PrAndIssues | InspectorTab::Comments);
        if of_review && self.refuses_review_of_files() {
            return;
        }
        match tab {
            InspectorTab::PrAndIssues => {
                self.show_tab(WindowTab::Overview, None);
                return;
            }
            // The symbols of the file are below the list of files.
            InspectorTab::AstSymbols => return self.go_to_outline(),
            _ => {}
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
        self.close_side_form();
        self.inspector_open = true;
        self.give_panel_its_place();
        self.inspector_tab = if tabs.contains(&tab) { tab } else { tabs[0] };
    }

    /// In a window with room for one of them, the panel shows and not the list.
    pub(crate) fn give_panel_its_place(&mut self) {
        self.frame.list_brought_out = false;
    }

    /// The side panel tab after or before the one that shows (`gt`, `gT`).
    pub(crate) fn step_panel_tab(&mut self, back: bool) {
        let tabs = self.tab().panel_tabs();
        let Some(last) = tabs.len().checked_sub(1) else {
            self.status_message = Some(format!("{} has no side panel.", self.tab().label()));
            return;
        };
        let shown = self.panel_tab();
        let at = tabs.iter().position(|t| Some(*t) == shown);
        let to = match (at, back) {
            (None, _) => 0,
            (Some(at), false) => (at + 1) % tabs.len(),
            (Some(0), true) => last,
            (Some(at), true) => at - 1,
        };
        self.show_inspector_tab(tabs[to]);
    }

    // ----- The next file ------------------------------------------------------------------

    /// `]`: opens the next file: on Changes the one [`AppState::next_file`] names, on Code the
    /// one after it in the list. On Overview it goes back to the review.
    pub fn open_next_file(&mut self, tx: &mut Tx) {
        match self.tab() {
            WindowTab::Overview => {
                self.show_tab(WindowTab::Changes, Some(tx));
                return;
            }
            WindowTab::History => {
                match self.next_commit_file() {
                    Some(path) => {
                        self.history.set_cursor(ListCursor::File(path.clone()));
                        self.frame.commit_list_again = true;
                        self.show_commit_file(&path);
                    }
                    None => {
                        let said = "This is the last file of the commit.";
                        self.status_message = Some(said.to_string());
                    }
                }
                return;
            }
            WindowTab::Changes => {
                match self.next_file() {
                    Some(next) => self.open_changed_file(&next.path, tx),
                    None => self.status_message = Some(self.no_next_file_sentence()),
                }
                return;
            }
            WindowTab::Code if self.search_list_shown() => return self.next_file_of_search(tx),
            WindowTab::Code => {}
        }
        let rows = self.nav_rows();
        match self.next_file_row(&rows) {
            Some(row) => self.set_nav_cursor(row, &rows, tx),
            None => self.status_message = Some(self.no_next_file_sentence()),
        }
    }

    /// The row of the file that follows the selected one in the list.
    ///
    /// A mark can take the selected file out of the list, or to another place in it. The next
    /// file then is the one that followed it before.
    pub(crate) fn next_file_row(&self, rows: &NavRows) -> Option<usize> {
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

/// A label with its hole: a tag.
pub(crate) static TAG_ICON: Icon = Icon {
    name: "glintdiff-tag",
    view: 15.0,
    body: concat!(
        r#"<path d="M2.5 3.5A1 1 0 0 1 3.5 2.5H7.6L12.5 7.4A1 1 0 0 1 12.5 8.8L8.8 12.5A1 1 0 0 1 7.4 12.5L2.5 7.6Z" stroke="currentColor" stroke-width="1" fill="none" stroke-linejoin="round"/>"#,
        r#"<circle cx="5.3" cy="5.3" r="0.9" stroke="currentColor" stroke-width="1" fill="none"/>"#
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

/// A folder: the files at a commit.
pub(crate) static FILES_ICON: Icon = Icon {
    name: "glintdiff-files",
    view: 15.0,
    body: r#"<path d="M1.5 12V3.5H5.8L7.3 5.2H13.5V12Z" stroke="currentColor" stroke-width="1" fill="none" stroke-linejoin="round"/>"#,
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

/// An arrow to the left: where the reader was before.
static BACK_ICON: Icon = Icon {
    name: "glintdiff-back",
    view: 15.0,
    body: r#"<path d="M12.5 7.5H2.8M6.8 3.5 2.8 7.5 6.8 11.5" stroke="currentColor" stroke-width="1.1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// And one to the right.
static FORWARD_ICON: Icon = Icon {
    name: "glintdiff-forward",
    view: 15.0,
    body: r#"<path d="M2.5 7.5H12.2M8.2 3.5 12.2 7.5 8.2 11.5" stroke="currentColor" stroke-width="1.1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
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

/// The tabs of the title bar: their elements and their names.
pub(crate) const TITLE_TABS: [(&str, &str); 2] = [
    (WindowTab::Overview.key(), WindowTab::Overview.label()),
    (CODE_TAB_KEY, "Code"),
];

/// The tab of the title bar that `tab` is in.
fn title_tab(tab: WindowTab) -> (&'static str, &'static str) {
    TITLE_TABS[usize::from(tab != WindowTab::Overview)]
}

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
    let (name, name_width) = name_button(s, theme, kit);
    let window = s.frame.window_width.get();
    let needed = title_bar_width(s, theme, kit) + leading + trailing;
    let one_line = window <= 0.0 || needed <= window;
    // They go before the name is cut; on a line below it they are not in its way.
    let whole = needed - NAME_MIN_WIDTH + name_width.max(NAME_MIN_WIDTH);
    let arrows = !one_line || window <= 0.0 || whole + arrows_width(theme) <= window;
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
            slot("titlebar-name-slot", name)
                .min_w(NAME_MIN_WIDTH)
                .shrink()
                .window_drag(),
        );
    let tabs = tabs.map(|tabs| {
        let arrows = arrows.then(|| slot("titlebar-arrows-slot", back_and_forward(s, theme)));
        row()
            .key("titlebar-tabs-slot")
            .gap(TITLE_BAR_GAP)
            .items_end()
            .children(arrows)
            .child(tabs)
    });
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
    let tabs: f32 = TITLE_TABS
        .map(|(_, name)| strong(name) + 2.0 * TAB_PADDING)
        .iter()
        .sum::<f32>()
        + TAB_GAP * (TITLE_TABS.len() - 1) as f32;
    let palette = theme.fonts.ui.line_height + 10.0;
    let action =
        strong(s.primary_action_label()) + 2.0 * TAB_PADDING + count(primary_action_count(s), 8.0);
    // Between the name, the tabs, the space, the palette, the action and the insets at both
    // ends.
    let gaps = 6.0 * TITLE_BAR_GAP;
    2.0 * TITLE_BAR_PADDING + NAME_MIN_WIDTH + tabs + palette + action + gaps
}

/// Back and forward through the places the reader was at, as a browser has them: their keys, the
/// icons, names and tooltips.
pub const BACK_KEY: &str = "btn-jump-back";
pub const FORWARD_KEY: &str = "btn-jump-forward";
const ARROW_PADDING: f32 = 5.0;

fn arrow_side(theme: &GuiTheme) -> f32 {
    theme.fonts.small.line_height
}

/// The width of both with the gap to the tabs.
fn arrows_width(theme: &GuiTheme) -> f32 {
    2.0 * (arrow_side(theme) + 2.0 * ARROW_PADDING) + TITLE_BAR_GAP
}

/// They are there also while there is nowhere to go, and then dimmed: nothing moves.
fn back_and_forward(s: &AppState, theme: &GuiTheme) -> El {
    let arrow = |key, name, help, picture, goes: bool| {
        let button = row()
            .key(key)
            .role("button")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .label(name)
            .help(help)
            .padding(ARROW_PADDING)
            .radius(6.0)
            .fill(theme.bar)
            .child(
                icon(picture, arrow_side(theme))
                    .color(if goes {
                        theme.ink_secondary
                    } else {
                        theme.muted.alpha(0.45)
                    })
                    .a11y_hidden(),
            );
        if goes {
            button.hover(theme.hover).cursor(Cursor::Pointer)
        } else {
            // A press says that there is nowhere to go.
            button.aria_disabled(true).aria_disabled_pressable(true)
        }
    };
    let history = &s.jump_history;
    row()
        .key("titlebar-arrows")
        .child(
            arrow(
                BACK_KEY,
                "Back",
                "Where you were before (Ctrl+O)",
                &BACK_ICON,
                history.can_go_back(),
            )
            .on_press(|st: &mut AppState, tx: &mut Tx| st.jump_back(Some(tx))),
        )
        .child(
            arrow(
                FORWARD_KEY,
                "Forward",
                "Forward again (Ctrl+I)",
                &FORWARD_ICON,
                history.can_go_forward(),
            )
            .on_press(|st: &mut AppState, tx: &mut Tx| st.jump_forward(Some(tx))),
        )
}

/// The name of what is open, or of the page over it, and how wide it is when nothing of it is
/// cut. A press opens the switcher.
fn name_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> (El, f32) {
    const INSET: f32 = 8.0;
    const GAP: f32 = 6.0;
    let side = theme.fonts.small.line_height;
    let advance = |words: &str, font| rune::text::advance(words, font).ceil();
    let mut width = 2.0 * INSET + GAP + advance("▾", theme.small(kit));
    let mut name = row().gap(GAP).center_y().min_w(0.0).shrink();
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
            width += side + GAP + advance("Settings", theme.ui_semibold(kit));
            name = name
                .child(icon(&SETTINGS_ICON, side).color(theme.muted).a11y_hidden())
                .child(strong("Settings".to_string()));
            "Settings".to_string()
        }
        _ if s.home.open => {
            width += advance("Home", theme.ui_semibold(kit));
            name = name.child(strong("Home".to_string()));
            "Home".to_string()
        }
        None => {
            width += advance("Home", theme.ui_semibold(kit));
            name = name.child(strong("Home".to_string()));
            "Home".to_string()
        }
        Some(title) => {
            let (mut spoken, shown) = (title.spoken(), title.shown());
            // The strip says both beside its names, a hand's breadth away.
            if !s.strip_expanded() {
                width += side + GAP + advance(&title.repository, theme.ui(kit)) + GAP;
                name = name
                    .child(
                        icon(title.kind.icon(), side)
                            .color(theme.muted)
                            .a11y_hidden(),
                    )
                    .child(quiet(title.repository));
            }
            if let OpenKind::PullRequest(number) = title.kind {
                // Never cut: half a number names nothing. The words beside it give way.
                let number = format!("#{number}");
                width += advance(&number, theme.ui(kit)) + GAP;
                name = name.child(
                    text(number)
                        .key("titlebar-number")
                        .font(theme.ui(kit))
                        .color(theme.muted),
                );
            }
            width += advance(&shown, theme.ui_semibold(kit));
            name = name.child(strong(shown));
            // A pull request and the files at a commit are not checked out here: which worktree
            // is open says nothing about them, and the name needs the room.
            let here = !matches!(title.kind, OpenKind::PullRequest(_) | OpenKind::Files);
            if let Some(badge) = s.worktree_badge().filter(|_| here) {
                spoken = format!("{spoken}, {badge}");
                width += GAP + advance(&badge, theme.small(kit));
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
    let button = row()
        .key(NAME_BUTTON_KEY)
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label(format!("{spoken}: switch to something else"))
        .help(format!("Switch to something else ({})", shortcut("L")))
        .min_w(0.0)
        .px(INSET)
        .py(4.0)
        .gap(GAP)
        .center_y()
        .radius(6.0)
        .fill(if s.open_pr.open {
            theme.selected_bg
        } else {
            theme.bar
        })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState| st.toggle_switcher(SwitcherFrom::Name))
        .child(name)
        .child(
            text("▾")
                .font(theme.small(kit))
                .color(theme.muted)
                .a11y_hidden(),
        );
    (button, width)
}

/// The two tabs. The one that shows is joined to the page below it. Code opens the side it was
/// left on.
fn tabs(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = title_tab(s.tab());
    let mut tabs = row()
        .key(TABS_KEY)
        .role("tablist")
        .label("Overview, Code")
        .focus_group()
        .focus_group_active(shown.0)
        .gap(TAB_GAP)
        .items_end();
    for tab in TITLE_TABS {
        let (key, name) = tab;
        if key != CODE_TAB_KEY && s.is_read_only_browse() {
            // The files at a commit are no review to have an overview of.
            continue;
        }
        let active = tab == shown;
        let label = row().gap(6.0).center_y().child(
            text(name)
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
        let to = match key {
            CODE_TAB_KEY => s.code_side(),
            _ => WindowTab::Overview,
        };
        let button = row()
            .key(key)
            .role("tab")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .label(name)
            .a11y_selected(active)
            .help(format!("{name} ({})", to.digit()))
            .px(TAB_PADDING)
            .py(7.0)
            .radius(7.0)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState, tx: &mut Tx| st.show_tab(to, Some(tx)))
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

/// What the main button counts: the comments that finishing sends, or that are handed off.
fn primary_action_count(s: &AppState) -> usize {
    s.form_comments(s.primary_form()).len()
}

/// The one main button of what is open: Finish review for a pull request, Hand off for work
/// that is only on this machine.
fn primary_action(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.covers_review() || s.workspace.is_none() || s.is_read_only_browse() {
        return None;
    }
    let name = s.primary_action_label();
    let count = primary_action_count(s);
    let mut label = row().gap(8.0).center_y().child(
        text(name)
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
    let what = match s.primary_form() {
        SideForm::Finish => "to send",
        SideForm::HandOff => "open",
    };
    Some(
        row()
            .key(PRIMARY_ACTION_KEY)
            .role("button")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .label(match count {
                0 => name.to_string(),
                1 => format!("{name}, 1 comment {what}"),
                n => format!("{name}, {n} comments {what}"),
            })
            .help(format!("{name} (P)"))
            .px(TAB_PADDING)
            .py(5.0)
            .radius(6.0)
            .fill(theme.accent)
            .cursor(Cursor::Pointer)
            .on_press(AppState::open_primary_action)
            .child(label),
    )
}

/// A sentence of the core with this window's names: the core speaks of the two views the
/// terminal app shows, and this window has the sides of the Code tab in their place.
pub(crate) fn tab_words(sentence: &str) -> String {
    sentence
        .replace("Review View", "Changed (2)")
        .replace("Repo View", "All files (4)")
}

// ----- The bar of a page ------------------------------------------------------------------

/// The bar at the top of the tab's page, beside the list, with what belongs to the page: the
/// tab's own controls, which go onto further lines in a narrow window, how a diff is drawn, and
/// what opens the panel on the right at its end.
pub(crate) fn page_bar(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let controls = |key: &'static str| {
        row()
            .key(key)
            .grow(1.0)
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .flex_wrap()
    };
    let (first, second) = (controls("page-controls"), controls("page-controls-below"));
    let switch = crate::code_sides::top_in_bar(s, theme, kit);
    // What is beside the switch, and what goes below it.
    let (beside, below) = match s.tab() {
        // Its page starts with what a bar would say.
        WindowTab::Overview => (Some(first), None),
        WindowTab::Changes => {
            let bar = crate::review_bar::render(s, theme);
            let rest = |controls| crate::changes_ui::review_controls(controls, s, theme, kit);
            match s.bar_lines(theme) {
                BarLines::One => (Some(rest(first.child(bar))), None),
                BarLines::Two => (Some(first.child(bar)), Some(rest(second))),
                BarLines::BelowButtons => (None, Some(rest(second.child(bar)))),
            }
        }
        WindowTab::Code | WindowTab::History => {
            if switch.is_some() && s.controls_go_below_switch(theme) {
                (None, Some(facts_bar(second, s, theme, kit)))
            } else {
                (Some(facts_bar(first, s, theme, kit)), None)
            }
        }
    };
    let line = row()
        .key("page-bar-line")
        .w_full()
        .gap(8.0)
        .items_start()
        .children(switch);
    let line = match beside {
        Some(controls) => line.child(controls),
        // With large text the buttons at the end go below the switch too, before one is cut.
        None => line
            .child(el().key("page-bar-space").grow(1.0).min_w(0.0))
            .flex_wrap(),
    };
    let line = match s.tab() {
        WindowTab::Changes => line.child(crate::changes_ui::panel_buttons(s, theme, kit)),
        WindowTab::Code => line.child(toggle_button(SidePanel::Inspector, s, theme)),
        WindowTab::History => line.children(crate::commits_ui::message_button(s, theme, kit)),
        WindowTab::Overview => line,
    };
    col()
        .key(PAGE_BAR_KEY)
        .w_full()
        .px(8.0)
        .py(crate::code_sides::SWITCH_TOP)
        .gap(6.0)
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(line)
        .children(below.map(|controls| controls.w_full()))
}

/// A button of a page's bar.
pub(crate) fn bar_button(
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

/// Says that the files are read from the object database, for a review that is not of the
/// checked-out branch.
fn snapshot_badge(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let ws = s.workspace.as_ref()?;
    // The banner of the files at a commit says it.
    if s.config.target.is_checked_out() || s.is_read_only_browse() {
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

/// The bar of the sides that are not the review's own: what is compared, and whether the files
/// are read-only.
fn facts_bar(controls: El, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    // As high as the button beside it: this bar has none of its own.
    let controls = controls.min_h(theme.fonts.small.line_height + 10.0);
    let controls = match s.browse_ref() {
        // Nothing is compared: the files are of one commit, which the banner names by its ref.
        Some(browse) => controls.child(
            text(format!(
                "Commit {}",
                glintdiff_core::history::short_id(&browse.rev)
            ))
            .key("browsed-commit")
            .font(theme.small(kit))
            .color(theme.ink_secondary),
        ),
        None => review_facts(controls, s, theme, kit).children(snapshot_badge(s, theme, kit)),
    };
    // All files draws the text of a file, and its diff only when that is asked for.
    if !s.offers_layouts() {
        return controls;
    }
    controls.child(crate::changes_ui::layout_at_end(s, theme, kit))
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
        let narrow = 760.0 - crate::strip_ui::STRIP_WIDTH;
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
    fn a_list_gets_narrower_before_it_folds_away() {
        let (wide, panel) = (Some(380.0), Some(310.0));
        let beside = 310.0 + 2.0 * SPLITTER_WIDTH + MIN_MAIN_WIDTH;
        for first in [false, true] {
            let list = |room: f32| fit_panes(room, wide, panel, first).list;
            assert_eq!(list(beside + 380.0), wide);
            assert_eq!(list(beside + 379.0), Some(379.0));
            assert_eq!(list(beside + MIN_NAV_WIDTH), Some(MIN_NAV_WIDTH));
        }
        // Below its least width one of the two goes, and the other has the room.
        let narrow = beside + MIN_NAV_WIDTH - 1.0;
        let without = Panes { list: None, panel };
        assert_eq!(fit_panes(narrow, wide, panel, false), without);
        let asked = fit_panes(narrow, wide, panel, true);
        assert_eq!((asked.list, asked.panel), (wide, None));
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
