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
//! code's right-click menu ([`with_code_menu`]).
//!
//! That menu also has Go to Definition and Peek Definition for the identifier under the
//! pointer, on a line of a file definitions are looked up from: Rune gives the byte offset of
//! the click in the code text of that line, and the worker resolves the name from it. Comment
//! on Line opens the composer as `c` does on the cursor line, and Ask AI puts the place of the
//! selected code, or of the line, into the assistant's question box, where the question is
//! still to be typed.
//!
//! With nothing selected, `⌘C` in the main pane copies the line the cursor is on.

use glintdiff_core::store::DiffSide;
use rune::{El, KeyEvent, PointerPress, PopupItem, PopupMenu, TextSelection, Tx};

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

/// Whether code of the main pane is selected.
pub(crate) fn code_is_selected(tx: &Tx) -> bool {
    tx.text_selection()
        .is_some_and(|selection| in_main_rows(selection) && !code_texts(selection).is_empty())
}

/// Whether `selection` holds code of the main pane, in the Split layout on the side it is
/// drawn on. One in a comment card is in the same rows and holds none, nor does the "word" a
/// right click selects on a blank line.
fn has_code(s: &AppState, selection: &TextSelection) -> bool {
    if !in_main_rows(selection) {
        return false;
    }
    match code_texts(selection)[..] {
        [] => false,
        // The word a right click has just selected: its side is heard only after the menu.
        [one] => !one.text().is_empty(),
        ref texts => selection_side(s)
            .is_none_or(|side| texts.iter().any(|t| side_of(t.key()) == Some(side))),
    }
}

/// The one side a copy takes lines from: in the Split layout the side the selection started
/// on, once that is known.
fn selection_side(s: &AppState) -> Option<DiffSide> {
    s.code_selection_side.filter(|_| is_split(s))
}

