//! The search of the repository and the uses of a symbol, in the list of the Code tab.
//!
//! The list on the left of Code has two sides, `[Files | Search]` ([`CodeList`]). A search
//! (`g/`) and the uses of the symbol under the cursor (`gr`) fill the second one and stay there
//! while the reader goes through them: each match shows in the main pane as the cursor of the
//! list reaches it, and the keyboard stays in the list. `Enter` takes it to the file.
//!
//! What is found and what the status sentence says comes from
//! [`glintdiff_core::search::SearchView`], which both apps share; the scan runs on threads of
//! its own and a new one stops the one before it. The rows are
//! [`SearchRows`](crate::rows::SearchRows), built by index.
//!
//! An answer of a search only fills the list. It never moves the main pane or the keyboard.

use std::borrow::Cow;

use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::search::{
    REFERENCES_LABEL, SearchEvent, SearchMatch, SearchQuery, SearchRequest, SearchView,
};
use glintdiff_core::store::DiffSide;
use rune::{
    Cursor, El, Key, KeyEvent, ScrollSpec, Span, TextEdit, TextStyle, Tx, col, el, row, text,
};
use rune_kit::{Kit, TextInput};

use crate::focus_ui::{Move, NAV_PANE_KEY, pane_region};
use crate::frame_ui::WindowTab;
use crate::rows::{SearchRow, SearchRows};
use crate::theme::GuiTheme;
use crate::views::rows_land_at_once;
use crate::{AppState, ListKey, SEARCH_INPUT_KEY, SEARCH_SCROLL_KEY, WorkspaceView};

/// The button that ends a search and brings the files back.
pub const SEARCH_CLOSE_KEY: &str = "search-close";
/// The sentence that says how far the search has come and what it found.
pub const SEARCH_STATUS_KEY: &str = "search-status";
/// Rows a page is taken to hold before the list has been laid out.
const PAGE_BEFORE_LAYOUT: usize = 20;
/// How many characters of a line are shown before the match at most: the list is narrow, and
/// the match is what the row is for.
const CHARS_BEFORE_MATCH: usize = 14;

/// What the list on the left of Code shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CodeList {
    /// The files of the repository.
    #[default]
    Files,
    /// The matches of a search, or the uses of a symbol.
    Search,
}

/// What a search was asked for and of what: of another tree it is asked again.
#[derive(Clone, Debug)]
struct Asked {
    request: SearchRequest,
    /// `None` for the search of an item that is open again: it has not been run here yet.
    target: Option<DiffTarget>,
}

/// The place of a match, which is what a row is, whatever its place in the list.
pub(crate) type MatchPlace = (String, u32, usize);

/// What the window knows of the search beyond its matches.
#[derive(Debug, Default)]
pub struct SearchUi {
    asked: Option<Asked>,
    /// The reader moved the cursor of the list: matches that arrive do not move it any more.
    moved: bool,
    /// The match that was shown last.
    shown: Option<MatchPlace>,
    /// Where the reader was is in the jump history already: the search was opened in Changes.
    place_recorded: bool,
    /// The match the cursor goes back to when a search that was run again has it.
    again: Option<KeptMatch>,
    /// The field was opened on a query that was asked before: `Enter` asks it once more. A
    /// reader who goes to a match has `Enter` open that one again.
    reopened: bool,
    /// The cursor's row is brought into view when the list is on screen.
    reveal: bool,
    rows_in_view: usize,
}

/// A search of a review that is not on screen: what it was for and where its cursor was. The
/// matches are found again when it shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchPlace {
    pub(crate) request: SearchRequest,
    ran: bool,
    at: Option<KeptMatch>,
}

/// A match of a run before, which can be on another line by now.
#[derive(Clone, Debug, PartialEq)]
struct KeptMatch {
    at: MatchPlace,
    text: String,
}

impl KeptMatch {
    fn of(found: &SearchMatch) -> Self {
        Self {
            at: place_of(found),
            text: found.line_text.clone(),
        }
    }

    /// Which of `results` it is: the nearest line of the file with its text, else whatever is
    /// at its place now.
    fn find_in(&self, results: &[SearchMatch]) -> Option<usize> {
        let (path, line, column) = &self.at;
        let same_text = results.iter().enumerate().filter(|(_, found)| {
            &found.path == path && found.column == *column && found.line_text == self.text
        });
        same_text
            .min_by_key(|(_, found)| found.line.abs_diff(*line))
            .map(|(index, _)| index)
            .or_else(|| results.iter().position(|found| place_of(found) == self.at))
    }
}

