//! The side Changed: what part of the review its list holds, which file is next, and what its
//! panel on the right shows.
//!
//! The parts of a review and what each says come from `glintdiff_core::review_scope`. The bar
//! of every file is `review_bar`, and the panel's Finish review and Hand off are `finish_ui`.
//!
//! There is one answer to "which file is next" ([`AppState::next_file`]): `]`, the last row of
//! a file and the bar all go by it.

use std::borrow::Cow;
use std::cell::Cell;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::font_settings::ResolvedFonts;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::review_scope::MarkOutcome;
use glintdiff_core::review_scope::{self, Scope};
use glintdiff_core::store::{DiffSide, ReviewStatus};
use rune::{Cursor, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::finish_ui::{FinishUi, SideForm};
use crate::frame_ui::WindowTab;
use crate::list_header::menu_arrow;
use crate::review_bar::BarUi;
use crate::rows::NavRows;
use crate::split_room::{PutAway, SPLIT_KEY, SplitNote, SplitRoom};
use crate::theme::GuiTheme;
use crate::views::rows_land_at_once;
use crate::{AppState, DiffLayoutMode, InspectorTab, MainViewMode, NavFilter, WorkspaceView};

/// The button above the list that says which part of the review is shown.
pub const SCOPE_BUTTON_KEY: &str = "scope-button";
/// The list of parts it opens.
pub const SCOPE_MENU_KEY: &str = "scope-menu";
pub(crate) const SCOPE_SCROLL_KEY: &str = "scope-menu-scroll";
/// The line that says when not everything is shown.
pub const SCOPE_NOTE_KEY: &str = "scope-note";
/// The button of the last row of a file.
pub const GO_ON_KEY: &str = "next-file-go-on";
/// The buttons of the page's bar that open the panel on the right.
pub const COMMENTS_BUTTON_KEY: &str = "btn-comments";
pub const ASK_BUTTON_KEY: &str = "btn-ask";

/// How many commits the list of parts has at most.
const MAX_SCOPE_COMMITS: usize = 500;
const SCOPE_MENU_WIDTH: f32 = 380.0;
const SCOPE_MENU_HEIGHT: f32 = 420.0;

/// What the side Changed knows beyond the review.
#[derive(Default)]
pub struct ChangesUi {
    /// The list of parts is open, with its cursor on this one.
    pub(crate) scope: Option<usize>,
    /// Where the button that opens it was last drawn.
    scope_button: Cell<Option<[f32; 4]>>,
    /// The panel on the right hands the open comments off.
    pub(crate) hand_off: bool,
    pub(crate) finish: FinishUi,
    pub(crate) bar: BarUi,
    pub(crate) split_note: SplitNote,
}

impl ChangesUi {
    /// What belonged to the review left behind goes. The bar draws the new one.
    pub(crate) fn for_another_review(&mut self) {
        let mut bar = std::mem::take(&mut self.bar);
        bar.hover = None;
        let finish = std::mem::take(&mut self.finish).for_another_review();
        *self = Self {
            bar,
            finish,
            scope_button: self.scope_button.clone(),
            ..Self::default()
        };
    }
}

/// What the reader goes on to from the file in the pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextFile {
    pub path: String,
    /// It is still to be reviewed. Otherwise nothing in the list is, and it is only the file
    /// that comes next there.
    pub to_review: bool,
}

/// What the last row of a file offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GoOn {
    /// Marks this file and goes to the next one to review.
    MarkAndGo(String),
    /// Marks this file, the last one of the list that was left. So many files the list does not
    /// show are left too.
    MarkLast(usize),
    /// Goes to the next one to review: this one is, or cannot be marked here.
    Go(String),
    /// The list has nothing left to review, but it does not show these many files that are.
    Hidden(usize),
    /// What is shown is reviewed and the review is more than that: which files are left, as
    /// the core says it.
    Elsewhere(String),
    /// Every file of the review is reviewed.
    Done,
}

impl AppState {
    // ----- What this part of the review takes ---------------------------------------------

    /// Whether nothing can be marked in the part of the review that is shown; the status bar
    /// says why.
    pub(crate) fn part_refuses_mark(&mut self) -> bool {
        let refusal = self.mark_refusal();
        if let Some(refusal) = refusal {
            self.status_message = Some(refusal.to_string());
        }
        refusal.is_some()
    }

