//! The AST Symbols tab: a filter field pinned above the symbols of the focused file. The rows,
//! the filter and the cursor are `glintdiff_core::symbol_list::SymbolList`, shared with the
//! TUI; this module feeds it and draws it.
//!
//! The list is a control that owns its keyboard: a click in it or `Tab` gives it the focus,
//! and then `j` / `k`, the arrows, `Enter`, `Space`, `/` and `Esc` are its keys. The rows are
//! built by index for the part of the list in view (`El::virtual_rows`), from the list's
//! visible rows, so a long outline costs what is on screen.

use std::borrow::Cow;

use glintdiff_core::ast::SymbolChangeKind;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::symbol_list::{SymbolItem, SymbolSource};
use rune::{
    Cursor, El, GrowthSpec, Key, KeyEvent, ScrollSpec, Span, TextEdit, TextStyle, Tx, col, el, row,
    text,
};
use rune_kit::{Kit, TextInput};

use crate::focus_ui::Move;
use crate::theme::GuiTheme;
use crate::views::symbol_row;
use crate::{AppState, MainViewMode};

/// The filter field. `Tx::focus` with this key puts the caret in it.
pub const SYMBOL_FILTER_INPUT_KEY: &str = "ast-symbol-filter";
/// The list, which takes the keyboard focus as a whole.
pub const SYMBOL_LIST_KEY: &str = "ast-symbol-list";
/// The scroll viewport of the list (the key the inspector's other tabs scroll under too).
const SYMBOL_SCROLL_KEY: &str = "inspector-scroll";
/// Height a row is assumed to have until it has been laid out.
const SYMBOL_ROW_HEIGHT: f32 = 32.0;
/// Rows the page keys move the list cursor by.
const SYMBOL_PAGE_ROWS: isize = 10;

impl AppState {
    /// Hands the symbols of the file in the main pane to the list. Called whenever a file was
    /// loaded or closed: another file clears the filter, the same file keeps it.
    pub(crate) fn sync_symbol_list(&mut self) {
        self.sync_file_symbols();
        match self.main_view_mode {
            MainViewMode::Source => match &self.source_view {
                Some(source) => self.symbols.show_outline(&source.path, &source.symbols),
                None => self.symbols.clear(),
            },
            MainViewMode::Diff => match &self.focused {
                Some(focused) => self
                    .symbols
                    .show_changed(&focused.stat.path, &focused.changed_symbols),
                None => self.symbols.clear(),
            },
        }
        if self.symbol_filter.text != self.symbols.query() {
            self.symbol_filter = TextEdit::new(self.symbols.query());
        }
    }

    /// Sets the filter of the AST Symbols tab, as typing `text` into its field does.
    pub fn set_symbol_filter(&mut self, text: &str) {
        self.symbol_filter = TextEdit::new(text);
        self.symbols.set_query(text);
    }

    /// Jumps the main pane to the symbol at `item` of the list, through the navigation that
    /// records the jump history, so `Ctrl-o` returns to where the reader was.
    pub fn activate_symbol(&mut self, item: usize, tx: Option<&mut Tx>) {
        let Some((side, line)) = self.symbols.items().get(item).and_then(SymbolItem::target) else {
            return;
        };
        let Some(path) = self.symbols.path().map(str::to_string) else {
            return;
        };
        self.symbols.select_item(item);
        self.navigate_to_target(path, line, side, true, tx);
    }

    /// [`Self::activate_symbol`] for the row under the cursor: the first match of a filter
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
    }

    /// A step of the list cursor from the window's keys, which get them while the side panel
    /// has the keyboard and the list itself is not focused. Returns whether the list took it.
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
            Move::Left | Move::Right => return false,
        }
        true
    }

    fn reveal_symbol_cursor(&self, tx: &mut Tx) {
        if let Some(row) = self.symbols.rows().get(self.symbols.cursor()) {
            tx.scroll_into_view_in(
                SYMBOL_LIST_KEY,
                symbol_row_key(self.symbols.source(), row.item),
            );
        }
    }
}

