//! Selecting and copying the code of the main pane, and the menu of a right click on it.
//!
//! The code of each line in the diff and in the Source view is selectable text, and the list of
//! rows is one selection: a drag runs from line to line, also past the rows in view, and `⌘C`
//! (`Ctrl+C`) copies the code it covers. Nothing else of a row is selectable (line numbers, the
//! `+` / `-` signs, hunk headers, the rows that expand context), and the note in place of the
//! rest of a line too long to draw is never copied, so a copy is code only. A comment in the
//! rows is a selection of its own and is skipped.
//!
//! In the Split layout a row holds a line of each side; a copy takes the lines of the side the
//! selection started on. What a copy holds is worked out from the selection when it is copied,
//! never in a frame ([`code_copy`]), the same way for the window's key and for the Copy of the
//! code's right-click menu ([`code_menu`]).
//!
//! A right click on a line of a file the review changes also offers Go to Definition and Peek
//! Definition ([`code_menu`]) for the identifier under the pointer: Rune gives the click's byte
//! offset in the code text of that line before the view is committed, and the worker resolves
//! the name from it. The identifiers of the file are read when the menu opens, as they are
//! while the navigation modifier is held.
//!
//! With nothing selected, `⌘C` in the main pane copies the line the cursor is on.

use glintdiff_core::store::DiffSide;
use rune::{KeyEvent, PointerPress, PopupItem, PopupMenu, TextSelection, Tx};

use crate::rows::DiffRow;
use crate::{AppState, DiffLayoutMode, MainViewMode};

/// Key of the code text of a line of the old side.
pub const CODE_OLD_KEY: &str = "code-old";
/// Key of the code text of a line of the new side, and of a line of the Source view.
pub const CODE_NEW_KEY: &str = "code-new";

/// The key of the code text of a line on `side`.
pub const fn code_key(side: DiffSide) -> &'static str {
    match side {
        DiffSide::Old => CODE_OLD_KEY,
        DiffSide::New => CODE_NEW_KEY,
    }
}

fn side_of(key: Option<&str>) -> Option<DiffSide> {
    match key {
        Some(CODE_OLD_KEY) => Some(DiffSide::Old),
        Some(CODE_NEW_KEY) => Some(DiffSide::New),
        _ => None,
    }
}

/// The lines of code a selection holds: those with some of it selected, and an empty line
/// between its ends, which has nothing to select but is still one of its lines.
fn code_texts(selection: &TextSelection) -> Vec<&rune::SelectedText> {
    selection
        .texts()
        .iter()
        .filter(|t| side_of(t.key()).is_some() && (t.is_selected() || t.is_whole()))
        .collect()
}

/// The side of the line a selection of code started on.
fn anchor_side(selection: &TextSelection) -> Option<DiffSide> {
    let texts = code_texts(selection);
    let anchor = if selection.backward() {
        texts.last()
    } else {
        texts.first()
    }?;
    side_of(anchor.key())
}

/// What copying a selection of code puts on the clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeCopy {
    pub text: String,
    /// How many lines it holds, whole or in part.
    pub lines: usize,
    /// Rune stopped collecting the selection at its cap: only its first lines are in `text`.
    pub truncated: bool,
}

impl CodeCopy {
    /// The status line after the copy. A copy that does not hold all of the selection says so.
    pub fn message(&self) -> String {
        let lines = plural(self.lines, "line");
        if self.truncated {
            format!("Copied the first {lines}: the selection is longer than can be copied at once")
        } else {
            format!("Copied {lines}")
        }
    }
}

/// The code a selection in the rows of the main pane covers, one line of code per line of
/// text. In the Split layout (`split`) only the lines of one side are taken: `side`, else the
/// side the selection started on.
///
/// `line` gives the whole code of a line, for a line too long to draw whole: a selection that
/// runs to the end of what is drawn of it takes the rest of the line too. Without it (`|_, _|
/// None`) what is drawn is copied. `None` when the selection holds no code.
pub fn code_copy<'a>(
    selection: &TextSelection,
    split: bool,
    side: Option<DiffSide>,
    line: impl Fn(DiffSide, u32) -> Option<&'a str>,
) -> Option<CodeCopy> {
    let texts = code_texts(selection);
    let side = side.or_else(|| anchor_side(selection))?;
    let lines: Vec<String> = texts
        .iter()
        .filter(|t| !split || side_of(t.key()) == Some(side))
        .map(|t| whole_line_rest(t, &line).unwrap_or_else(|| t.text().to_string()))
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(CodeCopy {
        text: lines.join("\n"),
        lines: lines.len(),
        truncated: selection.truncated(),
    })
}