fn place_of(found: &SearchMatch) -> MatchPlace {
    (found.path.clone(), found.line, found.column)
}

impl AppState {
    // ----- Which side of the list shows ---------------------------------------------------

    /// Whether the list on the left is the one with the matches.
    pub fn search_list_shown(&self) -> bool {
        self.tab() == WindowTab::Code && self.code.list == CodeList::Search
    }

    /// Shows the files or the search in the list. Neither forgets anything: the files stay
    /// where they were scrolled, and the matches stay until they are closed.
    pub fn show_code_list(&mut self, list: CodeList) {
        if self.code.list == list {
            return;
        }
        if list == CodeList::Search {
            if let Some(row) = self.nav_top_row() {
                self.views.memory_mut().nav_scroll = row;
            }
            if self.search.is_none() {
                self.new_text_search();
            }
            self.code.search.reveal = true;
        } else {
            self.pending_nav_scroll = Some(self.views.memory().nav_scroll);
        }
        self.code.list = list;
    }

    fn new_text_search(&mut self) {
        self.search_seq += 1;
        self.search = Some(SearchView::text(self.search_seq, SearchQuery::default()));
        if let Some(search) = &mut self.search {
            // Nothing is on its way before the query is asked.
            search.clear_results();
        }
        self.search_input = TextEdit::default();
        self.code.search = SearchUi {
            place_recorded: self.code.search.place_recorded,
            ..SearchUi::default()
        };
    }

    /// Code comes on screen with the search in its list. From Changes, where the reader was is
    /// recorded first, so that `Ctrl-o` goes back there, and a ref Code remembers is left: the
    /// search is of the review the reader is in.
    fn show_search_list(&mut self, follow: bool, mut tx: Option<&mut Tx>) {
        self.palette_open = false;
        if self.view() == WorkspaceView::Review {
            if self.tab() == WindowTab::Changes
                && let Some(current) = self.current_jump_location()
            {
                self.jump_history.push(current);
                self.code.search.place_recorded = true;
            }
            self.leave_remembered_ref();
            if follow {
                self.cross_over(tx.as_deref_mut());
            }
        }
        self.show_tab(WindowTab::Code, tx);
        self.show_code_list(CodeList::Search);
        if !self.list_shown() {
            self.toggle_file_list();
        }
        self.focus = FocusPane::Files;
    }

    /// Opens the search of the repository (`g/`, `⇧⌘F`) with the keyboard in its field. Nothing
    /// is scanned until `Enter`. A search that is there stays, with its query ready to be
    /// typed over.
    pub fn open_repo_search(&mut self) {
        let kept = self.search.as_ref().is_some_and(SearchView::is_text);
        self.show_search_list(false, None);
        if kept {
            let end = self.search_input.text.len();
            self.search_input.set_selection(0, end);
            self.code.search.reopened = true;
        } else {
            self.stop_search();
            self.new_text_search();
        }
        self.pending_focus = Some(SEARCH_INPUT_KEY);
    }

    /// `gr`: the uses of the symbol under the cursor, found by its name and scanned at once.
    pub fn open_references(&mut self, tx: Option<&mut Tx>) {
        if !self.acts_on_tab_file() {
            return;
        }
        let Some((name, language)) = self.identifier_at_cursor() else {
            self.status_message =
                Some("No symbol under the cursor to find references of.".to_string());
            return;
        };
        self.show_search_list(true, tx);
        self.stop_search();
        self.search_seq += 1;
        let search = SearchView::references(self.search_seq, name, language);
        let (seq, request) = (search.seq, search.request.clone());
        self.search = Some(search);
        self.search_input = TextEdit::default();
        self.code.search = SearchUi {
            place_recorded: self.code.search.place_recorded,
            ..SearchUi::default()
        };
        // The keyboard is for going through the uses.
        self.keyboard_to(FocusPane::Files);
        self.start_search(seq, request);
    }

    /// Ends the search: its run stops, its matches go and the files are back in the list. The
    /// match that shows stays in the main pane.
    pub fn close_search(&mut self) {
        self.stop_search();
        self.search = None;
        self.search_input = TextEdit::default();
        self.code.search = SearchUi::default();
        self.show_code_list(CodeList::Files);
        if self.tab() == WindowTab::Code && self.focus == FocusPane::Files {
            self.keyboard_to(FocusPane::Files);
        }
    }

