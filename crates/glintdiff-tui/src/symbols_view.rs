//! The AST Symbols tab: a filter row over the symbols of the focused file. The rows, the
//! filter and the cursor are `glintdiff_core::symbol_list::SymbolList`, shared with the GUI;
//! this module feeds it, maps the keys of the filter field, and draws the rows in view.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use glintdiff_core::ast::SymbolChangeKind;
use glintdiff_core::symbol_list::{SymbolItem, SymbolRow};

use crate::mouse::Hit;
use crate::state::{
    AppModel, Effect, FocusPane, InspectorTab, MainViewMode, Msg, Overlay, navigate_to_location,
};
use crate::theme::TuiTheme;
use crate::view::{border_track, fill_row, render_scrollbar, scroll_to_show};

/// What the filter field of the AST Symbols tab is told to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SymbolFilterMsg {
    /// Give the field the keyboard (`/` on the list).
    Focus,
    /// A char typed into the field.
    Char(char),
    Backspace,
    /// Clear the filter and hand the keyboard back to the list (`Esc`).
    Clear,
    /// Jump to the match under the cursor, the first one unless the arrows moved it (`Enter`).
    Confirm,
}

impl AppModel {
    /// Whether the keyboard is on the list of the AST Symbols tab.
    pub fn symbol_list_focused(&self) -> bool {
        self.overlay == Overlay::None
            && self.inspector_open
            && self.focus == FocusPane::Inspector
            && self.inspector_tab == InspectorTab::AstSymbols
    }

    /// Whether keys are typed into the filter field of the AST Symbols tab.
    pub fn symbol_filter_has_keyboard(&self) -> bool {
        self.symbol_filter_focused && self.symbol_list_focused()
    }

    /// Hands the symbols of the file in the main pane to the list. Called whenever a file was
    /// loaded: another file clears the filter, the same file keeps it.
    pub(crate) fn sync_symbol_list(&mut self) {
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
    }
}

/// The key map while the filter field has the keyboard: everything printable is typed.
pub fn map_filter_key(key: KeyEvent) -> Option<Msg> {
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return (key.code == KeyCode::Char('c')).then_some(Msg::Quit);
    }
    match key.code {
        KeyCode::Esc => Some(Msg::SymbolFilter(SymbolFilterMsg::Clear)),
        KeyCode::Enter => Some(Msg::SymbolFilter(SymbolFilterMsg::Confirm)),
        KeyCode::Backspace => Some(Msg::SymbolFilter(SymbolFilterMsg::Backspace)),
        KeyCode::Down => Some(Msg::MoveDown),
        KeyCode::Up => Some(Msg::MoveUp),
        KeyCode::Char(c) => Some(Msg::SymbolFilter(SymbolFilterMsg::Char(c))),
        _ => None,
    }
}

/// Applies a filter message. Typing narrows the list and never moves the main pane; only
/// `Confirm` jumps.
pub(crate) fn update_filter(model: &mut AppModel, msg: SymbolFilterMsg, effects: &mut Vec<Effect>) {
    match msg {
        SymbolFilterMsg::Focus => {
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::AstSymbols;
            model.focus = FocusPane::Inspector;
            model.symbol_filter_focused = true;
        }
        SymbolFilterMsg::Char(ch) => {
            let mut query = model.symbols.query().to_string();
            query.push(ch);
            model.symbols.set_query(&query);
        }
        SymbolFilterMsg::Backspace => {
            let mut query = model.symbols.query().to_string();
            query.pop();
            model.symbols.set_query(&query);
        }
        SymbolFilterMsg::Clear => {
            model.symbols.set_query("");
            model.symbol_filter_focused = false;
        }
        SymbolFilterMsg::Confirm => {
            if model.symbols.selected().is_some() {
                model.symbol_filter_focused = false;
                activate(model, effects);
            }
        }
    }
}

/// Jumps the main pane to the symbol under the cursor, through the navigation that records
/// the jump history, so `Ctrl-o` returns to where the reader was.
pub(crate) fn activate(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let Some((side, line)) = model.symbols.selected().and_then(SymbolItem::target) else {
        return;
    };
    // The path of the rows, not of the main pane: a file still loading has no rows yet.
    let Some(path) = model.symbols.path().map(str::to_string) else {
        return;
    };
    model.symbol_filter_focused = false;
    navigate_to_location(model, path, line, side, None, true, effects);
}