    fn mark_refusal(&self) -> Option<&'static str> {
        let ws = self.workspace.as_ref()?;
        ws.context.part.mark_refusal()
    }

    /// Whether a comment cannot be on a line of `side` in the part of the review that is
    /// shown, in the file at `path`; the status bar says why. `None` for a comment on no line,
    /// which can always be.
    pub(crate) fn part_refuses_comment(
        &mut self,
        path: Option<&str>,
        side: Option<DiffSide>,
    ) -> bool {
        let refusal = side.zip(self.workspace.as_ref()).and_then(|(side, ws)| {
            let head = ws.context.head_oid.as_deref();
            let mut rows = self.entries.iter().map(|entry| &entry.stat);
            let row = rows.find(|row| path == Some(row.path.as_str()));
            ws.context.part.new_line_comment_refusal(side, head, row)
        });
        if let Some(refusal) = refusal {
            self.status_message = Some(refusal.to_string());
        }
        refusal.is_some()
    }

    /// Whether the outcome of storing `status` for the file in the pane is that it is stored.
    /// The status bar says why not, and when the mark covers less than the file.
    pub(crate) fn mark_stored(
        &mut self,
        status: ReviewStatus,
        outcome: glintdiff_core::error::Result<MarkOutcome>,
    ) -> bool {
        match outcome {
            Ok(outcome) => {
                let path = self.shown_path().unwrap_or_default();
                if status == ReviewStatus::Reviewed
                    && let Some(rest) = outcome.sentence(path)
                {
                    self.status_message = Some(rest);
                }
                true
            }
            Err(e) => {
                self.say_failed(format!("Not marked: {e}"));
                false
            }
        }
    }

    // ----- The next file ------------------------------------------------------------------

    /// What [`AppState::next_file`] keeps.
    pub(crate) fn find_next_file(&self) -> Option<NextFile> {
        let rows = self.nav_rows();
        let from = self.next_file_row(&rows);
        let to_review = |row: &usize| {
            rows.entry(*row).is_some_and(|entry| {
                self.entries.get(entry).is_some_and(|entry| {
                    !entry.is_read()
                        && self.selected_path.as_deref() != Some(entry.stat.path.as_str())
                })
            })
        };
        let start = from.unwrap_or(rows.len());
        let next = |row: usize, to_review: bool| {
            Some(NextFile {
                path: rows.file_path(row, &self.entries)?.to_string(),
                to_review,
            })
        };
        match (start..rows.len()).chain(0..start).find(to_review) {
            Some(row) => next(row, true),
            None => next(from?, false),
        }
    }

    /// Files whose shown changes are not reviewed and that are neither the selected one nor in
    /// the list.
    fn left_out_of_list(&self, rows: &NavRows) -> usize {
        let left = self.entries.iter().filter(|e| !e.is_read()).count();
        let selected = self.selected_path.as_deref();
        let listed = (0..rows.len())
            .filter_map(|row| self.entries.get(rows.entry(row)?))
            .filter(|e| !e.is_read() && selected != Some(e.stat.path.as_str()))
            .count();
        let this = selected.is_some_and(|path| {
            self.entries
                .iter()
                .any(|e| e.stat.path == path && !e.is_read())
        });
        left - listed - usize::from(this)
    }

    /// What the last row of the file in the pane offers.
    pub(crate) fn go_on(&self) -> GoOn {
        let read = self.focused.as_ref().is_some_and(|f| f.change().is_read());
        let can_mark = !read && self.mark_refusal().is_none();
        match self.next_file().filter(|next| next.to_review) {
            Some(next) if can_mark => GoOn::MarkAndGo(next.path),
            Some(next) => GoOn::Go(next.path),
            None if can_mark => GoOn::MarkLast(self.left_out_of_list(&self.nav_rows())),
            None => match self.left_out_of_list(&self.nav_rows()) {
                0 => match self.summary.elsewhere.sentence() {
                    Some(left) => GoOn::Elsewhere(left),
                    None => GoOn::Done,
                },
                n => GoOn::Hidden(n),
            },
        }
    }

    /// Opens a file the way the list does: with the list's cursor on it when the list has it.
    pub(crate) fn open_changed_file(&mut self, path: &str, tx: &mut Tx) {
        let rows = self.nav_rows();
        match rows.row_of_file(path, &self.entries) {
            Some(row) => self.set_nav_cursor(row, &rows, tx),
            None => {
                self.diff_opts.expanded_gaps.clear();
                self.diff_opts.expand_all_context = false;
                self.open_repo_file(path, false);
            }
        }
    }

    /// What the status bar says when `]` finds no file to go to.
    pub(crate) fn no_next_file_sentence(&self) -> String {
        const LAST: &str = "That was the last file of the list.";
        match self.left_out_of_list(&self.nav_rows()) {
            _ if self.view() == WorkspaceView::Repo => LAST.to_string(),
            0 => match self.summary.elsewhere.sentence() {
                Some(left) => format!("{LAST} {left}"),
                None => LAST.to_string(),
            },
            1 => format!("{LAST} 1 file it does not show is not reviewed yet."),
            n => format!("{LAST} {n} files it does not show are not reviewed yet."),
        }
    }

    /// The button of the last row: marks the file in the pane when it is not, and goes to the
    /// next one. A mark that is refused stays where the reader is.
    pub fn mark_reviewed_and_go_on(&mut self, tx: &mut Tx) {
        // Which file is next is settled before the mark, which can take this one out of the
        // list.
        match self.go_on() {
            GoOn::MarkAndGo(next) => {
                if self.mark_shown_file(ReviewStatus::Reviewed) {
                    self.open_changed_file(&next, tx);
                }
            }
            GoOn::Go(next) => self.open_changed_file(&next, tx),
            GoOn::MarkLast(_) => {
                if self.mark_shown_file(ReviewStatus::Reviewed) {
                    self.reload_shown_file();
                }
            }
            GoOn::Hidden(_) => self.show_every_changed_file(),
            GoOn::Elsewhere(_) => self.show_all_changes(),
            GoOn::Done => self.open_primary_action(tx),
        }
    }

    /// Has the list show the file at `path`: its group and its folders are opened, and a filter
    /// that leaves it out goes, which the status bar says.
    pub(crate) fn bring_into_list(&mut self, path: &str) {
        let Some(entry) = self.entries.iter().find(|entry| entry.stat.path == path) else {
            return;
        };
        let bucket = entry.effective_bucket;
        if self.closed_buckets().contains(&bucket) {
            self.toggle_bucket(bucket);
        }
        self.expand_parents_of(path);
        self.nav_rows_changed();
        if self.nav_rows().row_of_file(path, &self.entries).is_none() {
            self.show_every_changed_file();
            self.status_message = Some("The list shows every changed file again.".to_string());
        }
    }

    /// The list shows every changed file: no filter and no closed group.
    fn show_every_changed_file(&mut self) {
        self.nav_filter = NavFilter::All;
        self.clear_list_search();
        self.collapsed_buckets.clear();
        self.collapsed_dirs.clear();
        self.nav_rows_changed();
    }

    // ----- The part of the review ---------------------------------------------------------

    /// What is asked for of the review on screen. While another review is on its way,
    /// `config.target` is that one, and the page still shows this one.
    fn part_target<'a>(&'a self, ws: &'a ReviewWorkspace) -> &'a DiffTarget {
        let asked = &self.config.target;
        if asked.same_review(&ws.target) {
            asked
        } else {
            &ws.target
        }
    }

    pub(crate) fn scopes(&self) -> Vec<Scope> {
        self.workspace.as_ref().map_or_else(Vec::new, |ws| {
            review_scope::scopes(self.part_target(ws), &ws.context, MAX_SCOPE_COMMITS)
        })
    }

    /// Whether `scope` is the part that is shown. A commit can have been named by a shorter
    /// id than the list's.
    fn is_scope_shown(&self, scope: &Scope) -> bool {
        use glintdiff_core::review_scope::RangePart;
        let Some(target) = self.workspace.as_ref().map(|ws| self.part_target(ws)) else {
            return false;
        };
        let of_commit = |target: &DiffTarget| match target {
            DiffTarget::SingleCommit { rev } => Some(rev.clone()),
            DiffTarget::Range {
                part: RangePart::Commit { rev },
                ..
            } => Some(rev.clone()),
            _ => None,
        };
        match (of_commit(&scope.target), of_commit(target)) {
            (Some(listed), Some(shown)) => listed.starts_with(&shown),
            _ => scope.target == *target,
        }
    }

    /// `m`: the list of parts of the review, or away with it.
    pub fn toggle_scope_menu(&mut self) {
        if self.changes.scope.take().is_some() || self.refuses_review_of_files() {
            return;
        }
        if self.tab() != WindowTab::Changes {
            self.status_message =
                Some("What is shown of the changes is chosen on Changed (2).".to_string());
            return;
        }
        let shown = self.scopes().iter().position(|s| self.is_scope_shown(s));
        self.changes.scope = Some(shown.unwrap_or(0));
        self.pending_focus = Some(SCOPE_SCROLL_KEY);
    }

    fn choose_scope(&mut self, at: usize) {
        let chosen = self.scopes().into_iter().nth(at);
        self.changes.scope = None;
        if let Some(scope) = chosen.filter(|scope| !self.is_scope_shown(scope)) {
            self.request_target_switch(scope.target);
        }
    }

    /// Back to all changes, from the line that says not everything is shown.
    pub(crate) fn show_all_changes(&mut self) {
        if let Some(all) = self.scopes().into_iter().next() {
            self.request_target_switch(all.target);
        }
    }

    // ----- The panel on the right ---------------------------------------------------------

    /// What the panel on the right shows besides its tabs.
    pub(crate) fn side_form(&self) -> Option<SideForm> {
        if self.tab() != WindowTab::Changes {
            None
        } else if self.publish_open {
            Some(SideForm::Finish)
        } else if self.changes.hand_off {
            Some(SideForm::HandOff)
        } else {
            None
        }
    }

    /// The tab the side panel of this page shows, when it shows one.
    pub(crate) fn panel_tab(&self) -> Option<InspectorTab> {
        if self.side_form().is_some() {
            return None;
        }
        let tabs = self.tab().panel_tabs();
        tabs.iter()
            .find(|tab| **tab == self.inspector_tab)
            .or(tabs.first())
            .copied()
    }

    /// Whether the panel is on screen with `tab`.
    pub(crate) fn shows_panel_tab(&self, tab: InspectorTab) -> bool {
        self.panel_shown() && self.panel_tab() == Some(tab)
    }

    /// Puts Finish review or Hand off away. What was typed stays for the next time.
    pub(crate) fn close_side_form(&mut self) {
        self.publish_open = false;
        self.changes.hand_off = false;
    }

    /// A button of the page's bar that shows `tab` in the panel, or puts it away.
    fn toggle_panel_tab(&mut self, tab: InspectorTab, tx: &mut Tx) {
        if self.shows_panel_tab(tab) {
            self.inspector_open = false;
            self.settle_focus();
        } else if tab == InspectorTab::Assistant {
            self.open_assistant();
            tx.focus_when_shown(crate::ASSISTANT_INPUT_KEY, false);
            self.pending_focus = None;
        } else {
            self.show_panel(tab);
        }
    }
}