    fn stop_search(&mut self) {
        if self.search.as_ref().is_some_and(|search| search.running) {
            self.background.cancel_search();
        }
    }

    // ----- Asking -------------------------------------------------------------------------

    /// Keeps the query in step with its field. A changed query drops the matches: they answer
    /// a question that is no longer asked.
    pub fn sync_search_input(&mut self) {
        let typed = self.search_input.text.clone();
        let Some(search) = &mut self.search else {
            return;
        };
        if search.query().is_none_or(|query| query.text == typed) {
            return;
        }
        let mut query = search.query().cloned().unwrap_or_default();
        query.text = typed;
        self.replace_query(query);
    }

    /// Flips one setting of the query (`regex`, or matching case).
    pub fn toggle_search_option(&mut self, regex: bool) {
        let Some(mut query) = self.search.as_ref().and_then(SearchView::query).cloned() else {
            return;
        };
        if regex {
            query.options.regex = !query.options.regex;
        } else {
            query.options.case_sensitive = !query.options.case_sensitive;
        }
        self.replace_query(query);
    }

    fn replace_query(&mut self, query: SearchQuery) {
        self.background.cancel_search();
        if let Some(search) = &mut self.search {
            search.set_query(query);
        }
        self.code.search.asked = None;
        self.code.search.shown = None;
        self.code.search.again = None;
    }

    /// Whether the matches in the list, or the ones on their way, answer the query as it is.
    fn search_was_asked(&self) -> bool {
        self.search.as_ref().is_some_and(|search| {
            let asked = self.code.search.asked.as_ref();
            asked.is_some_and(|asked| asked.request == search.request)
        })
    }

    /// Starts `request` as run `seq`, in place of the run before it.
    fn start_search(&mut self, seq: u64, request: SearchRequest) {
        if request.is_empty() {
            self.status_message = Some("Type what to search for first.".to_string());
            return;
        }
        let Some((repo, context)) = self
            .workspace
            .as_ref()
            .map(|ws| (ws.git.clone(), ws.context.clone()))
        else {
            return;
        };
        let Some(search) = self.search.as_mut().filter(|search| search.seq == seq) else {
            return;
        };
        search.restart(seq);
        let target = self.repo_target();
        self.code.search.moved = false;
        self.code.search.reopened = false;
        self.code.search.asked = Some(Asked {
            request: request.clone(),
            target: Some(target.clone()),
        });
        // On the search's own threads, also in a test or a headless render: the list fills in
        // as its answers arrive.
        self.background
            .start_search(repo, context, target, DiffSide::New, request, seq);
    }

    /// `Enter` in the field: the query is asked, and its first match is the one to start from.
    fn ask_query(&mut self) {
        self.code.search.again = None;
        self.code.search.shown = None;
        self.restart_search();
    }

    /// The reader asked to read the files again (`r`): the matches are of the files before.
    /// They stay until the list is on screen, which finds them again.
    pub(crate) fn search_is_of_files_before(&mut self) {
        let target = self.repo_target();
        if let Some(asked) = &mut self.code.search.asked {
            asked.target.take_if(|asked| *asked == target);
        }
    }

    /// Runs the query as it is now.
    pub fn restart_search(&mut self) {
        let Some(request) = self.search.as_ref().map(|search| search.request.clone()) else {
            return;
        };
        self.search_seq += 1;
        let seq = self.search_seq;
        if let Some(search) = &mut self.search {
            search.seq = seq;
        }
        self.start_search(seq, request);
    }

    /// Called by the poll of every frame. A list whose matches are of another tree than the one
    /// Code shows now (another ref, another part of the work, an item that is open again), or of
    /// files that have been read again since, is found again, while it is on screen; and the row
    /// of the cursor comes into view when the list has.
    pub(crate) fn keep_search_current(&mut self, tx: &mut Tx) -> bool {
        if !self.search_list_shown() || !self.has_worker() || self.is_reloading() {
            return false;
        }
        let target = self.repo_target();
        let of_another_tree = self.search_was_asked()
            && (self.code.search.asked.as_ref())
                .is_some_and(|asked| asked.target.as_ref() != Some(&target));
        if of_another_tree {
            let at = self.search_cursor_match();
            self.code.search.again = self.code.search.again.take().or(at);
            let asked = self.code.search.asked.as_ref();
            if asked.is_some_and(|asked| asked.target.is_some()) {
                self.code.search.shown = None;
            }
            self.restart_search();
            return true;
        }
        if self.code.search.reveal && self.list_shown() && !self.covers_review() {
            self.code.search.reveal = false;
            self.reveal_search_row(tx);
            return true;
        }
        false
    }