/// Draws the tab into `body`, the inspector below its tab bar. `block_area` is the inspector
/// block, whose right border carries the scrollbar. Only the rows in view are built.
pub(crate) fn render_symbols_tab(
    model: &AppModel,
    frame: &mut Frame<'_>,
    block_area: Rect,
    body: Rect,
) {
    let t = &model.tui_theme;
    let active = model.focus == FocusPane::Inspector;
    let filter_area = Rect { height: 1, ..body };
    model.hits.add(filter_area, Hit::SymbolFilter);
    frame.render_widget(
        Paragraph::new(filter_line(model, body.width)).style(t.panel_style()),
        filter_area,
    );

    let list_area = Rect {
        y: body.y.saturating_add(1),
        height: body.height.saturating_sub(1),
        ..body
    };
    let viewport = list_area.height as usize;
    if viewport == 0 {
        return;
    }

    let symbols = &model.symbols;
    if let Some(message) = symbols.empty_message() {
        // The drawer is narrow: the sentence wraps instead of being cut, one column in like
        // the rows.
        let inset = Rect {
            x: list_area.x.saturating_add(1),
            width: list_area.width.saturating_sub(1),
            ..list_area
        };
        frame.render_widget(
            Paragraph::new(Line::styled(message, Style::default().fg(t.muted)))
                .style(t.panel_style())
                .wrap(Wrap { trim: true }),
            inset,
        );
        return;
    }

    let rows = symbols.rows();
    let current = match model.current_cursor_line() {
        (side, Some(line)) => symbols.current_row(side, line),
        _ => None,
    };
    let scroll = scroll_to_show(symbols.cursor(), viewport);
    let end = (scroll + viewport).min(rows.len());
    for index in scroll..end {
        let y = list_area.y + (index - scroll) as u16;
        model.hits.add_row(list_area, y, 1, Hit::SideRow(index));
    }
    let lines: Vec<Line<'_>> = (scroll..end)
        .filter_map(|index| {
            let row = &rows[index];
            let item = symbols.items().get(row.item)?;
            let nesting = Nesting {
                indent: symbols.indent(index),
                qualifier: symbols.qualifier(index),
            };
            let mut line = symbol_line(item, row, &nesting, current == Some(index), t);
            if active && index == symbols.cursor() {
                line = fill_row(line, t.cursor_style(), list_area.width);
            }
            Some(line)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(t.panel_style()), list_area);
    render_scrollbar(
        frame,
        t,
        border_track(block_area, list_area),
        t.border_style(active),
        rows.len(),
        viewport,
        scroll,
    );
}

/// The row above the list: the filter as typed with its match count, or what the keys do.
fn filter_line(model: &AppModel, width: u16) -> Line<'static> {
    let t = &model.tui_theme;
    let symbols = &model.symbols;
    let editing = model.symbol_filter_has_keyboard();
    if !editing && !symbols.is_filtered() {
        return Line::styled(
            " / Filter   Enter Jump to symbol",
            Style::default().fg(t.muted),
        );
    }

    let mut spans = vec![
        Span::styled(
            " / ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(symbols.query().to_string(), Style::default().fg(t.ink)),
    ];
    if editing {
        spans.push(Span::styled("_", Style::default().fg(t.accent)));
    }
    if let Some(count) = symbols.match_count_label() {
        let used: usize = spans.iter().map(Span::width).sum();
        // Right-aligned while it fits; after the text otherwise.
        let gap = (width as usize)
            .saturating_sub(used + count.chars().count() + 1)
            .max(2);
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(count, Style::default().fg(t.muted)));
    }
    Line::from(spans)
}

/// Where a row sits among the symbols around it: indented under its type, or, in a filtered
/// list, with its container named before it.
struct Nesting {
    indent: usize,
    qualifier: Option<String>,
}

/// Columns a row is indented by per symbol around it.
const INDENT_WIDTH: usize = 2;

/// One row: a mark when the reader is in this symbol, the indentation of a member, the change
/// badge in Diff view, the kind, the container in a filtered list, the name with the chars the
/// filter matched picked out, and the line.
fn symbol_line(
    item: &SymbolItem,
    row: &SymbolRow,
    nesting: &Nesting,
    current: bool,
    t: &TuiTheme,
) -> Line<'static> {
    let mut spans = vec![Span::styled(
        if current { "•" } else { " " },
        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
    )];
    if nesting.indent > 0 {
        spans.push(Span::raw(" ".repeat(nesting.indent * INDENT_WIDTH)));
    }
    if let Some(change) = item.change {
        let color = match change {
            SymbolChangeKind::Added => t.add_sign,
            SymbolChangeKind::Modified => t.warn,
            SymbolChangeKind::Removed => t.del_sign,
        };
        spans.push(Span::styled(
            format!("{} ", change.badge()),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        format!("{} ", item.kind.short_label()),
        Style::default().fg(t.muted),
    ));
    if let Some(qualifier) = &nesting.qualifier {
        spans.push(Span::styled(
            qualifier.clone(),
            Style::default().fg(t.muted),
        ));
    }

    let mut name_style = Style::default().fg(t.ink);
    if current {
        name_style = name_style.add_modifier(Modifier::BOLD);
    }
    // Without color the matched chars are underlined, so they still stand out.
    let match_style = Style::default()
        .fg(t.accent)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let mut matched = row.matched.iter().copied().peekable();
    let mut run = String::new();
    let mut run_matched = false;
    for (index, ch) in item.name.chars().enumerate() {
        let is_match = matched.next_if_eq(&index).is_some();
        if is_match != run_matched && !run.is_empty() {
            let style = if run_matched { match_style } else { name_style };
            spans.push(Span::styled(std::mem::take(&mut run), style));
        }
        run_matched = is_match;
        run.push(ch);
    }
    if !run.is_empty() {
        let style = if run_matched { match_style } else { name_style };
        spans.push(Span::styled(run, style));
    }

    let label = item.line_label();
    if !label.is_empty() {
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(t.info),
        ));
    }
    Line::from(spans)
}