fn is_split(s: &AppState) -> bool {
    s.main_view_mode == MainViewMode::Diff && s.diff_rows().layout() == DiffLayoutMode::SideBySide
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
    let Some(copy) = code_copy(selection, is_split(s), selection_side(s), |side, line| {
        s.code_of_line(side, line)
    }) else {
        // Only lines of the other side, of which nothing is drawn as selected: Rune would copy
        // them all the same.
        let undrawn = !code_texts(selection).is_empty();
        if undrawn {
            s.status_message = Some("No code is selected".into());
        }
        return undrawn;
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

/// `code`, the code of a line of the main pane, with the menu a right click on it opens.
///
/// The menu is the one Rune opens on selectable text, so the click selects first what a right
/// click selects on the platform (on macOS the word under the pointer, unless the click is in
/// the selection), with the items of the code in place of Rune's: its Copy would copy the
/// selection as it is drawn.
pub fn with_code_menu(code: El, line: Option<CodeLine>) -> El {
    code.selection_menu(
        move |s: &AppState, ctx, _| {
            code_menu(s, line, ctx.selection().is_some_and(|sel| has_code(s, sel)))
        },
        move |s: &mut AppState, item, ctx, tx| code_menu_picked(s, line, item, ctx.point(), tx),
    )
}

/// What the menu of `line` offers. An item that names a key does what the key does; the item
/// of the definition also names the click, so a Control-click on macOS, which opens this menu,
/// shows the `⌘+Click` it should have been. What cannot be done here is there and disabled.
fn code_menu(s: &AppState, line: Option<CodeLine>, selected: bool) -> PopupMenu {
    // The rows can have been replaced since the line was drawn, or be about to be: the pane
    // shows the file that was left until the selected one is loaded.
    let line =
        line.filter(|line| line.rows_stamp == s.main_rows_stamp() && s.shown_file_is_current());
    let has_name = line.is_some_and(|line| {
        s.code_of_line(line.side, line.line)
            .is_some_and(|code| code.contains(|c: char| c.is_alphabetic() || c == '_'))
    });
    let navigable = has_name && has_definitions(s);
    let ask = if selected {
        "Ask AI About Selection"
    } else {
        "Ask AI About Line"
    };
    PopupMenu::new()
        .item(PopupItem::new(GO_TO_DEFINITION_ITEM, go_to_definition_title()).enabled(navigable))
        .item(PopupItem::new(PEEK_DEFINITION_ITEM, "Peek Definition (K)").enabled(navigable))
        .separator()
        .item(
            PopupItem::new(COMMENT_ITEM, "Comment on Line (c)")
                .enabled(line.is_some() && takes_comments(s)),
        )
        .item(PopupItem::new(ASK_ITEM, ask).enabled(line.is_some()))
        .separator()
        .item(PopupItem::new(COPY_ITEM, "Copy").enabled(selected))
}

/// Does what was picked from the menu of `line`, which was opened at `at`.
fn code_menu_picked(
    s: &mut AppState,
    line: Option<CodeLine>,
    item: &str,
    at: PointerPress,
    tx: &mut Tx,
) {
    if item == COPY_ITEM {
        copy_selection(s, tx);
        return;
    }
    let Some(line) = line else {
        return;
    };
    match item {
        GO_TO_DEFINITION_ITEM | PEEK_DEFINITION_ITEM => {
            let peek_only = item == PEEK_DEFINITION_ITEM;
            tx.text_offset_at(code_text_path(s, line), at.x, at.y, {
                move |s: &mut AppState, offset, tx| {
                    let col = offset.and_then(|offset| column_at_click(s, line, offset));
                    if put_cursor_on(s, line, col, tx) {
                        s.trigger_code_nav(line.line, col, line.side, peek_only, Some(tx));
                    }
                }
            });
        }
        COMMENT_ITEM => {
            if put_cursor_on(s, line, None, tx) {
                s.open_composer_at_cursor(tx);
            }
        }
        ASK_ITEM => ask_about_code(s, line, tx),
        _ => {}
    }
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

/// The Go to Definition item names both ways to it: the key that navigates from the cursor
/// line, and the click on an identifier that does the same without moving the cursor first.
fn go_to_definition_title() -> String {
    format!("Go to Definition (gd, {})", crate::syntax::NAV_CLICK)
}

/// Whether definitions are looked up from the file in the pane: any source file in Repo View,
/// in Review View a file the review changes.
fn has_definitions(s: &AppState) -> bool {
    let shown = if s.view() == crate::WorkspaceView::Repo {
        s.source_view.as_ref().map(|view| view.path.as_str())
    } else {
        s.focused.as_ref().map(|f| f.stat.path.as_str())
    };
    shown.is_some() && shown == s.selected_path.as_deref()
}

/// Whether a new comment can be written on a line of the file in the pane.
fn takes_comments(s: &AppState) -> bool {
    s.view() == crate::WorkspaceView::Review
        && s.new_comment_refusal(s.selected_path.as_deref()).is_none()
}

/// Makes `line` the reading position and gives the main pane the keyboard, as a click on the
/// line does, before something picked from its menu is done there. False, with the reason in
/// the status bar, when the rows were replaced while the menu was open, or another file or
/// another version of this one is on its way.
fn put_cursor_on(s: &mut AppState, line: CodeLine, col: Option<usize>, tx: &mut Tx) -> bool {
    if !s.main_rows_are(line.rows_stamp) || !s.acts_on_shown_file() {
        return false;
    }
    s.active_diff_cursor = Some((line.side, line.line, col));
    s.focus_pane(glintdiff_core::focus::FocusPane::Diff, tx);
    true
}

/// Opens the assistant's question box with the place of the selected code in it, or of `line`
/// when no code is selected. Nothing is sent: the question is still to be typed.
fn ask_about_code(s: &mut AppState, line: CodeLine, tx: &mut Tx) {
    let picked = tx
        .text_selection()
        .filter(|selection| has_code(s, selection))
        .and_then(|selection| picked_code(selection, is_split(s), selection_side(s)));
    if !put_cursor_on(s, line, None, tx) {
        return;
    }
    let mut picked = picked.unwrap_or(PickedCode {
        side: line.side,
        lines: (line.line, line.line),
        part: None,
    });
    let place = match s.place_beside_older_version() {
        // The assistant reads the file as it is now: the question names that one, and its line
        // where the code is one line of which that is known.
        Some((Some(path), now)) => match now.filter(|_| picked.lines.0 == picked.lines.1) {
            Some(now) => {
                picked.lines = (now, now);
                Some((path, true))
            }
            None => Some((path, false)),
        },
        Some((None, _)) => None,
        None => s.selected_path.clone().map(|path| (path, true)),
    };
    let Some((path, line_known)) = place else {
        s.status_message = Some(
            "The assistant reads the review, which does not have this file any more.".to_string(),
        );
        return;
    };
    let place = if line_known {
        glintdiff_core::comment_location::lines_label(
            &path,
            picked.side,
            picked.lines.0,
            picked.lines.1,
        )
    } else {
        path
    };
    s.assistant_input = rune::TextEdit::new(glintdiff_core::assistant::chat::question_about(
        &s.assistant_input.text,
        &place,
        picked.part.as_deref(),
    ));
    s.open_assistant();
}

/// Where a selection of code is: the first and last of its lines on one side, and what is
/// selected when it is a part of one line.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PickedCode {
    side: DiffSide,
    lines: (u32, u32),
    part: Option<String>,
}

/// The place of the code `selection` covers. In the Split layout that is on `side`, else on
/// the side it started on; the Unified layout mixes both, and the new side is taken when the
/// selection has a line of it.
fn picked_code(
    selection: &TextSelection,
    split: bool,
    side: Option<DiffSide>,
) -> Option<PickedCode> {
    let texts: Vec<_> = code_texts(selection)
        .into_iter()
        .filter_map(|text| Some((line_of_path(text.path())?, text)))
        .collect();
    let side = if split {
        side.or_else(|| anchor_side(selection))?
    } else if texts.iter().any(|((side, _), _)| *side == DiffSide::New) {
        DiffSide::New
    } else {
        DiffSide::Old
    };
    let on_side = || texts.iter().filter(|((on, _), _)| *on == side);
    let lines = on_side().map(|((_, line), _)| *line);
    let lines = (lines.clone().min()?, lines.max()?);
    // In the Unified layout a line of the other side is part of what is selected.
    let count = if split {
        on_side().count()
    } else {
        texts.len()
    };
    let part = on_side()
        .next()
        .filter(|(_, text)| count == 1 && !text.is_whole())
        .map(|(_, text)| text.text().to_string());
    Some(PickedCode { side, lines, part })
}

/// Not Rune's own `copy`, which it would answer itself with the selection as it is drawn.
const COPY_ITEM: &str = "copy-code";
const COMMENT_ITEM: &str = "comment-on-line";
const ASK_ITEM: &str = "ask-assistant";
const GO_TO_DEFINITION_ITEM: &str = "go-to-definition";
const PEEK_DEFINITION_ITEM: &str = "peek-definition";

/// Where a selection in the rows of the main pane starts: the key of the row, the path of the
/// text in it and the byte in that text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionStart {
    row: String,
    text: String,
    offset: usize,
}

impl AppState {
    /// Clears a selection of the rows of the main pane after another file or view replaced
    /// them (`main_file_changed`): Rune would otherwise keep it on the rows of the new file
    /// that have the same place in the list. A selection elsewhere stays. True when it cleared.
    pub fn clear_left_selection(&mut self, tx: &mut Tx) -> bool {
        if !std::mem::take(&mut self.pending_selection_clear) {
            return false;
        }
        self.forget_code_selection();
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

    /// Hears the selection of code in the rows of the main pane change: the side it started on
    /// is kept while it lasts, which is as long as it starts at the same place. A drag started
    /// on the side its press went down on (`press_side`), also when nothing of the line under it
    /// is selected; a selection within one line (the word a right click selects) is on the side
    /// of that line; a longer one that a key made (`⌘A`) takes the side of the cursor's line.
    /// Text of a comment card is on no side. True when the side changed.
    ///
    /// The place is read from the ends of the selection, not from its texts: Rune may report it
    /// without them, and a line it starts at the very edge of has nothing selected.
    pub fn code_selection_changed(&mut self, change: &rune::SelectionChange) -> bool {
        let was = self.code_selection_side;
        let Some(range) = change.virtual_document_selection() else {
            self.forget_code_selection();
            return was.is_some();
        };
        let anchor = range.anchor();
        let start = SelectionStart {
            row: anchor.row_key().to_string(),
            text: anchor.child_path().to_string(),
            offset: anchor.byte_offset(),
        };
        if self.code_selection_start.as_ref() == Some(&start) {
            return false;
        }
        let on = side_of(start.text.rsplit('/').next());
        self.code_selection_start = Some(start);
        let focus = range.focus();
        let within_one_text =
            focus.row_key() == anchor.row_key() && focus.child_path() == anchor.child_path();
        self.code_selection_side = on.map(|on| {
            let made_by = if change.dragging() {
                self.press_side
            } else if within_one_text {
                None
            } else {
                self.cursor_line().map(|(side, _)| side)
            };
            made_by.unwrap_or(on)
        });
        self.code_selection_side != was
    }

    fn forget_code_selection(&mut self) {
        self.code_selection_side = None;
        self.code_selection_start = None;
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