    /// One event of a search run.
    pub fn apply_search_event(&mut self, seq: u64, event: SearchEvent) {
        let finished = matches!(event, SearchEvent::Finished { .. });
        let Some(search) = &mut self.search else {
            return;
        };
        if !search.apply(seq, event) || self.code.search.moved {
            return;
        }
        // The cursor is on the first row for as long as the reader has not moved it: a
        // definition that is found late goes above what was there.
        let rows = self.search_rows();
        let mut to = rows.match_from(0).and_then(|row| rows.result(row));
        if let (Some(search), Some(again)) = (&self.search, &self.code.search.again)
            && let Some(found) = again.find_in(&search.results)
        {
            to = Some(found);
            self.code.search.reveal |= finished;
        }
        if finished {
            self.code.search.again = None;
        }
        if let (Some(search), Some(to)) = (&mut self.search, to) {
            search.selected = to;
        }
    }

    // ----- Going through the matches ------------------------------------------------------

    fn search_rows(&self) -> std::rc::Rc<SearchRows> {
        self.search_rows_versioned()
            .map(|(rows, _)| rows)
            .unwrap_or_default()
    }

    fn search_cursor_match(&self) -> Option<KeptMatch> {
        let search = self.search.as_ref()?;
        search.selected_match().map(KeptMatch::of)
    }

    /// The row the cursor of the list is on.
    fn search_cursor_row(&self, rows: &SearchRows) -> Option<usize> {
        let selected = self.search.as_ref()?.selected;
        (0..rows.len()).find(|&row| rows.result(row) == Some(selected))
    }

    fn reveal_search_row(&self, tx: &mut Tx) {
        let rows = self.search_rows();
        if let Some(row) = self.search_cursor_row(&rows) {
            // The heading of the first match belongs to it.
            let from = if rows.match_from(0) == Some(row) {
                0
            } else {
                row
            };
            tx.scroll_into_view_in(SEARCH_SCROLL_KEY, rows.key(from).to_string());
        }
    }

    /// A step of the list's cursor, which shows the match it reaches in the main pane.
    pub(crate) fn move_in_search(&mut self, step: Move, tx: &mut Tx) {
        let rows = self.search_rows();
        let (Some(first), Some(last)) = (rows.match_from(0), rows.last_match()) else {
            return;
        };
        let page = match self.code.search.rows_in_view {
            0 => PAGE_BEFORE_LAYOUT,
            n => n.saturating_sub(1),
        };
        let at = self.search_cursor_row(&rows);
        let to = match (step, at) {
            (Move::Top, _) | (_, None) => first,
            (Move::Bottom, _) => last,
            (Move::Left, _) => return,
            (Move::Right | Move::Activate, Some(_)) => {
                self.show_search_match(Some(tx));
                self.focus_pane(FocusPane::Diff, tx);
                return;
            }
            (step, Some(at)) => match step.rows(page) {
                // The first press shows the match the cursor starts on.
                Some(1) if self.code.search.shown.is_none() && !self.code.search.moved => at,
                Some(delta) => rows.step(at, delta),
                None => return,
            },
        };
        self.search_cursor_to(to, &rows, tx);
    }

    fn search_cursor_to(&mut self, row: usize, rows: &SearchRows, tx: &mut Tx) {
        let Some(result) = rows.result(row) else {
            return;
        };
        if let Some(search) = &mut self.search {
            search.selected = result;
        }
        self.code.search.moved = true;
        self.code.search.reopened = false;
        self.reveal_search_row(tx);
        self.show_search_match(Some(tx));
    }

    /// `]` with the search in the list: the first match of the file after this one.
    pub(crate) fn next_file_of_search(&mut self, tx: &mut Tx) {
        let rows = self.search_rows();
        let next = self
            .search_cursor_row(&rows)
            .and_then(|at| {
                (at..rows.len()).find(|&r| matches!(rows.get(r), Some(SearchRow::File { .. })))
            })
            .and_then(|file| rows.match_from(file));
        match next {
            Some(row) => self.search_cursor_to(row, &rows, tx),
            None => self.status_message = Some("That was the last file of the list.".to_string()),
        }
    }