/// The selected part of a line that is drawn cut, when the selection runs to where it is cut:
/// from where the selection starts to the end of the line.
fn whole_line_rest<'a>(
    text: &rune::SelectedText,
    line: &impl Fn(DiffSide, u32) -> Option<&'a str>,
) -> Option<String> {
    // Only a line longer than the limit can have been cut.
    if text.len() <= glintdiff_core::MAX_LINE_DISPLAY_CHARS {
        return None;
    }
    let (side, number) = line_of_path(text.path())?;
    let whole = line(side, number)?;
    let cut = glintdiff_core::diff::cut_long_line(whole)?;
    let range = text.range();
    // A selection that starts in the note starts where the line is cut.
    let start = range.start.min(cut.shown_bytes);
    (range.end >= cut.shown_bytes).then(|| whole.get(start..).map(str::to_string))?
}

/// The side and number of the line whose code is the text at `path`, from the key of its line
/// element (`diff_line_element_key`, `source_line_element_key`).
fn line_of_path(path: &str) -> Option<(DiffSide, u32)> {
    path.split('/').rev().find_map(|segment| {
        if let Some(number) = segment.strip_prefix("source-line-") {
            return Some((DiffSide::New, number.parse().ok()?));
        }
        let rest = segment.strip_prefix("diff-line-")?;
        let mut parts = rest.splitn(3, '-').skip(1);
        let side = match parts.next()? {
            "old" => DiffSide::Old,
            "new" => DiffSide::New,
            _ => return None,
        };
        Some((side, parts.next()?.parse().ok()?))
    })
}

/// Whether `selection` is in the rows of the main pane.
fn in_main_rows(selection: &TextSelection) -> bool {
    selection.texts().iter().any(|t| {
        t.path()
            .contains(&format!("/{}/", crate::views::DIFF_ROWS_KEY))
            || t.path()
                .contains(&format!("/{}/", crate::views::SOURCE_ROWS_KEY))
    })
}

/// `⌘C` / `Ctrl+C` as the window gives it to [`crate::handle_key`]. A selection of code in the
/// main pane is copied as code; any other selection is left to Rune, which copies it as it is
/// drawn. With nothing selected, the line the cursor is on is copied while the main pane has
/// the keyboard. True when the key was used.
pub fn copy_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    let m = e.mods;
    if m.shift || m.alt {
        return false;
    }
    if tx.text_selection().is_some() {
        return copy_selection(s, tx);
    }
    if s.focused_pane() != glintdiff_core::focus::FocusPane::Diff || s.preview.active {
        return false;
    }
    let Some((side, line)) = s.cursor_line() else {
        return false;
    };
    let Some(code) = s.code_of_line(side, line) else {
        return false;
    };
    tx.copy(code.to_string());
    s.status_message = Some(format!("Copied line {line}"));
    true
}

/// Copies the selection as code, with what it holds in the status line, when it is in the
/// rows of the main pane. True when it did.
fn copy_selection(s: &mut AppState, tx: &mut Tx) -> bool {
    let Some(selection) = tx.text_selection() else {
        return false;
    };
    if !in_main_rows(selection) {
        return false;
    }
    let split = s.main_view_mode == MainViewMode::Diff
        && s.diff_rows().layout() == DiffLayoutMode::SideBySide;
    let side = split.then_some(s.code_selection_side).flatten();
    let Some(copy) = code_copy(selection, split, side, |side, line| {
        s.code_of_line(side, line)
    }) else {
        return false;
    };
    s.status_message = Some(copy.message());
    tx.copy(copy.text);
    true
}

/// A line of code in the rows of the main pane, for the menu of a right click: where it is,
/// and the rows it was drawn for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeLine {
    pub side: DiffSide,
    pub line: u32,
    /// [`AppState::main_rows_stamp`] of the rows the line was drawn for.
    pub rows_stamp: u64,
}

/// A right click on the code of the main pane: a menu whose Copy copies as `⌘C` does, in
/// place of Rune's own, which would copy the selection as it is drawn. A line of a file the
/// review changes offers Go to Definition and Peek Definition too, with the keys that do the
/// same, so a Control-click on macOS shows the `⌘+Click` shortcut it should have used.
///
/// The menu resolves the identifier under the pointer: Rune gives the byte offset of the
/// click in the code text of the line, before the view is committed, and the menu opens with
/// it.
pub fn code_menu(s: &mut AppState, line: Option<CodeLine>, at: PointerPress, tx: &mut Tx) {
    // Read before the offset is asked for: Rune answers that after this handler, when the
    // press has already ended the selection it was made on.
    let selected = tx.text_selection().is_some_and(in_main_rows);
    let Some(line) = line else {
        open_code_menu(s, None, None, selected, at, tx);
        return;
    };
    let key = code_text_path(s, line);
    tx.text_offset_at(key, at.x, at.y, move |s: &mut AppState, offset, tx| {
        let col = offset.and_then(|offset| column_at_click(s, line, offset));
        open_code_menu(s, Some(line), col, selected, at, tx);
    });
}