/// The keys of the list of parts.
pub(crate) fn scope_menu_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(at) = s.changes.scope else {
        return false;
    };
    let last = s.scopes().len().saturating_sub(1);
    let to = match &e.key {
        Key::Escape => {
            s.changes.scope = None;
            return true;
        }
        Key::Enter => {
            s.choose_scope(at);
            return true;
        }
        Key::Text(t) if t == "m" && !e.mods.cmd && !e.mods.ctrl => {
            s.changes.scope = None;
            return true;
        }
        Key::Text(t) if t == " " => {
            s.choose_scope(at);
            return true;
        }
        Key::Down => (at + 1).min(last),
        Key::Up => at.saturating_sub(1),
        Key::PageDown => (at + 10).min(last),
        Key::PageUp => at.saturating_sub(10),
        Key::Home => 0,
        Key::End => last,
        Key::Text(t) if t == "j" => (at + 1).min(last),
        Key::Text(t) if t == "k" => at.saturating_sub(1),
        _ => return false,
    };
    s.changes.scope = Some(to);
    tx.instant();
    tx.scroll_into_view_in(SCOPE_SCROLL_KEY, scope_row_key(to));
    true
}

fn scope_row_key(at: usize) -> String {
    format!("scope-row-{at}")
}

// ----- How the diff is drawn --------------------------------------------------------------