    /// A press on the row of the match at `path:line:column`. The row names the match, not its
    /// place in the list.
    pub fn select_search_result(&mut self, path: &str, line: u32, column: usize) {
        let Some(search) = &mut self.search else {
            return;
        };
        let at = (search.results.iter())
            .position(|m| m.path == path && m.line == line && m.column == column);
        let Some(index) = at else {
            return;
        };
        search.selected = index;
        self.code.search.moved = true;
        self.code.search.reopened = false;
        self.show_search_match(None);
    }

    /// Whether the place in the main pane is one to come back to with `Ctrl-o`: going from
    /// match to match leaves none behind, going to the first one does.
    fn leaves_place_for_match(&mut self) -> bool {
        if std::mem::take(&mut self.code.search.place_recorded) {
            return false;
        }
        let Some((path, line, _)) = &self.code.search.shown else {
            return true;
        };
        let here = self.main_place();
        here.is_none_or(|place| &place.path != path || place.line != *line)
    }

    /// Shows the match the cursor of the list is on in the main pane, at its line and column.
    /// The keyboard stays where it is.
    pub fn show_search_match(&mut self, tx: Option<&mut Tx>) {
        let Some(found) = (self.search.as_ref())
            .and_then(SearchView::selected_match)
            .cloned()
        else {
            return;
        };
        let record = self.leaves_place_for_match();
        self.code.search.shown = Some(place_of(&found));
        // A file that was to follow the reader from another tab does not come after this one.
        self.pending_repo_handoff = None;
        self.expand_parents_of(&found.path);
        // The jump, not the load, puts the cursor on the line: a file that still has to be read
        // finishes through `continue_jump_after_load`, as a symbol's jump does.
        let status_before = self.status_message.clone();
        let (line, column) = (found.line, Some(found.column));
        self.navigate_to_line_now(found.path.clone(), line, column, record, tx);
        // The jump says why it could not land ("line not there", "the review is being
        // reloaded"); the match's place is only for a jump that did not.
        if self.status_message == status_before {
            self.status_message = Some(found.place());
        }
    }

    /// The keys of the query's field that are not typed: `Esc` ends the search, `Enter` runs it,
    /// also once more when the field was just opened, or opens the match under the cursor, `↑` / `↓` go through the matches, `Tab` takes
    /// the keyboard to the list, and `Alt-r` / `Alt-c` switch the regular expression and
    /// matching case.
    pub fn search_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(regex) = crate::search_setting_key(e) {
            self.toggle_search_option(regex);
            return true;
        }
        if e.key == Key::Tab {
            if e.mods.shift || self.search_rows().is_empty() {
                self.cycle_focus(e.mods.shift, tx);
            } else {
                self.focus_pane(FocusPane::Files, tx);
            }
            return true;
        }
        match ListKey::from_event(e) {
            Some(ListKey::Dismiss) => self.close_search(),
            Some(ListKey::Next) => self.move_in_search(Move::Down, tx),
            Some(ListKey::Previous) => self.move_in_search(Move::Up, tx),
            Some(ListKey::Accept) if self.search_was_asked() && !self.code.search.reopened => {
                self.move_in_search(Move::Activate, tx);
            }
            Some(ListKey::Accept) => self.ask_query(),
            None => return false,
        }
        true
    }

    // ----- An item that is left and opened again ------------------------------------------

    /// The search of the review on screen, for when it is opened again.
    pub(crate) fn search_place(&self) -> Option<SearchPlace> {
        let search = self.search.as_ref()?;
        Some(SearchPlace {
            request: search.request.clone(),
            ran: self.search_was_asked(),
            at: (self.code.search.again.clone()).or_else(|| self.search_cursor_match()),
        })
    }

    /// The search a review was left with, or none for a review that is new here. It is run
    /// when its list shows ([`Self::keep_search_current`]).
    pub(crate) fn restore_search(&mut self, place: Option<SearchPlace>) {
        self.stop_search();
        self.search = None;
        self.search_input = TextEdit::default();
        self.code.search = SearchUi::default();
        let Some(place) = place else {
            return;
        };
        self.search_seq += 1;
        let mut search = match &place.request {
            SearchRequest::Text(query) => {
                self.search_input = TextEdit::new(&query.text);
                SearchView::text(self.search_seq, query.clone())
            }
            SearchRequest::References { name, language } => {
                SearchView::references(self.search_seq, name.clone(), *language)
            }
        };
        search.clear_results();
        self.search = Some(search);
        self.code.search.again = place.at;
        self.code.search.asked = place.ran.then_some(Asked {
            request: place.request,
            target: None,
        });
    }

    /// Puts `search` in the list as if it had been asked for here, for the scenes.
    pub(crate) fn show_search_for_scene(&mut self, mut search: SearchView) {
        self.show_search_list(false, None);
        // How wide the window is is not known yet: in a narrow one the list has the panel's place.
        self.frame.list_brought_out = true;
        // Every search has a number of its own, by which its rows are known.
        self.search_seq += 1;
        search.seq = self.search_seq;
        if let Some(query) = search.query() {
            self.search_input = TextEdit::new(&query.text);
        }
        self.code.search.asked = Some(Asked {
            request: search.request.clone(),
            target: Some(self.repo_target()),
        });
        self.search = Some(search);
    }
}