/// Key of the row of the symbol at `item`. It follows the symbol, not the row's position, so
/// it stays the same while a filter comes and goes.
pub fn symbol_row_key(source: SymbolSource, item: usize) -> String {
    match source {
        SymbolSource::Outline => format!("src-ast-sym-{item}"),
        SymbolSource::Changed | SymbolSource::None => format!("ast-sym-{item}"),
    }
}

/// The keys of the list while it has the focus. Anything else goes on to the window's keys.
fn list_key(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    match &ev.key {
        Key::Down => s.move_symbol_cursor(1, tx),
        Key::Up => s.move_symbol_cursor(-1, tx),
        Key::Enter => {
            s.activate_selected_symbol(Some(tx));
        }
        Key::Escape if s.symbols.is_filtered() => {
            s.set_symbol_filter("");
            s.reveal_symbol_cursor(tx);
        }
        // Without a filter to clear, Esc hands the keyboard back to the window.
        Key::Escape => tx.blur(),
        Key::Text(t) => match t.as_str() {
            "j" => s.move_symbol_cursor(1, tx),
            "k" => s.move_symbol_cursor(-1, tx),
            " " => {
                s.activate_selected_symbol(Some(tx));
            }
            "/" => tx.focus(SYMBOL_FILTER_INPUT_KEY, false),
            _ => return false,
        },
        _ => return false,
    }
    true
}

/// The keys the filter field does not type: the arrows move through the matches and `Esc`
/// clears the filter and returns to the list. `Enter` is the field's submit.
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

/// The AST Symbols tab: filter field, then the list or the sentence that stands in for it.
pub fn render_symbols_tab(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let input = TextInput::new(&s.symbol_filter)
        .label("Filter symbols")
        .placeholder("Filter symbols (/)")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.symbol_filter)
        .on_change(|st: &mut AppState, tx| {
            st.symbols.set_query(&st.symbol_filter.text);
            st.reveal_symbol_cursor(tx);
        })
        .on_submit(|st: &mut AppState, tx| {
            // The first match, and the keyboard goes to the list it is in.
            if st.activate_selected_symbol(Some(tx)) {
                tx.focus(SYMBOL_LIST_KEY, true);
            }
        })
        .build(kit)
        .key(SYMBOL_FILTER_INPUT_KEY);

    let mut filter_row = row()
        .key("ast-symbol-filter-row")
        .w_full()
        .px(8.0)
        .pt(8.0)
        .gap(6.0)
        .center_y()
        .on_key_preview(filter_key)
        .child(col().grow(1.0).min_w(0.0).child(input));
    if let Some(count) = s.symbols.match_count_label() {
        filter_row = filter_row
            .child(
                text(count)
                    .key("ast-symbol-count")
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
            .child(
                row()
                    .key("ast-symbol-filter-clear")
                    .px(6.0)
                    .py(4.0)
                    .radius(5.0)
                    .cursor(Cursor::Pointer)
                    .fill(theme.bg)
                    .border(1.0, theme.border_subtle)
                    .on_press(|st: &mut AppState| st.set_symbol_filter(""))
                    .child(text("×").font(theme.small(kit)).color(theme.muted)),
            );
    }

    let body = match s.symbols.empty_message() {
        Some(message) => col().w_full().padding(8.0).child(
            text(message)
                .key("ast-symbols-empty")
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        ),
        None => col()
            .w_full()
            .padding(8.0)
            .child(symbol_rows(s, theme, kit)),
    };

    let list = col()
        .key(SYMBOL_LIST_KEY)
        .role("listbox")
        .label("AST symbols")
        .focusable(true)
        // The side panel's ring says it has the keyboard and the cursor row is outlined;
        // the system's own ring would be a third mark, cut off by the panel's edge.
        .no_focus_ring()
        .on_key(list_key)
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
                    .child(body),
            ),
        );

    col()
        .key("ast-symbols")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_focus_within_change(|st: &mut AppState, within, _tx: &mut Tx| {
            st.symbol_list_focused = within;
        })
        .child(filter_row)
        .child(list)
}