/// The fewest characters of code each side of the Split layout has room for: with fewer, most
/// lines wrap and a longer name runs out of its side, so the diff is drawn Unified.
const MIN_SPLIT_COLUMNS: usize = 40;

/// How wide the main pane is at least when the diff is drawn Split.
pub(crate) fn split_width(fonts: &ResolvedFonts) -> f32 {
    crate::views::code_width(MIN_SPLIT_COLUMNS, fonts, crate::views::SPLIT_GUTTER, 2.0)
}

impl AppState {
    /// The layout the diff is drawn in: the one that was picked, and Unified while the pane is
    /// too narrow for Split. The pick stays, so Split is back as soon as there is room.
    pub fn shown_layout(&self) -> DiffLayoutMode {
        match self.diff_layout {
            DiffLayoutMode::SideBySide if !self.split_fits_without(PutAway::default()) => {
                DiffLayoutMode::Unified
            }
            picked => picked,
        }
    }

    /// Whether the page has the switch between the layouts: All files draws the text of a file,
    /// and its diff only when that is asked for.
    pub(crate) fn offers_layouts(&self) -> bool {
        self.tab() != WindowTab::Code || self.main_view_mode == MainViewMode::Diff
    }

    /// `s`: the other layout.
    pub fn toggle_layout(&mut self) {
        if self.offers_layouts() {
            self.pick_layout(self.shown_layout().toggle());
        } else {
            self.diff_layout = self.diff_layout.toggle();
        }
    }

    /// Draws the diff in `layout` from here on. For Split it makes the room where that can be
    /// made ([`Self::make_room_for_split`]); where it cannot, the pick stays what it was.
    pub(crate) fn pick_layout(&mut self, layout: DiffLayoutMode) {
        if layout == DiffLayoutMode::Unified || self.make_room_for_split() {
            self.diff_layout = layout;
        }
    }
}