// ----- Drawing ----------------------------------------------------------------------------

/// The keys of the query's field, for its `on_key_preview`.
fn field_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    s.search_key(e, tx)
}

/// The two sides of Code's list as a segmented control.
pub(crate) fn list_segments(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let segment = |key: &'static str, label: &'static str, help: &'static str, list: CodeList| {
        let active = s.code.list == list;
        row()
            .key(key)
            .role("tab")
            .label(label)
            .a11y_selected(active)
            .help(help)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .grow(1.0)
            .center()
            .px(8.0)
            .py(3.0)
            .radius(5.0)
            .cursor(Cursor::Pointer)
            .fill(if active {
                theme.selected_bg
            } else {
                theme.panel
            })
            .on_press(move |st: &mut AppState| {
                st.show_code_list(list);
                if list == CodeList::Search && !st.search_was_asked() {
                    st.pending_focus = Some(SEARCH_INPUT_KEY);
                }
            })
            .child(text(label).font(theme.small(kit)).color(if active {
                theme.accent
            } else {
                theme.muted
            }))
    };
    row()
        .key("code-list-kind")
        .role("tablist")
        .label("Files or search")
        .focus_group()
        .w_full()
        .gap(2.0)
        .padding(2.0)
        .radius(7.0)
        .border(1.0, theme.border_subtle)
        .child(segment(
            "code-list-files",
            "Files",
            "The files of the repository (gF)",
            CodeList::Files,
        ))
        .child(segment(
            "code-list-search",
            "Search",
            "Search the repository (g/)",
            CodeList::Search,
        ))
}