/// The key path of the code text of `line` in the rows the main pane shows: the row's key and
/// the code's, so a right click reads the offset in that line and no other.
fn code_text_path(s: &AppState, line: CodeLine) -> String {
    let row = match s.main_view_mode {
        MainViewMode::Source => crate::source_line_element_key(line.line),
        MainViewMode::Diff => {
            crate::diff_line_element_key(s.diff_rows().layout(), line.side, line.line)
        }
    };
    format!("{row}/{}", code_key(line.side))
}

/// The byte column the click landed on within `line`. A click past what the line draws (the
/// note of a cut line, or the space of a blank one) is put at the end of the drawn text, so
/// the identifier that ends nearest it is taken, as `gd` does from a cursor without a column;
/// otherwise the column resolves the identifier under the pointer through
/// [`glintdiff_core::ast::extract_identifier_at`].
fn column_at_click(s: &AppState, line: CodeLine, offset: usize) -> Option<usize> {
    let whole = s.code_of_line(line.side, line.line)?;
    let shown =
        glintdiff_core::diff::cut_long_line(whole).map_or(whole.len(), |cut| cut.shown_bytes);
    Some(offset.min(shown))
}

/// Opens the code's menu at `(x, y)` with the navigation items enabled when `line` can start
/// code navigation and `col` is the byte column the click landed on.
fn open_code_menu(
    s: &mut AppState,
    line: Option<CodeLine>,
    col: Option<usize>,
    selected: bool,
    at: PointerPress,
    tx: &mut Tx,
) {
    let navigable = line.is_some_and(|line| prepare_code_nav(s, line, false));
    let menu = PopupMenu::new()
        .item(PopupItem::new(GO_TO_DEFINITION_ITEM, go_to_definition_title()).enabled(navigable))
        .item(PopupItem::new(PEEK_DEFINITION_ITEM, "Peek Definition (K)").enabled(navigable))
        .separator()
        .item(PopupItem::new(COPY_ITEM, "Copy").enabled(selected));
    tx.popup_menu(menu, at, move |s: &mut AppState, picked, tx| match picked {
        Some(COPY_ITEM) => {
            copy_selection(s, tx);
        }
        Some(GO_TO_DEFINITION_ITEM) => navigate_from_menu(s, line, col, false, tx),
        Some(PEEK_DEFINITION_ITEM) => navigate_from_menu(s, line, col, true, tx),
        _ => {}
    });
}

/// The Go to Definition item names both ways to it: the key that navigates from the cursor
/// line, and the click on an identifier that does the same without moving the cursor first.
fn go_to_definition_title() -> String {
    format!("Go to Definition (gd, {})", crate::syntax::NAV_CLICK)
}

/// Reads the identifiers of the file in the pane when code navigation could use them, and
/// says whether it can start from `line` now: the pane shows a file the review changes (a file
/// outside the change set has no identifiers of its own; its Source view draws none), its row
/// is still the one drawn, and there is an identifier on the line. `warn` says whether a row
/// that has been replaced since it was drawn is reported in the status line (an action does,
/// opening the menu does not).
fn prepare_code_nav(s: &mut AppState, line: CodeLine, warn: bool) -> bool {
    let in_repo = s.view() == crate::WorkspaceView::Repo;
    if in_repo {
        if s.source_view.as_ref().map(|view| view.path.as_str()) != s.selected_path.as_deref() {
            return false;
        }
    } else if s.focused.as_ref().map(|f| f.stat.path.as_str()) != s.selected_path.as_deref() {
        return false;
    }
    let current = if warn {
        s.main_rows_are(line.rows_stamp)
    } else {
        s.main_rows_stamp() == line.rows_stamp
    };
    if !current {
        return false;
    }
    // The identifiers are read the first time they are needed, as holding the navigation
    // modifier does; they are not kept for every frame the rows are drawn.
    if in_repo {
        if s.source_identifiers.is_empty()
            && let Some(source) = &s.source_view
            && !source.blob.is_binary
            && !source.blob.truncated
        {
            s.source_identifiers =
                glintdiff_core::ast::extract_line_identifiers(&source.path, &source.blob.text);
        }
    } else {
        s.ensure_focused_identifiers();
    }
    let identifiers = if in_repo {
        &s.source_identifiers
    } else {
        match (s.main_view_mode, line.side) {
            (MainViewMode::Diff, DiffSide::Old) => &s.old_identifiers,
            _ => &s.new_identifiers,
        }
    };
    identifiers
        .get(line.line.saturating_sub(1) as usize)
        .is_some_and(|on_line| !on_line.is_empty())
}