// ----- The bar of the page ----------------------------------------------------------------

/// How wide [`layout_buttons`] are at the usual size of the interface font.
const LAYOUT: f32 = 220.0;

/// How the bar of Changed lies in the room it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BarLines {
    One,
    /// How far the review is and how the diff is drawn go below the bar of the files.
    Two,
    /// The bar of the files goes below the buttons as well.
    BelowButtons,
}

impl AppState {
    /// Decided here and not left to the row to wrap, which would put a control on a line of its
    /// own. The widths are the ones at the usual size of the interface font.
    pub(crate) fn bar_lines(&self, theme: &GuiTheme) -> BarLines {
        const SWITCH: f32 = 300.0;
        const BUTTONS: f32 = 135.0;
        const LETTER: f32 = 6.0;
        let Some(room) = self.main_pane_width().map(|width| width - 16.0) else {
            return BarLines::One;
        };
        let scale = theme.fonts.interface_scale;
        let switch = if self.list_shown() { 0.0 } else { SWITCH };
        let first = (switch + BUTTONS) * scale + crate::review_bar::MIN_WIDTH;
        let (reviewed, again) = progress_words(self);
        let words = (reviewed.len() + again.map_or(0, |again| again.len() + 1)) as f32 * LETTER;
        if first > room {
            BarLines::BelowButtons
        } else if first + (LAYOUT + words) * scale > room {
            BarLines::Two
        } else {
            BarLines::One
        }
    }
}

/// How far the review has come, and how the diff is drawn at the end of the line.
pub(crate) fn review_controls(controls: El, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    controls
        .child(progress(s, theme, kit))
        .child(layout_at_end(s, theme, kit))
}

/// [`layout_buttons`] at the right end of the line they are on.
pub(crate) fn layout_at_end(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key("layout-at-end")
        .grow(1.0)
        .justify_end()
        .child(layout_buttons(s, theme, kit))
}

/// How a diff is drawn, wherever one is: the choice is one for all of them.
pub(crate) fn layout_buttons(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let hides = s.diff_opts.ignore_whitespace;
    let one_line = s
        .main_pane_width()
        .is_none_or(|width| width - 16.0 >= LAYOUT * theme.fonts.interface_scale);
    let whitespace = crate::frame_ui::bar_button("btn-ws", "Hide whitespace", hides, theme, kit)
        .checked(hides)
        .help("Hide changes that are only whitespace (w)")
        .on_press(|st: &mut AppState| st.toggle_whitespace());
    let buttons = row()
        .key("layout-buttons")
        .gap(8.0)
        .center_y()
        .child(layout_switch(s, theme, kit))
        .child(whitespace);
    // Below each other only where the largest text leaves a whole line too little room.
    if one_line {
        buttons
    } else {
        buttons.flex_wrap().justify_end()
    }
}

/// The switch between the layouts, as high as the buttons beside it. Split is off while there is
/// no room for it and none can be made, and takes a press only to say so.
fn layout_switch(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = s.shown_layout();
    let key = |layout| match layout {
        DiffLayoutMode::SideBySide => SPLIT_KEY,
        DiffLayoutMode::Unified => "btn-layout-unified",
    };
    let no_room = s.split_room() == SplitRoom::None;
    let mut switch = crate::code_sides::switch_frame(
        "layout-switch",
        "How the diff is drawn",
        key(shown),
        theme,
    );
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        let active = layout == shown;
        let off = layout == DiffLayoutMode::SideBySide && no_room;
        let mut part = crate::code_sides::switch_part(key(layout), layout.label(), active, theme)
            .px(8.0)
            .py(2.0)
            .on_press(move |st: &mut AppState| st.pick_layout(layout))
            .child(
                text(layout.label())
                    .font(theme.small(kit))
                    .color(match (off, active) {
                        (true, _) => theme.muted.alpha(0.45),
                        (false, true) => theme.ink,
                        (false, false) => theme.ink_secondary,
                    }),
            );
        part = match layout {
            DiffLayoutMode::SideBySide => part.help(s.split_help()),
            DiffLayoutMode::Unified => part.help("Unified (s)"),
        };
        if off {
            part = part
                .hover(theme.bg)
                .aria_disabled(true)
                .aria_disabled_pressable(true)
                .on_hover_change(|st: &mut AppState, inside: bool, tx: &mut Tx| {
                    if inside || !st.changes.split_note.quiet() {
                        tx.live_only();
                    }
                });
        }
        switch = switch.child(part);
    }
    switch
}

