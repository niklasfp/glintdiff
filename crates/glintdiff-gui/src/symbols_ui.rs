//! Outline: the symbols of the file in the main pane, as a section below the list of files on
//! the left, on every side of the Code tab. The tree, the search in it and the cursor are
//! `glintdiff_core::symbol_list::SymbolList`; this module feeds it, sizes the section and draws
//! it.
//!
//! It can be put away, and then it is gone: no line of it is left and nothing is worked out for
//! it. Whether it is shown and how high it is belongs to the window and is kept for the next
//! start (`glintdiff_core::window_layout`).
//!
//! The section is one half of the left pane and has a keyboard of its own there:
//! [`AppState::outline_has_keyboard`] says which half the keys of that pane go to. What chose
//! the list above makes no difference to it ([`pane_with_outline`]).
//!
//! The rows are built by index for the part of the list in view (`El::virtual_rows`), and the
//! symbol the reader is in is looked for when the reader or the list has moved and not in a
//! frame ([`AppState::follow_reader_in_outline`]), so a long outline costs what is on screen.

use std::borrow::Cow;
use std::cell::Cell;
use std::sync::mpsc;
use std::time::Duration;

use glintdiff_core::ast::SymbolChangeKind;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::store::DiffSide;
use glintdiff_core::symbol_list::SymbolItem;
use glintdiff_core::window_layout::WindowLayout;
use glintdiff_core::workspace_view::WorkspaceView;
use rune::{
    Cursor, El, Key, KeyEvent, LiveRegion, ScrollSpec, Span, TextEdit, TextStyle, Tx, col, el, row,
    text,
};
use rune_kit::{Kit, TextInput};

use crate::code_sides::CODE_SIDES;
use crate::focus_ui::{Move, NAV_PANE_KEY, pane_region, pane_ring};
use crate::frame_ui::WindowTab;
use crate::pane_line::PaneLine;
use crate::theme::GuiTheme;
use crate::views::rows_land_at_once;
use crate::{AppState, MainViewMode};

/// The search field. `Tx::focus` with this key puts the caret in it.
pub const SYMBOL_FILTER_INPUT_KEY: &str = "outline-search";
/// The list, which takes the keyboard focus as a whole.
pub const SYMBOL_LIST_KEY: &str = "outline-list";
/// The scroll viewport of the list.
pub const SYMBOL_SCROLL_KEY: &str = "outline-scroll";
/// The section, the button that puts it away, and the switch between what changed and the whole file.
pub const OUTLINE_KEY: &str = "outline";
pub const OUTLINE_CLOSE_KEY: &str = "outline-close";
pub const OUTLINE_CHANGED_KEY: &str = "outline-changed";
pub const OUTLINE_ALL_KEY: &str = "outline-all";
/// The way to the whole file when nothing that changed is found.
pub const OUTLINE_SHOW_ALL_KEY: &str = "outline-show-all";
/// The list of files and its header, above the section.
pub(crate) const FILES_PART_KEY: &str = "files-part";
/// Rows the page keys move the list cursor by.
const SYMBOL_PAGE_ROWS: isize = 10;
/// Points a row is indented by per symbol around it.
const INDENT_STEP: f32 = 12.0;

/// The least the files keep of the pane, with their header, before the Outline gets anything.
const MIN_FILES_HEIGHT: f32 = 260.0;
/// The least the Outline is open with: its heading, its search and a few rows.
const MIN_OUTLINE_HEIGHT: f32 = 140.0;
/// The part of the pane it has until the reader has moved the line above it.
const OUTLINE_SHARE: f32 = 0.4;
/// What is above and below the left pane in the window, until the pane has been laid out.
const AROUND_PANE: f32 = 110.0;
/// How high the window is taken to be until its first frame.
const FIRST_WINDOW_HEIGHT: f32 = 820.0;

const TOO_LOW: &str = "The window is too low to show the outline below the files.";

/// How long a window that closes waits for its layout to be written.
const LAST_WRITE: Duration = Duration::from_millis(500);