/// Runs Go to Definition or Peek Definition picked from the code's menu, from `line` and the
/// clicked column, unless the rows or the file in the pane changed while the menu was open.
fn navigate_from_menu(
    s: &mut AppState,
    line: Option<CodeLine>,
    col: Option<usize>,
    peek_only: bool,
    tx: &mut Tx,
) {
    let Some(line) = line else {
        return;
    };
    if !prepare_code_nav(s, line, true) {
        return;
    }
    // The line becomes the reading position, as the click that opened the menu would have
    // made it, and the keyboard follows the jump into the pane it starts from.
    s.active_diff_cursor = Some((line.side, line.line, col));
    s.focus_pane(glintdiff_core::focus::FocusPane::Diff, tx);
    s.trigger_code_nav(line.line, col, line.side, peek_only, Some(tx));
}

const COPY_ITEM: &str = "copy";
const GO_TO_DEFINITION_ITEM: &str = "go-to-definition";
const PEEK_DEFINITION_ITEM: &str = "peek-definition";

impl AppState {
    /// Clears a selection of the rows of the main pane after another file or view replaced
    /// them (`main_file_changed`): Rune would otherwise keep it on the rows of the new file
    /// that have the same place in the list. A selection elsewhere stays. True when it cleared.
    pub fn clear_left_selection(&mut self, tx: &mut Tx) -> bool {
        if !std::mem::take(&mut self.pending_selection_clear) {
            return false;
        }
        self.code_selection_side = None;
        // A selection whose rows are not built at the moment is not reported: only one that
        // is known to be elsewhere is kept.
        if tx
            .text_selection()
            .is_some_and(|selection| !in_main_rows(selection))
        {
            return false;
        }
        tx.clear_text_selection();
        true
    }

    /// Hears the selection of code in the rows of the main pane change: the side it started
    /// on is kept while it lasts. A drag started on the side its press went down on
    /// (`press_side`), also when nothing of the line under it is selected; a selection a key
    /// made (`⌘A`) takes the side of the cursor's line. True when the side changed.
    pub fn code_selection_changed(&mut self, change: &rune::SelectionChange) -> bool {
        let was = self.code_selection_side;
        match change.selection() {
            None => self.code_selection_side = None,
            Some(selection) if change.started() || was.is_none() => {
                let made_by = if change.dragging() {
                    self.press_side
                } else {
                    self.cursor_line().map(|(side, _)| side)
                };
                self.code_selection_side = made_by.or_else(|| anchor_side(selection));
            }
            Some(_) => {}
        }
        self.code_selection_side != was
    }

    /// The code of line `line` on `side` as the main pane shows it, whole also when it is too
    /// long to draw whole.
    pub fn code_of_line(&self, side: DiffSide, line: u32) -> Option<&str> {
        match self.main_view_mode {
            MainViewMode::Source => {
                let sv = self.source_view.as_ref()?;
                if side != DiffSide::New {
                    return None;
                }
                self.source_lines()
                    .line(&sv.blob.text, line.checked_sub(1)? as usize)
            }
            MainViewMode::Diff => {
                let focused = self.focused.as_ref()?;
                let rows = self.diff_rows();
                let Some(DiffRow::Line { hunk, line: at }) =
                    rows.get(rows.row_of_line(side, line)?)
                else {
                    return None;
                };
                let hunk = focused.diff.hunks.get(hunk)?;
                let shown = match rows.layout() {
                    DiffLayoutMode::Unified => hunk.lines.get(at),
                    DiffLayoutMode::SideBySide => {
                        let pair = hunk.side_by_side.get(at)?;
                        match side {
                            DiffSide::Old => pair.left.as_ref(),
                            DiffSide::New => pair.right.as_ref(),
                        }
                    }
                }?;
                let number = match side {
                    DiffSide::Old => shown.old_line,
                    DiffSide::New => shown.new_line,
                };
                (number == Some(line)).then_some(shown.content.as_str())
            }
        }
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}