/// How far the review has come, and how much of it has to be looked at again.
fn progress_words(s: &AppState) -> (String, Option<String>) {
    let summary = &s.summary;
    (
        format!(
            "{}/{} reviewed",
            summary.reviewed_files, summary.total_files
        ),
        (summary.stale_files > 0).then(|| format!("{} to look at again", summary.stale_files)),
    )
}

/// How far the review has come, in few words: the bar shows the rest.
/// Nothing where there is no file, and while the changes are being listed.
fn progress(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let line = row().key("toolbar-progress");
    if s.summary.total_files == 0 {
        return line;
    }
    let (reviewed, again) = progress_words(s);
    line.gap(6.0)
        .center_y()
        .child(
            text(reviewed)
                .key("toolbar-progress-text")
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .children(again.map(|again| text(again).font(theme.small(kit)).color(theme.warn)))
}

/// Comments and Ask, at the end of the page's bar above the panel they open.
pub(crate) fn panel_buttons(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let comments = s.all_comments.len() + s.comment_list().github_threads;
    let button = |key: &'static str,
                  label: String,
                  spoken: String,
                  help: &'static str,
                  tab: InspectorTab| {
        let shown = s.shows_panel_tab(tab);
        crate::frame_ui::bar_button(key, label, shown, theme, kit)
            .role("button")
            .label(spoken)
            .expanded(shown)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .help(help)
            .on_press(move |st: &mut AppState, tx: &mut Tx| st.toggle_panel_tab(tab, tx))
    };
    row()
        .key("panel-buttons")
        .gap(6.0)
        .center_y()
        .child(button(
            COMMENTS_BUTTON_KEY,
            match comments {
                0 => "Comments".to_string(),
                n => format!("Comments {n}"),
            },
            match comments {
                0 => "Comments".to_string(),
                1 => "Comments, 1".to_string(),
                n => format!("Comments, {n}"),
            },
            "Comments (i)",
            InspectorTab::Comments,
        ))
        .child(button(
            ASK_BUTTON_KEY,
            "Ask".to_string(),
            "Ask the assistant".to_string(),
            "Ask the assistant (A)",
            InspectorTab::Assistant,
        ))
}

/// The heading of the panel, with the button that puts it away.
pub(crate) fn panel_heading(
    title: impl Into<String>,
    close: impl Fn(&mut AppState) + 'static,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .key("panel-heading")
        .w_full()
        .px(12.0)
        .py(7.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            text(title.into())
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            row()
                .key("panel-close")
                .role("button")
                .label("Close the panel")
                .help("Close the panel")
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .hover(theme.hover)
                .on_press(move |st: &mut AppState| {
                    close(st);
                    st.settle_focus();
                })
                .child(text("×").font(theme.ui(kit)).color(theme.muted)),
        )
}

// ----- The part that is shown -------------------------------------------------------------

/// The button above the list: which part of the review it shows.
pub(crate) fn scope_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let ws = s.workspace.as_ref()?;
    let name = review_scope::scope_name(s.part_target(ws), &ws.context);
    Some(
        row()
            .key(SCOPE_BUTTON_KEY)
            .role("button")
            .label(format!("Shown: {name}"))
            .help("Choose what is shown (m)")
            .expanded(s.changes.scope.is_some())
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(5.0)
            .gap(6.0)
            .center_y()
            .radius(5.0)
            .fill(theme.bg)
            .border(1.0, theme.border)
            .hover_border(theme.accent)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState| st.toggle_scope_menu())
            .on_layout_tx(|st: &mut AppState, rect, tx: &mut Tx| {
                st.changes.scope_button.set(Some(rect));
                tx.live_only();
            })
            .child(
                text(name)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.ink),
            )
            .child(menu_arrow(theme)),
    )
}

/// The line above the panes when not everything is shown, and the way back.
pub(crate) fn scope_note(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.tab() != WindowTab::Changes || s.is_reloading() {
        return None;
    }
    let ws = s.workspace.as_ref()?;
    let note = review_scope::scope_note(s.part_target(ws), &ws.context, &s.summary)?;
    Some(
        row()
            .key(SCOPE_NOTE_KEY)
            .w_full()
            .px(12.0)
            .py(5.0)
            .gap(10.0)
            .center_y()
            .fill(theme.info.alpha(0.12))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
            .child(
                text(note)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.ink),
            )
            .child(
                row()
                    .key("scope-show-all")
                    .role("button")
                    .label("Show all changes")
                    .focusable(true)
                    .keyboard_focus_only()
                    .press_on_return()
                    .px(8.0)
                    .py(3.0)
                    .radius(4.0)
                    .fill(theme.bg)
                    .border(1.0, theme.border)
                    .hover_border(theme.accent)
                    .cursor(Cursor::Pointer)
                    .on_press(AppState::show_all_changes)
                    .child(
                        text("Show all changes")
                            .font(theme.small(kit))
                            .color(theme.ink),
                    ),
            ),
    )
}