/// The rows, built by index for the part of the list in view.
fn symbol_rows(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    // The symbol the reader is in is found once per frame, not once per row.
    let current = s
        .active_diff_cursor
        .and_then(|(side, line, _)| s.symbols.current_row(side, line));
    let theme = theme.clone();
    let kit = kit.clone();
    col()
        .key("ast-symbol-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.symbols.rows().len(),
            SYMBOL_ROW_HEIGHT,
            |st: &AppState, index| match st.symbols.rows().get(index) {
                Some(row) => Cow::Owned(symbol_row_key(st.symbols.source(), row.item)),
                None => Cow::Borrowed(""),
            },
            move |st: &AppState, index| {
                symbol_row_el(st, index, current == Some(index), &theme, &kit)
            },
        )
        .virtual_rows_version(s.list_version(s.symbols.revision()))
}

/// Points a row is indented by per symbol around it.
const INDENT_STEP: f32 = 12.0;

/// One row: a mark when the reader is in this symbol, the indentation of a member, the change
/// badge in Diff view, the kind, the container in a filtered list, the name with the chars the
/// filter matched picked out, and the line.
fn symbol_row_el(s: &AppState, index: usize, current: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let Some((row_data, item)) = s
        .symbols
        .rows()
        .get(index)
        .and_then(|r| Some((r, s.symbols.items().get(r.item)?)))
    else {
        return el();
    };
    let item_index = row_data.item;
    // The cursor row shows while the keyboard is in the tab; the reader's symbol always.
    let under_cursor = (s.symbol_list_focused || s.focused_pane() == FocusPane::Inspector)
        && index == s.symbols.cursor();

    let matched: Vec<Span> = row_data
        .matched_ranges(&item.name)
        .into_iter()
        .map(|range| Span {
            underline: Some(theme.accent),
            ..Span::new(range.start, range.end).color(theme.accent).bold()
        })
        .collect();
    let name = text(item.name.clone())
        .spans(matched)
        .truncate()
        .font(if current {
            TextStyle {
                weight: 600.0,
                ..theme.small(kit)
            }
        } else {
            theme.small(kit)
        })
        .color(theme.ink);

    let mut line = symbol_row(theme)
        .key(format!(
            "{}-card",
            symbol_row_key(s.symbols.source(), item_index)
        ))
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(6.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .fill(if under_cursor {
            theme.selected_bg
        } else {
            theme.bg
        })
        .hover_fill(theme.selected_bg)
        .border(
            1.0,
            if under_cursor || current {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .hover_border(theme.accent)
        .on_press(move |st: &mut AppState, tx: &mut Tx| st.activate_symbol(item_index, Some(tx)));

    if let Some(change) = item.change {
        let color = match change {
            SymbolChangeKind::Added => theme.good,
            SymbolChangeKind::Modified => theme.warn,
            SymbolChangeKind::Removed => theme.crit,
        };
        line = line.child(
            text(change.badge())
                .font(theme.mono_small(kit))
                .color(color),
        );
    }
    line = line.child(
        text(item.kind.short_label())
            .font(theme.mono_small(kit))
            .color(theme.muted),
    );
    if let Some(qualifier) = s.symbols.qualifier(index) {
        line = line.child(text(qualifier).font(theme.small(kit)).color(theme.muted));
    }
    line = line
        .child(col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(name))
        .child(
            text(item.line_label())
                .font(theme.mono_small(kit))
                .color(theme.accent),
        );

    // The gap between rows belongs to the row, so the list can place rows it has not built.
    // A member is indented under its type by the room left of its card.
    col()
        .w_full()
        .pb(6.0)
        .pl(s.symbols.indent(index) as f32 * INDENT_STEP)
        .child(line)
}