/// The list of Code while it shows a search.
pub(crate) fn render_search_list(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut header = col()
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(list_segments(s, theme, kit));
    let mut list = col().w_full().padding(6.0);
    if let Some(search) = &s.search {
        header = header.children(search_header(s, search, theme, kit));
        list = search_rows_el(s, list, theme, kit);
    }
    let pane = col()
        .key(NAV_PANE_KEY)
        .w(s.list_width())
        .h_full()
        .fill(theme.panel)
        .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
        .child(header)
        .child(
            kit.scroll_bar(
                col()
                    .key(SEARCH_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(list),
            ),
        );
    pane_region(pane, FocusPane::Files, "Search results", s, theme)
}

/// What is searched for, with the way to end it, and what the search says of itself.
fn search_header(s: &AppState, search: &SearchView, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let close = row()
        .key(SEARCH_CLOSE_KEY)
        .role("button")
        .label("End the search")
        .help("End the search and show the files (Esc)")
        .px(6.0)
        .py(3.0)
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .hover(theme.hover)
        .on_press(|st: &mut AppState| st.close_search())
        .child(
            text("×")
                .font(theme.small(kit))
                .color(theme.muted)
                .a11y_hidden(),
        );
    let mut parts = Vec::new();
    match &search.request {
        SearchRequest::Text(query) => {
            let input = TextInput::new(&s.search_input)
                .label("Repository search query")
                .placeholder("Search the repository…")
                .width(None)
                .on_edit(|st: &mut AppState| &mut st.search_input)
                .on_change(|st: &mut AppState, _| st.sync_search_input())
                .build(kit);
            let field = col()
                .key(SEARCH_INPUT_KEY)
                .grow(1.0)
                .min_w(0.0)
                .on_key_preview(field_key)
                .child(input);
            let line = row().w_full().gap(4.0).center_y();
            parts.push(line.child(field).child(close));
            let chip = |key: &'static str, label, spoken: &'static str, on: bool, regex: bool| {
                row()
                    .key(key)
                    .role("button")
                    .label(spoken)
                    .checked(on)
                    .help(spoken)
                    .px(6.0)
                    .py(2.0)
                    .radius(4.0)
                    .cursor(Cursor::Pointer)
                    .fill(if on { theme.selected_bg } else { theme.panel })
                    .border(
                        1.0,
                        if on {
                            theme.accent
                        } else {
                            theme.border_subtle
                        },
                    )
                    .on_press(move |st: &mut AppState| st.toggle_search_option(regex))
                    .child(text(label).font(theme.mono_small(kit)).color(if on {
                        theme.accent
                    } else {
                        theme.muted
                    }))
            };
            let options = query.options;
            parts.push(
                row()
                    .w_full()
                    .gap(4.0)
                    .child(chip(
                        "search-regex",
                        ".*",
                        "Regular expression (Alt-r)",
                        options.regex,
                        true,
                    ))
                    .child(chip(
                        "search-case",
                        "Aa",
                        "Match case (Alt-c)",
                        options.case_sensitive,
                        false,
                    )),
            );
        }
        SearchRequest::References { name, .. } => {
            let heading = format!("Uses of {name}");
            let of = heading.len() - name.len();
            let end = heading.len();
            parts.push(
                row()
                    .w_full()
                    .gap(4.0)
                    .center_y()
                    .child(
                        text(heading)
                            .spans(vec![Span::new(of, end).color(theme.accent)])
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0)
                            .font(theme.ui_semibold(kit))
                            .color(theme.ink),
                    )
                    .child(close),
            );
            parts.push(note(
                "search-label",
                REFERENCES_LABEL.to_string(),
                theme.muted,
                theme,
                kit,
            ));
        }
    }
    if s.is_read_only_browse()
        && let Some(scope) = glintdiff_core::refs::browse_search_note(s.browse_ref())
    {
        parts.push(note("repo-search-scope", scope, theme.warn, theme, kit));
    }
    let status = if s.search_was_asked() {
        search.status_line()
    } else {
        "Press Enter to search.".to_string()
    };
    parts.push(note(
        SEARCH_STATUS_KEY,
        status,
        theme.ink_secondary,
        theme,
        kit,
    ));
    parts
}

fn note(
    key: &'static str,
    said: impl Into<String>,
    color: rune::Color,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    text(said.into())
        .key(key)
        .wrap()
        .w_full()
        .font(theme.small(kit))
        .color(color)
}

fn search_rows_el(s: &AppState, list: El, theme: &GuiTheme, kit: &Kit) -> El {
    let Some((rows, version)) = s
        .search_rows_versioned()
        .filter(|(rows, _)| !rows.is_empty())
    else {
        return list;
    };
    let estimate = theme.fonts.small.line_height + 8.0;
    let (theme, kit) = (theme.clone(), kit.clone());
    let keys = rows.clone();
    list.key("search-rows")
        .growth(rows_land_at_once())
        .virtual_rows(
            rows.len(),
            estimate,
            move |_: &AppState, index| Cow::Owned(keys.key(index).to_string()),
            move |st: &AppState, index| search_row_el(st, &rows, index, &theme, &kit),
        )
        .virtual_rows_version(version)
        .on_visible_rows(|st: &mut AppState, in_view| {
            st.code.search.rows_in_view = in_view.len();
            // Nothing the view draws depends on it.
            false
        })
}