/// The list of parts, under the button that opened it.
pub(crate) fn mount_scope_menu(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(at) = s.changes.scope else {
        return;
    };
    let scopes = std::rc::Rc::new(s.scopes());
    let shown = scopes.iter().position(|scope| s.is_scope_shown(scope));
    let height = theme.fonts.small.line_height + 12.0;
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let list = col()
        .key("scope-rows")
        .w_full()
        .growth(rows_land_at_once())
        .virtual_rows(
            scopes.len(),
            height,
            |_: &AppState, index| Cow::Owned(scope_row_key(index)),
            {
                let scopes = scopes.clone();
                move |_: &AppState, index| match scopes.get(index) {
                    Some(scope) => scope_row(
                        scope,
                        index,
                        index == at,
                        shown == Some(index),
                        &row_theme,
                        &row_kit,
                    ),
                    None => el(),
                }
            },
        )
        .virtual_rows_version((s.main_rows_stamp(), at, shown, scopes.len()))
        .no_scroll_anchor();
    let card = col()
        .role("dialog")
        .label("What is shown of the changes")
        .w(SCOPE_MENU_WIDTH)
        .shrink()
        .min_h(0.0)
        .radius(8.0)
        .padding(6.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .shadow(4.0, 16.0, theme.scrim)
        .child(
            kit.scroll_bar(
                col()
                    .key(SCOPE_SCROLL_KEY)
                    .role("listbox")
                    .label("Parts of the review")
                    .focusable(true)
                    .keyboard_focus_only()
                    .w_full()
                    .max_h(SCOPE_MENU_HEIGHT)
                    .min_h(0.0)
                    .shrink()
                    .scroll(ScrollSpec::default())
                    .child(list),
            ),
        );
    // Under the button, or where it is when the list is away.
    let [left, top] = match s
        .changes
        .scope_button
        .get()
        .filter(|_| s.panes().list.is_some())
    {
        Some([x, y, _, height]) => [x, y + height + 4.0],
        None => [s.strip_width() + 8.0, 110.0],
    };
    overlays.push(
        col()
            .key("scope-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pt(top)
            .pb(16.0)
            .pl(left)
            .items_start()
            .child(crate::dialog_ui::modal(
                card,
                SCOPE_MENU_KEY,
                |st: &mut AppState| st.changes.scope = None,
            )),
    );
}

fn scope_row(
    scope: &Scope,
    index: usize,
    under_cursor: bool,
    shown: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let spoken = match scope.detail.as_str() {
        "" => scope.label.clone(),
        detail => format!("Commit {detail}: {}", scope.label),
    };
    let mut line = row()
        .key(format!("scope-{index}"))
        .role("option")
        .label(spoken)
        .a11y_selected(shown)
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(8.0)
        .center_y()
        .radius(5.0)
        .border(
            1.0,
            if under_cursor {
                theme.border_focus
            } else {
                theme.bg
            },
        )
        .fill(if under_cursor {
            theme.selected_bg
        } else {
            theme.bg
        })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.choose_scope(index))
        .child(
            text(if shown { "✓" } else { " " })
                .w(theme.text_width(12.0))
                .font(theme.small(kit))
                .color(theme.accent)
                .a11y_hidden(),
        )
        .child(
            text(scope.label.clone())
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .font(theme.small(kit))
                .color(theme.ink),
        );
    if !scope.detail.is_empty() {
        line = line.child(
            text(scope.detail.clone())
                .font(theme.mono_small(kit))
                .color(theme.muted),
        );
    }
    line
}

// ----- The list ---------------------------------------------------------------------------

/// The heading of a triage group as this window names it. The key of the group's row stays
/// the core's name.
pub(crate) fn bucket_title(bucket: glintdiff_core::classify::TriageBucket) -> &'static str {
    match bucket {
        glintdiff_core::classify::TriageBucket::StaleOrFlagged => "Look again",
        other => other.label(),
    }
}

// ----- The end of a file ------------------------------------------------------------------