/// How the section is, beyond its rows. It belongs to the window.
#[derive(Debug, Default)]
pub struct OutlineUi {
    /// Put away.
    hidden: bool,
    /// How high the reader made it.
    pub(crate) height: Option<f32>,
    /// It has the keyboard of the left pane, by side of the Code tab: each keeps its own.
    keyboard: [bool; CODE_SIDES.len()],
    /// How high the left pane is, once it was laid out, and the window.
    room: Cell<Option<f32>>,
    pub(crate) window_height: Cell<f32>,
    /// Where the reader was when the list last followed.
    followed: Option<Followed>,
    /// Keeps what is chosen here for the next start; only in a real window.
    keeper: Option<LayoutKeeper>,
}

/// The thread that writes the layout, one after the other, so the last one is what is kept. A
/// layout that cannot be written is not worth a word: the next start is as the last that could.
#[derive(Debug)]
struct LayoutKeeper {
    layouts: mpsc::Sender<WindowLayout>,
    /// Ends when everything is written, once `layouts` is dropped.
    written: mpsc::Receiver<()>,
    /// What the file says, or will.
    kept: WindowLayout,
}

impl LayoutKeeper {
    fn start(file: std::path::PathBuf, kept: WindowLayout) -> Option<Self> {
        let (layouts, asked) = mpsc::channel::<WindowLayout>();
        let (done, written) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("glintdiff-window-layout".to_string())
            .spawn(move || {
                let _done = done;
                for layout in asked {
                    let _ = layout.save(&file);
                }
            })
            .ok()?;
        Some(Self {
            layouts,
            written,
            kept,
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Followed {
    path: Option<String>,
    revision: u64,
    line: Option<(DiffSide, u32)>,
    /// The symbol the reader is in and its row.
    item: Option<usize>,
    row: Option<usize>,
}

/// What the reader has looked for in the Outline of a file, and where its cursor is.
#[derive(Debug)]
pub(crate) struct OutlineSearch {
    path: String,
    query: String,
    changed_only: bool,
    cursor: usize,
}

impl OutlineUi {
    /// The section of the next review in the window: as it was, for another file.
    pub(crate) fn for_another_review(&mut self) -> Self {
        Self {
            keyboard: Default::default(),
            followed: None,
            ..std::mem::take(self)
        }
    }
}

fn side_index(side: WindowTab) -> usize {
    CODE_SIDES.iter().position(|&s| s == side).unwrap_or(0)
}

impl AppState {
    /// Hands the symbols of the file in the main pane to the list. Called whenever a file was
    /// loaded or closed: another file clears the search, the same file keeps it. The list is
    /// empty while the Outline is put away.
    pub(crate) fn sync_symbol_list(&mut self) {
        match self.main_view_mode {
            _ if self.outline.hidden => self.symbols.clear(),
            MainViewMode::Source => match &self.source_view {
                Some(source) => {
                    let change = source.change.as_deref();
                    self.symbols.show_file(
                        &source.path,
                        &source.symbols,
                        change.and_then(|change| change.changed_symbols.as_deref()),
                    );
                }
                None => self.symbols.clear(),
            },
            MainViewMode::Diff => match &self.focused {
                Some(focused) => self.symbols.show_file(
                    &focused.stat.path,
                    &focused.symbols,
                    Some(&focused.changed_symbols),
                ),
                None => self.symbols.clear(),
            },
        }
        if self.symbol_filter.text != self.symbols.query() {
            self.symbol_filter = TextEdit::new(self.symbols.query());
        }
    }

    /// The Outline as it is of the file in the pane, before that file is put aside.
    pub(crate) fn outline_search(&self) -> Option<OutlineSearch> {
        Some(OutlineSearch {
            path: self.symbols.path()?.to_string(),
            query: self.symbols.query().to_string(),
            changed_only: self.symbols.changed_only(),
            cursor: self.symbols.cursor(),
        })
    }

    /// The file is back in the pane, and its Outline as the reader left it.
    pub(crate) fn restore_outline_search(&mut self, search: OutlineSearch) {
        if self.symbols.path() == Some(search.path.as_str()) {
            self.symbols.set_changed_only(search.changed_only);
            self.set_symbol_filter(&search.query);
            self.symbols.set_cursor(search.cursor);
        }
    }

    /// The next file in the pane is not the one the list has followed, also when it is another
    /// version of the same one.
    pub(crate) fn outline_follows_afresh(&mut self) {
        self.outline.followed = None;
    }

    // ----- The section --------------------------------------------------------------------

    /// Whether the section is on screen.
    pub(crate) fn outline_shown(&self) -> bool {
        self.outline_height().is_some()
    }

    fn outline_room(&self) -> f32 {
        let window = || match self.outline.window_height.get() {
            0.0 => FIRST_WINDOW_HEIGHT,
            height => height,
        };
        let room = self.outline.room.get();
        room.unwrap_or_else(|| window() - AROUND_PANE)
    }

    /// The least and the most the section can have, so that the files keep their room. `None`
    /// in a window too low for both.
    pub(crate) fn outline_range(&self) -> Option<(f32, f32)> {
        let most = self.outline_room() - MIN_FILES_HEIGHT;
        (most >= MIN_OUTLINE_HEIGHT).then_some((MIN_OUTLINE_HEIGHT, most))
    }

    /// How high the section is while it is on screen.
    pub fn outline_height(&self) -> Option<f32> {
        if !self.outline_is_on() {
            return None;
        }
        let (least, most) = self.outline_range()?;
        let wanted = self
            .outline
            .height
            .unwrap_or_else(|| (self.outline_room() * OUTLINE_SHARE).round());
        Some(wanted.clamp(least, most))
    }

    pub(crate) fn set_outline_height(&mut self, height: Option<f32>) {
        self.outline.height = height;
    }

    /// Whether the keys of the left pane go to the Outline and not to the files above it.
    pub fn outline_has_keyboard(&self) -> bool {
        self.outline.keyboard[side_index(self.code_side())]
            && self.focused_pane() == FocusPane::Files
            && self.outline_shown()
    }

    /// Whether the keys of the left pane go to the list above the Outline.
    pub(crate) fn list_has_keyboard(&self) -> bool {
        self.focused_pane() == FocusPane::Files && !self.outline_has_keyboard()
    }

    fn set_outline_keyboard(&mut self, has: bool) {
        self.outline.keyboard[side_index(self.code_side())] = has;
    }

    /// The files get the keys of the left pane.
    pub(crate) fn leave_outline(&mut self) {
        self.set_outline_keyboard(false);
    }

    /// Whether the Outline belongs to what is on screen: a side of the Code tab and its list show and it is
    /// not put away. A window can be too low to draw it all the same.
    pub fn outline_is_on(&self) -> bool {
        !self.outline.hidden && self.tab_shows_file() && self.list_shown()
    }

    /// Shows the Outline, with the list it is below, or puts it away.
    pub fn toggle_outline(&mut self) {
        if self.outline_is_on() {
            self.hide_outline();
        } else {
            self.show_outline();
        }
    }

    /// Puts the Outline away. The files get its room, and the keyboard when it had it.
    pub fn hide_outline(&mut self) {
        let had_keyboard = self.outline_has_keyboard();
        self.outline.hidden = true;
        self.outline.keyboard = Default::default();
        self.outline.followed = None;
        self.sync_symbol_list();
        if had_keyboard {
            self.keyboard_to(FocusPane::Files);
        }
    }

    /// Brings the Outline on screen, from the Overview on the side Changed. Returns whether the window has
    /// room for it, and says so when it has not.
    fn show_outline(&mut self) -> bool {
        if self.tab() == WindowTab::Overview {
            self.show_tab(WindowTab::Changes, None);
        }
        if !self.list_shown() {
            self.toggle_file_list();
        }
        if self.outline.hidden {
            self.outline.hidden = false;
            self.sync_symbol_list();
        }
        let fits = self.outline_range().is_some();
        if !fits {
            self.status_message = Some(TOO_LOW.to_string());
        }
        fits
    }

    /// `gs`: the keyboard goes to the Outline, which comes on screen for it.
    pub fn go_to_outline(&mut self) {
        if self.show_outline() {
            self.enter_outline();
            self.pending_focus = Some(SYMBOL_LIST_KEY);
        }
    }

    // ----- What is kept of it -------------------------------------------------------------

    fn window_layout(&self) -> WindowLayout {
        WindowLayout {
            outline_shown: !self.outline.hidden,
            outline_height: self.outline.height,
            strip_expanded: self.strip.chosen,
        }
    }

    /// For a start that opens a window: the Outline and the strip are as the last window left
    /// them, and what is chosen from now on is kept for the next.
    pub fn with_window_layout(mut self) -> Self {
        // Read here, before the window opens, as the settings are.
        if let Some(file) = self.config_paths.window_layout_file() {
            let layout = WindowLayout::load(file);
            self.outline.keeper = LayoutKeeper::start(file.to_path_buf(), layout);
            self.outline.hidden = !layout.outline_shown;
            self.outline.height = layout.outline_height;
            self.strip.chosen = layout.strip_expanded;
            self.sync_symbol_list();
        }
        self
    }

    /// Has the layout written when it is another one than the file says, and not while a line is
    /// being dragged. Called by the poll of every frame.
    pub(crate) fn keep_window_layout(&mut self) {
        let layout = self.window_layout();
        if self.pane_lines.held {
            return;
        }
        if let Some(keeper) = &mut self.outline.keeper
            && keeper.kept != layout
        {
            keeper.kept = layout;
            let _ = keeper.layouts.send(layout);
        }
    }

    /// The window closes: what is still to be written is, or is given up after a moment.
    pub fn finish_window_layout(&mut self) {
        self.pane_lines.held = false;
        self.keep_window_layout();
        if let Some(LayoutKeeper {
            layouts, written, ..
        }) = self.outline.keeper.take()
        {
            drop(layouts);
            let _ = written.recv_timeout(LAST_WRITE);
        }
    }

    /// The Outline gets the keys of the left pane, with its cursor on the symbol the reader is
    /// in.
    pub(crate) fn enter_outline(&mut self) {
        self.focus = FocusPane::Files;
        self.set_outline_keyboard(true);
        if let Some(row) = self
            .cursor_line()
            .and_then(|(side, line)| self.symbols.current_row(side, line))
        {
            self.symbols.set_cursor(row);
        }
    }

    /// Finds the symbol the reader is in once the reader or the list has moved, and brings it
    /// into view when it is another one. While the Outline has the keyboard it stays where the
    /// reader has it. Called by the poll of every frame.
    pub(crate) fn follow_reader_in_outline(&mut self, tx: &mut Tx) -> bool {
        if self.outline_height().is_none() {
            return false;
        }
        let line = self.cursor_line();
        let before = self.outline.followed.as_ref();
        let same_file = before.is_some_and(|f| f.path.as_deref() == self.symbols.path());
        if same_file
            && before.is_some_and(|f| f.revision == self.symbols.revision() && f.line == line)
        {
            return false;
        }
        let row = line.and_then(|(side, line)| self.symbols.current_row(side, line));
        let now = Followed {
            path: self.symbols.path().map(str::to_string),
            revision: self.symbols.revision(),
            line,
            item: row
                .and_then(|row| self.symbols.rows().get(row))
                .map(|r| r.item),
            row,
        };
        let moved = before.is_none_or(|before| before.item != now.item || before.row != now.row);
        let another = before.is_none_or(|before| before.item != now.item);
        if !same_file || (another && !self.outline_has_keyboard()) {
            match now.item {
                Some(item) => tx.scroll_into_view_in(SYMBOL_LIST_KEY, symbol_row_key(item)),
                None if !same_file => tx.scroll_to_y(SYMBOL_SCROLL_KEY, 0.0),
                None => {}
            }
        }
        self.outline.followed = Some(now);
        moved || !same_file
    }

    // ----- What it lists ------------------------------------------------------------------

    /// Sets the search of the Outline, as typing `text` into its field does.
    pub fn set_symbol_filter(&mut self, text: &str) {
        self.symbol_filter = TextEdit::new(text);
        self.symbols.set_query(text);
    }

    /// Takes the search away. The field keeps the keyboard when it has it.
    fn clear_symbol_filter(&mut self) {
        self.symbol_filter.clear();
        self.symbols.set_query("");
    }

    /// Shows what changed in the file, or all its symbols.
    pub fn show_changed_symbols(&mut self, changed_only: bool) {
        if !self.symbols.is_changed_file() {
            self.status_message =
                Some("The review does not change this file: all its symbols show.".to_string());
            return;
        }
        self.symbols.set_changed_only(changed_only);
    }

    /// The palette's switch between what changed and all symbols, which brings the Outline on
    /// screen first.
    pub(crate) fn switch_changed_symbols(&mut self) {
        if self.outline_shown() || self.show_outline() {
            self.show_changed_symbols(!self.symbols.changed_only());
        }
    }

    // ----- Going to a symbol --------------------------------------------------------------

    /// Jumps the main pane to the symbol at `item` of the list, through the navigation that
    /// records the jump history, so `Ctrl-o` returns to where the reader was.
    pub fn activate_symbol(&mut self, item: usize, mut tx: Option<&mut Tx>) {
        let Some((side, line)) = self.symbols.items().get(item).and_then(SymbolItem::target) else {
            return;
        };
        let Some(path) = self.symbols.path().map(str::to_string) else {
            return;
        };
        self.symbols.select_item(item);
        if self.reads_commit() {
            self.go_to_line_in_commit(path, side, line, tx);
            return;
        }
        if side == DiffSide::Old && self.view() == WorkspaceView::Repo {
            // All files shows the file as it is: what was removed from it is in the changes.
            if let Some(here) = self.current_jump_location() {
                self.jump_history.push(here);
            }
            self.enter_view(WorkspaceView::Review);
            self.navigate_to_diff_target(path, line, side, false, false, tx.as_deref_mut());
            return;
        }
        self.navigate_to_target(path, line, side, true, tx);
    }

    /// [`Self::activate_symbol`] for the row under the cursor: the first match of a search
    /// unless the arrows moved it. Returns whether there was a row.
    pub fn activate_selected_symbol(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(item) = self
            .symbols
            .rows()
            .get(self.symbols.cursor())
            .map(|r| r.item)
        else {
            return false;
        };
        self.activate_symbol(item, tx);
        true
    }

    /// Moves the list cursor and keeps its row in view. Never moves the main pane.
    fn move_symbol_cursor(&mut self, delta: isize, tx: &mut Tx) {
        self.symbols.move_cursor(delta);
        self.reveal_symbol_cursor(tx);
        if let Some(item) = self.symbols.selected() {
            tx.announce(spoken(item), LiveRegion::Polite);
        }
    }

    /// A step of the cursor while the Outline has the keyboard.
    pub(crate) fn move_in_symbol_list(&mut self, step: Move, tx: &mut Tx) -> bool {
        let page = SYMBOL_PAGE_ROWS;
        match step {
            Move::Down => self.move_symbol_cursor(1, tx),
            Move::Up => self.move_symbol_cursor(-1, tx),
            Move::HalfPageDown => self.move_symbol_cursor(page / 2, tx),
            Move::HalfPageUp => self.move_symbol_cursor(-page / 2, tx),
            Move::PageDown => self.move_symbol_cursor(page, tx),
            Move::PageUp => self.move_symbol_cursor(-page, tx),
            Move::Top => self.move_symbol_cursor(isize::MIN, tx),
            Move::Bottom => self.move_symbol_cursor(isize::MAX, tx),
            Move::Activate => return self.activate_selected_symbol(Some(tx)),
            // What the symbol is in.
            Move::Left => {
                if let Some(row) = self.symbols.parent_row(self.symbols.cursor()) {
                    self.symbols.set_cursor(row);
                    self.move_symbol_cursor(0, tx);
                }
            }
            Move::Right => self.focus_pane(FocusPane::Diff, tx),
        }
        true
    }

    fn reveal_symbol_cursor(&self, tx: &mut Tx) {
        if let Some(row) = self.symbols.rows().get(self.symbols.cursor()) {
            tx.scroll_into_view_in(SYMBOL_LIST_KEY, symbol_row_key(row.item));
        }
    }
}

/// Key of the row of the symbol at `item`. It follows the symbol, not the row's position, so
/// it stays the same while a search comes and goes.
pub fn symbol_row_key(item: usize) -> String {
    format!("outline-row-{item}")
}

/// What a row is, in words.
fn spoken(item: &SymbolItem) -> String {
    let change = match item.change {
        Some(SymbolChangeKind::Added) => "added ",
        Some(SymbolChangeKind::Modified) => "changed ",
        Some(SymbolChangeKind::Removed) => "removed ",
        None => "",
    };
    let inside = item
        .container
        .as_deref()
        .map(|name| format!(" in {name}"))
        .unwrap_or_default();
    let line = item
        .target()
        .map(|(_, line)| format!(", line {line}"))
        .unwrap_or_default();
    let kind = item.kind.short_label();
    format!("{change}{kind} {}{inside}{line}", item.name)
}

/// The keys the Outline has beside those that move a cursor.
pub(crate) fn outline_key(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.outline_has_keyboard() || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    match &ev.key {
        Key::Escape if s.symbols.is_filtered() => {
            s.clear_symbol_filter();
            s.reveal_symbol_cursor(tx);
        }
        Key::Text(t) if t == "/" => tx.focus(SYMBOL_FILTER_INPUT_KEY, false),
        Key::Text(t) if t == "a" => {
            s.show_changed_symbols(!s.symbols.changed_only());
            s.reveal_symbol_cursor(tx);
        }
        _ => return false,
    }
    true
}

/// The keys the search field does not type: the arrows move through the matches and `Esc`
/// takes the search away and returns to the list. `Enter` is the field's submit.
fn filter_key(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Down => s.move_symbol_cursor(1, tx),
        Key::Up => s.move_symbol_cursor(-1, tx),
        Key::Escape => {
            s.set_symbol_filter("");
            s.reveal_symbol_cursor(tx);
            tx.focus(SYMBOL_LIST_KEY, true);
        }
        _ => return false,
    }
    true
}

// ----- The pane ---------------------------------------------------------------------------

/// The pane of the list on the left, below the switch of the sides: `header` and `list`, whichever list it is, and the
/// Outline below them.
pub(crate) fn pane_with_outline(
    s: &AppState,
    label: &'static str,
    header: El,
    list: El,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let mut files = col()
        .key(FILES_PART_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(kit.scroll_bar(list));
    // Where there is no Outline, the pane as a whole has the ring.
    let in_parts = s.outline_shown();
    if in_parts && s.list_has_keyboard() {
        files = files.child(pane_ring(theme));
    }
    let height = s.outline_height();
    let pane = col()
        .key(NAV_PANE_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_layout_tx(|st: &mut AppState, rect, tx: &mut Tx| {
            let before = st.outline_height();
            st.outline.room.set(Some(rect[3]));
            if st.outline_height() == before {
                tx.live_only();
            }
        })
        .child(files)
        .children(height.map(|_| crate::pane_line::render(s, PaneLine::Outline, theme)))
        .children(height.map(|height| render_outline(s, height, theme, kit)));
    pane_region(pane, FocusPane::Files, label, s, theme)
}

/// The section, `height` high.
fn render_outline(s: &AppState, height: f32, theme: &GuiTheme, kit: &Kit) -> El {
    let section = col()
        .key(OUTLINE_KEY)
        .role("group")
        .label("Outline")
        .w_full()
        .on_focus_within_change(|st: &mut AppState, within, tx: &mut Tx| {
            if within {
                st.set_outline_keyboard(true);
            } else if tx.focus_within(NAV_PANE_KEY) {
                // The files above have it. Where nothing has it, as while a dialog is open, it
                // is still the Outline's.
                st.leave_outline();
            }
        })
        .h(height)
        .child(heading(s, theme, kit))
        .child(search_field(s, theme, kit))
        .child(symbol_list(s, theme, kit));
    if s.outline_has_keyboard() {
        section.child(pane_ring(theme))
    } else {
        section
    }
}

fn heading(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let title = text("OUTLINE")
        .grow(1.0)
        .min_w(0.0)
        .truncate()
        .font(theme.section_heading(kit))
        .color(theme.muted)
        .a11y_hidden();
    let line = row()
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(4.0)
        .center_y()
        .child(title);
    let close = row()
        .key(OUTLINE_CLOSE_KEY)
        .role("button")
        .label("Close the outline")
        .help("Close the outline")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .hover(theme.hover)
        .on_press(|st: &mut AppState| st.hide_outline())
        .child(text("×").font(theme.ui(kit)).color(theme.muted));
    if !s.symbols.is_changed_file() {
        return line.child(close);
    }
    let choice = |key: &'static str, label: &'static str, spoken: &'static str, changed: bool| {
        let on = s.symbols.changed_only() == changed;
        row()
            .key(key)
            .role("button")
            .label(spoken)
            .checked(on)
            .help(format!("{spoken} (a)"))
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .fill(if on { theme.selected_bg } else { theme.panel })
            .on_press(move |st: &mut AppState| st.show_changed_symbols(changed))
            .child(text(label).font(theme.small(kit)).color(if on {
                theme.accent
            } else {
                theme.muted
            }))
    };
    line.child(choice(
        OUTLINE_CHANGED_KEY,
        "Changed",
        "Only symbols that changed",
        true,
    ))
    .child(choice(
        OUTLINE_ALL_KEY,
        "All",
        "All symbols of the file",
        false,
    ))
    .child(close)
}

fn search_field(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut field = TextInput::new(&s.symbol_filter)
        .label("Search the outline")
        .placeholder("Search symbols…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.symbol_filter)
        .on_change(|st: &mut AppState, tx: &mut Tx| {
            st.symbols.set_query(&st.symbol_filter.text);
            st.reveal_symbol_cursor(tx);
            let said = st.symbols.empty_message();
            if let Some(said) = said.or_else(|| st.symbols.match_count_label()) {
                tx.announce(said, LiveRegion::Polite);
            }
        })
        .on_submit(|st: &mut AppState, tx| {
            // The first match, and the keyboard goes to the list it is in.
            if st.activate_selected_symbol(Some(tx)) {
                tx.focus(SYMBOL_LIST_KEY, true);
            }
        });
    if let Some(count) = s.symbols.match_count_label() {
        field = field
            .trailing(
                text(count)
                    .key("outline-count")
                    .font(theme.mono_small(kit))
                    .color(theme.muted),
            )
            .clear_button()
            .clear_button_label("Clear the search (Esc)")
            .on_action(|st: &mut AppState, tx: &mut Tx| {
                st.clear_symbol_filter();
                tx.focus(SYMBOL_FILTER_INPUT_KEY, false);
            });
    }
    col()
        .key(SYMBOL_FILTER_INPUT_KEY)
        .w_full()
        .px(8.0)
        .pb(6.0)
        .on_key_preview(filter_key)
        .child(field.build(kit))
}

/// The list, or the sentence that stands in for it.
fn symbol_list(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let body = match s.symbols.empty_message() {
        Some(message) => nothing_listed(s, message, theme, kit),
        None => symbol_rows(s, theme, kit),
    };
    col()
        .key(SYMBOL_LIST_KEY)
        .role("listbox")
        .label("Symbols of the file")
        .focusable(true)
        // The section's ring says it has the keyboard and the cursor row is marked.
        .no_focus_ring()
        // Rune gives a press the control around it that takes keys.
        .on_key(|s: &mut AppState, ev: &KeyEvent, tx: &mut Tx| {
            !s.pending_g && outline_key(s, ev, tx)
        })
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(
            kit.scroll_bar(
                col()
                    .key(SYMBOL_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(col().w_full().px(6.0).pb(6.0).child(body)),
            ),
        )
}

fn nothing_listed(s: &AppState, message: String, theme: &GuiTheme, kit: &Kit) -> El {
    let words = text(message)
        .key("outline-empty")
        .wrap()
        .font(theme.small(kit))
        .color(theme.ink_secondary);
    let body = col()
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(8.0)
        .items_start()
        .child(words);
    if s.symbols.matches_elsewhere() == 0 {
        return body;
    }
    body.child(
        row()
            .key(OUTLINE_SHOW_ALL_KEY)
            .role("button")
            .label("Show the whole file")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(theme.bar)
            .border(1.0, theme.border)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState, tx: &mut Tx| {
                st.show_changed_symbols(false);
                tx.focus(SYMBOL_LIST_KEY, false);
            })
            .child(
                text("Show the whole file")
                    .font(theme.small(kit))
                    .color(theme.ink),
            ),
    )
}

/// The rows, built by index for the part of the list in view.
fn symbol_rows(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let estimate = theme.fonts.small.line_height + 2.0 * ROW_PADDING;
    let (theme, kit) = (theme.clone(), kit.clone());
    col()
        .key("outline-rows")
        .w_full()
        .growth(rows_land_at_once())
        .virtual_rows(
            s.symbols.rows().len(),
            estimate,
            |st: &AppState, index| match st.symbols.rows().get(index) {
                Some(row) => Cow::Owned(symbol_row_key(row.item)),
                None => Cow::Borrowed(""),
            },
            move |st: &AppState, index| symbol_row_el(st, index, &theme, &kit),
        )
        .virtual_rows_version(s.list_version(s.symbols.revision()))
        .no_scroll_anchor()
}

const ROW_PADDING: f32 = 3.0;
/// The bar at the start of the row of the symbol the reader is in.
const HERE_BAR: f32 = 3.0;

/// One row, indented under what it is in: how the symbol changed, what it is, and its name with
/// what the search found picked out.
fn symbol_row_el(s: &AppState, index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let Some((row_data, item)) = s
        .symbols
        .rows()
        .get(index)
        .and_then(|r| Some((r, s.symbols.items().get(r.item)?)))
    else {
        return el();
    };
    let at = row_data.item;
    let here = s
        .outline
        .followed
        .as_ref()
        .is_some_and(|followed| followed.row == Some(index));
    let under_cursor = s.outline_has_keyboard() && index == s.symbols.cursor();

    let matched: Vec<Span> = row_data
        .matched_ranges(&item.name)
        .into_iter()
        .map(|range| Span {
            underline: Some(theme.accent),
            ..Span::new(range.start, range.end).color(theme.accent).bold()
        })
        .collect();
    let small = theme.small(kit);
    let name = text(item.name.clone())
        .spans(matched)
        .grow(1.0)
        .min_w(0.0)
        .truncate()
        .font(if here {
            TextStyle {
                weight: 600.0,
                ..small
            }
        } else {
            small
        })
        .color(match (here, row_data.context) {
            (true, _) => theme.accent,
            // Only there for what is inside it.
            (_, true) => theme.muted,
            _ => theme.ink,
        });

    // The row's file can be another one by the time the press arrives.
    let (is, target) = (item.name.clone(), item.target());
    let mut line = row()
        .key(symbol_row_key(at))
        .role("option")
        .label(spoken(item))
        .a11y_selected(here)
        .w_full()
        .pl(8.0 + s.symbols.indent(index) as f32 * INDENT_STEP)
        .pr(8.0)
        .py(ROW_PADDING)
        .gap(6.0)
        .center_y()
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .hover(theme.hover)
        .on_press(move |st: &mut AppState, tx: &mut Tx| {
            let still = st.symbols.items().get(at);
            if still.is_some_and(|item| item.name == is && item.target() == target) {
                st.activate_symbol(at, Some(tx));
            }
        });
    if under_cursor {
        line = line.fill(theme.selected_bg).border(1.0, theme.border_focus);
    }
    if s.symbols.is_changed_file() {
        let (badge, color) = match item.change {
            Some(change @ SymbolChangeKind::Added) => (change.badge(), theme.good),
            Some(change @ SymbolChangeKind::Modified) => (change.badge(), theme.warn),
            Some(change @ SymbolChangeKind::Removed) => (change.badge(), theme.crit),
            // The names stay in line.
            None => (" ", theme.muted),
        };
        line = line.child(text(badge).font(theme.mono_small(kit)).color(color));
    }
    line = line.child(
        text(item.kind.short_label())
            .font(theme.mono_small(kit))
            .color(theme.muted),
    );
    if let Some(qualifier) = s.symbols.qualifier(index) {
        line = line.child(text(qualifier).font(theme.small(kit)).color(theme.muted));
    }
    line = line.child(name);
    if here {
        line = line.child(
            el().pin(Some(0.0), Some(3.0), None, Some(3.0))
                .w(HERE_BAR)
                .radius(HERE_BAR / 2.0)
                .fill(theme.accent),
        );
    }
    line
}