/// One row of the list: a heading, a file with how many places it has, or a match.
fn search_row_el(s: &AppState, rows: &SearchRows, index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(search) = &s.search else {
        return el();
    };
    match rows.get(index) {
        Some(SearchRow::Heading(heading)) => row().w_full().px(6.0).pt(4.0).pb(4.0).child(
            text(*heading)
                .font(theme.section_heading(kit))
                .color(theme.muted),
        ),
        Some(SearchRow::File { path, places }) => {
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
            row()
                .w_full()
                .px(6.0)
                .pt(8.0)
                .pb(4.0)
                .gap(6.0)
                .center_y()
                .child(
                    text(name.to_string())
                        .truncate()
                        .min_w(0.0)
                        .shrink()
                        .font(TextStyle {
                            weight: 600.0,
                            ..theme.small(kit)
                        })
                        .color(theme.ink),
                )
                .child(
                    text(folder.to_string())
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(
                    text(places.to_string())
                        .font(theme.mono_small(kit))
                        .color(theme.muted),
                )
        }
        Some(SearchRow::Match { result, definition }) => {
            let Some(found) = search.results.get(*result) else {
                return el();
            };
            match_row_el(
                s,
                found,
                *result == search.selected,
                *definition,
                theme,
                kit,
            )
        }
        None => el(),
    }
}

fn match_row_el(
    s: &AppState,
    found: &SearchMatch,
    selected: bool,
    definition: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let (path, line, column) = place_of(found);
    let (folder, name) = found.path.rsplit_once('/').unwrap_or(("", &found.path));
    let folder = folder.to_string();
    let (said, span) = if definition {
        // The heading says what it is; which file it is in is what the row has to say. The name
        // comes first: a long path is cut at its end.
        (name.to_string(), None)
    } else {
        line_around_match(&found.line_text, found.highlight())
    };
    let marked = span.map(|(start, end)| Span {
        underline: Some(theme.accent),
        ..Span::new(start, end).color(theme.accent).bold()
    });
    let has_keyboard = s.focused_pane() == FocusPane::Files;
    let mut row = row()
        .w_full()
        .pl(14.0)
        .pr(6.0)
        .py(4.0)
        .gap(8.0)
        .radius(5.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .help(found.place())
        .on_press(move |st: &mut AppState| st.select_search_result(&path, line, column))
        .child(
            text(format!("{line:>4}"))
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
        .child({
            let said = text(said)
                .spans(marked.into_iter().collect::<Vec<_>>())
                .truncate()
                .min_w(0.0)
                .font(theme.mono_small(kit))
                .color(if selected {
                    theme.ink
                } else {
                    theme.ink_secondary
                });
            if definition {
                said.shrink()
            } else {
                said.grow(1.0)
            }
        })
        .children(definition.then(|| {
            text(folder)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.muted)
        }));
    row = if selected {
        row.fill(theme.selected_bg)
    } else {
        row.hover(theme.hover)
    };
    if selected && has_keyboard {
        row = row.border(1.0, theme.border_focus);
    }
    row
}

/// The part of a line a row shows, with the match in it: without its indentation, and cut on
/// the left when the match would be out of the row's sight.
fn line_around_match(line: &str, at: Option<(usize, usize)>) -> (String, Option<(usize, usize)>) {
    let indent = line.len() - line.trim_start().len();
    let Some((start, length)) = at else {
        return (line[indent..].to_string(), None);
    };
    let end = start + length;
    if !line.is_char_boundary(start) || !line.is_char_boundary(end) {
        return (line[indent..].to_string(), None);
    }
    let from = indent.min(start);
    let before = &line[from..start];
    let kept = before.char_indices().rev().nth(CHARS_BEFORE_MATCH);
    let (mark, from) = match kept {
        Some((cut, _)) if cut > 0 => ("…", from + cut),
        _ => ("", from),
    };
    let shift = |byte: usize| byte - from + mark.len();
    (
        format!("{mark}{}", &line[from..]),
        Some((shift(start), shift(end))),
    )
}

#[cfg(test)]
mod search_list_tests {
    use super::*;

    #[test]
    fn a_match_far_into_its_line_is_in_the_rows_sight() {
        let shown = |line: &str, word: &str| {
            let start = line.find(word).unwrap();
            let (said, span) = line_around_match(line, Some((start, word.len())));
            let (from, to) = span.unwrap();
            assert_eq!(&said[from..to], word);
            said
        };
        assert_eq!(
            shown("    let total = sum();", "total"),
            "let total = sum();"
        );
        assert_eq!(
            shown(
                "        let ærlig = collect_every_single_item(total);",
                "total"
            ),
            "…ry_single_item(total);"
        );
        // A match in the indentation, and one the kept part of the line does not reach.
        assert_eq!(shown("  x", " "), "  x");
        assert_eq!(line_around_match("  long…", None), ("long…".into(), None));
    }
}