/// The last row of a file: which file is next and the button that goes there. `stamp` is the
/// version of the rows it is one of.
pub(crate) fn next_file_row_el(s: &AppState, stamp: u64, theme: &GuiTheme, kit: &Kit) -> El {
    if s.tab() != WindowTab::Changes {
        return el();
    }
    let small = |words: String, color| text(words).font(theme.small(kit)).color(color);
    let (lead, path, button) = match s.go_on() {
        GoOn::MarkAndGo(next) => (
            "After this:".to_string(),
            Some(next),
            Some("Mark reviewed and go on"),
        ),
        GoOn::Go(next) => ("Next to review:".to_string(), Some(next), Some("Go on")),
        GoOn::MarkLast(left_out) => (
            match left_out {
                0 => "The last file left to review.".to_string(),
                1 => "The last file of the list. 1 more it does not show is left.".to_string(),
                n => format!("The last file of the list. {n} more it does not show are left."),
            },
            None,
            Some("Mark reviewed"),
        ),
        GoOn::Hidden(1) => (
            "1 file the list does not show is not reviewed yet.".to_string(),
            None,
            Some("Show it"),
        ),
        GoOn::Hidden(n) => (
            format!("{n} files the list does not show are not reviewed yet."),
            None,
            Some("Show them"),
        ),
        GoOn::Elsewhere(left) => (left, None, Some("Show all changes")),
        GoOn::Done => (
            "Every file is reviewed.".to_string(),
            None,
            Some(s.primary_action_label()),
        ),
    };
    // With large text the words stand above the path.
    let words = row().grow(1.0).min_w(0.0).gap(6.0).center_y();
    let mut words = crate::views::wrap_when_enlarged(words, theme);
    if path.is_some() {
        // Where they do not fit beside the button, it goes below them.
        words = words.min_w(rune::text::advance(&lead, theme.small(kit)).ceil());
    }
    let lead = small(lead, theme.muted).key("next-file-lead").wrap();
    // A path gives way to the words before it, and a sentence alone takes another line.
    words = words.child(match path {
        Some(_) => lead,
        None => lead.w_full(),
    });
    if let Some(path) = path {
        words = words.child(
            text(path)
                .key("next-file-path")
                .min_w(0.0)
                .shrink()
                .truncate_head()
                .font(theme.mono_small(kit))
                .color(theme.ink),
        );
    }
    row()
        .key("next-file-row")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .flex_wrap()
        .radius(6.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .child(words)
        .children(button.map(|label| {
            row()
                .key(GO_ON_KEY)
                .role("button")
                .label(label)
                .px(12.0)
                .py(5.0)
                .radius(5.0)
                .fill(theme.accent)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState, tx: &mut Tx| {
                    if st.main_rows_are(stamp) {
                        st.mark_reviewed_and_go_on(tx);
                    }
                })
                .child(text(label).font(theme.small(kit)).color(theme.on_accent))
        }))
}

/// The same under a pane that has no rows: a rendered preview, a picture, a file without
/// lines.
pub(crate) fn next_file_footer(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.tab() != WindowTab::Changes || s.focused.is_none() {
        return None;
    }
    Some(
        col()
            .key("next-file-footer")
            .w_full()
            .padding(8.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
            .child(next_file_row_el(s, s.main_rows_stamp(), theme, kit)),
    )
}

/// The side Changed as its scenes start: the list has the keyboard and nothing is over it, with
/// comments of every kind on the open file and, when `pull_request` says so, a pull request.
pub(crate) fn changes_scene(s: &mut AppState, pull_request: bool) {
    s.clock = glintdiff_core::comment_time::sample_clock();
    s.palette_open = false;
    s.composer_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.status_message = None;
    s.close_side_form();
    s.show_tab(WindowTab::Changes, None);
    s.inspector_open = false;
    s.focus = FocusPane::Files;
    s.set_external(if pull_request {
        glintdiff_core::providers::sample_review_context()
    } else {
        glintdiff_core::providers::ExternalReviewContext::default()
    });
    if let Some(path) = s.focused.as_ref().map(|f| f.stat.path.clone()) {
        let comments = glintdiff_core::store::sample_located_comments(&path, 1);
        s.all_comments
            .retain(|c| comments.iter().all(|sample| sample.id != c.id));
        s.all_comments.splice(0..0, comments);
        s.refresh_comment_bodies();
    }
}

/// A review that is half done: every other run of files is reviewed, with a few that changed
/// since. Nothing is stored.
pub(crate) fn half_reviewed_scene(s: &mut AppState) {
    use glintdiff_core::store::DerivedStatus;

    changes_scene(s, false);
    let order = s.review_bar_versioned().0;
    let count = order.files.len();
    for (at, file) in order.files.iter().enumerate() {
        let status = match at {
            _ if at % 23 == 7 => DerivedStatus::Stale,
            _ if at < count / 3 || (at / 6) % 3 == 0 => DerivedStatus::Reviewed,
            _ => continue,
        };
        s.entries[file.entry].status = status;
    }
    let done = |e: &&glintdiff_core::ReviewedFileEntry| e.status == DerivedStatus::Reviewed;
    s.summary.reviewed_files = s.entries.iter().filter(done).count();
    s.nav_rows_changed();
}
