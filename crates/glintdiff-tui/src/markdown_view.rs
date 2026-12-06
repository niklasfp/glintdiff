//! Lays a parsed Markdown document out as styled terminal lines, for the rendered file preview
//! and for the pull request description.
//!
//! Layout runs once per document and pane width; drawing then slices the viewport out of the
//! result. Every line carries the source line of the block it came from, so the preview can
//! open where the reader was and hand that position back, and the links on it with the cells
//! they cover, so a caller that draws hyperlinks can place them.

use std::rc::Rc;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use glintdiff_core::ast::tokenize_fence_lines;
use glintdiff_core::front_matter::{
    Field, FieldValue, FrontMatter, Property, PropertyValue, highlight_raw, list_item, value_urls,
};
use glintdiff_core::markdown::{
    AlertKind, MarkdownDoc, MdAlign, MdBlock, MdBlockKind, MdListItem, MdSpan,
};

use crate::links::is_safe_url;
use crate::theme::TuiTheme;
use crate::view::build_highlighted_code_spans;

/// One laid-out terminal line and the 1-based source line of the block it belongs to.
#[derive(Clone, Debug)]
pub struct MdLine {
    pub line: Line<'static>,
    pub source_line: u32,
    /// The hyperlinks on this line ([`LinkDisplay::Hyperlink`] only).
    pub links: Vec<MdLink>,
}

/// A run of cells on a laid-out line that is one link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdLink {
    /// First cell of the run, counted from the start of the line.
    pub start: u16,
    /// The text of the run as it is drawn.
    pub text: String,
    pub url: String,
}

/// How a link shows where it goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkDisplay {
    /// The destination is written out after the link text. For a view whose links cannot be
    /// followed from the terminal.
    #[default]
    Spelled,
    /// The link text alone, reported in [`MdLine::links`] so the caller can make it a terminal
    /// hyperlink. Only a link the terminal may be sent is shown this way; any other is
    /// spelled out.
    Hyperlink,
}

/// Narrowest text column worth wrapping into; deeper indentation stops shrinking it.
const MIN_TEXT_WIDTH: usize = 12;

/// Narrowest a table column is squeezed to before the table is shown as records instead.
const MIN_COLUMN_WIDTH: usize = 6;

/// Widest the key column of a front matter block gets; a longer key takes a row of its own.
const MAX_KEY_WIDTH: usize = 24;

/// Cells a nested key is indented by, and cells between a key and its value.
const KEY_INDENT: usize = 2;
const KEY_GAP: usize = 2;

/// Where a document is drawn, which decides what sets a code block apart from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MdSurface {
    /// The main pane.
    #[default]
    Main,
    /// The side panel, whose own background is the one code blocks have in the main pane.
    Panel,
}

/// Lays `doc` out for the main pane, `width` cells wide, with link destinations spelled out.
pub fn layout_markdown(doc: &MarkdownDoc, width: u16, t: &TuiTheme) -> Vec<MdLine> {
    layout_markdown_with(doc, width, t, LinkDisplay::Spelled, MdSurface::Main)
}

/// Lays `doc` out for a pane `width` cells wide.
pub fn layout_markdown_with(
    doc: &MarkdownDoc,
    width: u16,
    t: &TuiTheme,
    links: LinkDisplay,
    surface: MdSurface,
) -> Vec<MdLine> {
    let mut out = Layout {
        lines: Vec::new(),
        width: usize::from(width.max(1)),
        t,
        links,
        code_bg: match surface {
            MdSurface::Main => t.panel,
            MdSurface::Panel => t.bg,
        },
    };
    if let Some(front_matter) = &doc.front_matter {
        out.front_matter(front_matter);
    }
    out.blocks(&doc.blocks, &Prefix::default(), false);
    // The blank line that separates blocks is not wanted after the last one.
    while out
        .lines
        .last()
        .is_some_and(|l| l.line.spans.iter().all(|s| s.content.trim().is_empty()))
    {
        out.lines.pop();
    }
    out.lines
}

/// What precedes the text of a line: indentation, list markers, quote bars.
#[derive(Clone, Default)]
struct Prefix {
    /// Before the first line of the next block (holds a list marker once).
    first: Vec<Span<'static>>,
    /// Before every other line.
    rest: Vec<Span<'static>>,
}

impl Prefix {
    fn width(&self) -> usize {
        self.rest.iter().map(|s| s.content.width()).sum()
    }

    /// The prefix for a block's first line, then the continuation prefix for all later ones.
    fn take_first(&mut self) -> Vec<Span<'static>> {
        if self.first.is_empty() {
            self.rest.clone()
        } else {
            std::mem::take(&mut self.first)
        }
    }

    fn nested(&self, first: Span<'static>, rest: Span<'static>) -> Self {
        let mut lead = if self.first.is_empty() {
            self.rest.clone()
        } else {
            self.first.clone()
        };
        lead.push(first);
        let mut cont = self.rest.clone();
        cont.push(rest);
        Self {
            first: lead,
            rest: cont,
        }
    }
}

/// A run of inline text with one style, and the link it is part of.
#[derive(Clone)]
struct Piece {
    span: Span<'static>,
    link: Option<Rc<str>>,
}

impl Piece {
    fn plain(span: Span<'static>) -> Self {
        Self { span, link: None }
    }
}

struct Layout<'a> {
    lines: Vec<MdLine>,
    width: usize,
    t: &'a TuiTheme,
    links: LinkDisplay,
    /// Background of code blocks and inline code.
    code_bg: Color,
}

impl Layout<'_> {
    fn text_width(&self, prefix: &Prefix) -> usize {
        self.width
            .saturating_sub(prefix.width())
            .max(MIN_TEXT_WIDTH)
    }

    fn push(&mut self, source_line: u32, spans: Vec<Span<'static>>) {
        self.lines.push(MdLine {
            line: Line::from(spans),
            source_line,
            links: Vec::new(),
        });
    }

    /// Adds a line of inline text after `spans` (its prefix), noting where its links are.
    fn push_text(&mut self, source_line: u32, mut spans: Vec<Span<'static>>, text: Vec<Piece>) {
        let mut links: Vec<MdLink> = Vec::new();
        let mut column: usize = spans.iter().map(|s| s.content.width()).sum();
        // The link of the piece before, so adjoining pieces of one link are one run.
        let mut open: Option<Rc<str>> = None;
        for piece in text {
            let width = piece.span.content.width();
            match (&piece.link, links.last_mut()) {
                (Some(url), Some(last)) if open.as_ref().is_some_and(|o| Rc::ptr_eq(o, url)) => {
                    last.text.push_str(&piece.span.content);
                }
                (Some(url), _) => links.push(MdLink {
                    start: column.min(usize::from(u16::MAX)) as u16,
                    text: piece.span.content.to_string(),
                    url: url.to_string(),
                }),
                (None, _) => {}
            }
            open = piece.link;
            column += width;
            spans.push(piece.span);
        }
        self.lines.push(MdLine {
            line: Line::from(spans),
            source_line,
            links,
        });
    }

    fn blank(&mut self, source_line: u32, prefix: &Prefix) {
        self.push(source_line, prefix.rest.clone());
    }

    /// Lays out sibling blocks. `tight` drops the blank line between them (list item bodies).
    fn blocks(&mut self, blocks: &[MdBlock], prefix: &Prefix, tight: bool) {
        let mut prefix = prefix.clone();
        for (i, block) in blocks.iter().enumerate() {
            self.block(block, &mut prefix);
            // Inside an item a nested list follows its lead-in text directly.
            let next_is_list = matches!(
                blocks.get(i + 1).map(|b| &b.kind),
                Some(MdBlockKind::List { .. })
            );
            let last = i + 1 == blocks.len();
            if !(tight && (last || next_is_list)) {
                self.blank(block.line, &prefix);
            }
        }
    }

    fn block(&mut self, block: &MdBlock, prefix: &mut Prefix) {
        let t = self.t;
        let line = block.line;
        match &block.kind {
            MdBlockKind::Heading { level, text } => {
                let style = Style::default()
                    .fg(if *level <= 2 { t.accent } else { t.ink })
                    .add_modifier(Modifier::BOLD);
                let rows = wrap(&inline(t, text, style, self.links), self.text_width(prefix));
                let widest = rows.iter().map(|r| row_width(r)).max().unwrap_or(0);
                for row in rows {
                    let spans = prefix.take_first();
                    self.push_text(line, spans, row);
                }
                // The two top levels get a rule so they read as sections without colour.
                let rule = match level {
                    1 => Some('═'),
                    2 => Some('─'),
                    _ => None,
                };
                if let Some(ch) = rule {
                    let mut spans = prefix.rest.clone();
                    spans.push(Span::styled(
                        ch.to_string().repeat(widest.max(3)),
                        Style::default().fg(t.border),
                    ));
                    self.push(line, spans);
                }
            }
            MdBlockKind::Paragraph { text } => {
                let base = Style::default().fg(t.ink);
                for row in wrap(&inline(t, text, base, self.links), self.text_width(prefix)) {
                    let spans = prefix.take_first();
                    self.push_text(line, spans, row);
                }
            }
            MdBlockKind::CodeBlock { lang, code } => self.code_block(line, lang, code, prefix),
            MdBlockKind::List { start, items } => self.list(*start, items, prefix),
            MdBlockKind::Quote {
                alert: Some(kind),
                blocks,
            } => self.alert(*kind, line, blocks, prefix),
            MdBlockKind::Quote {
                alert: None,
                blocks,
            } => {
                let bar = Span::styled("▎ ", Style::default().fg(t.accent_secondary));
                let inner = prefix.nested(bar.clone(), bar);
                prefix.first.clear();
                let before = self.lines.len();
                self.blocks(blocks, &inner, true);
                for quoted in &mut self.lines[before..] {
                    for span in &mut quoted.line.spans {
                        if span.style.fg == Some(t.ink) {
                            span.style.fg = Some(t.ink_secondary);
                        }
                    }
                }
            }
            MdBlockKind::Table { aligns, head, rows } => {
                self.table(line, aligns, head, rows, prefix);
            }
            MdBlockKind::Rule => {
                let mut spans = prefix.take_first();
                spans.push(Span::styled(
                    "─".repeat(self.text_width(prefix)),
                    Style::default().fg(t.border),
                ));
                self.push(line, spans);
            }
            MdBlockKind::Html { text } => {
                let style = Style::default().fg(t.muted);
                for raw in text.lines() {
                    let mut spans = prefix.take_first();
                    spans.push(Span::styled(raw.to_string(), style));
                    self.push(line, spans);
                }
            }
        }
    }

    /// An alert: a bar in the colour of its kind down its side, a title line that names the
    /// kind, and its text under that in the colours text has anywhere else.
    fn alert(&mut self, kind: AlertKind, line: u32, blocks: &[MdBlock], prefix: &mut Prefix) {
        let t = self.t;
        let color = t.alert_color(kind);
        let bar = Span::styled(t.alert_bar(), Style::default().fg(color));
        let mut inner = prefix.nested(bar.clone(), bar);
        prefix.first.clear();
        let mut spans = inner.take_first();
        spans.push(Span::styled(
            format!("{} {}", t.alert_mark(kind), kind.title()),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
        self.push(line, spans);
        self.blocks(blocks, &inner, true);
    }

    fn list(&mut self, start: Option<u64>, items: &[MdListItem], prefix: &mut Prefix) {
        let t = self.t;
        // Number markers share one width so item text lines up.
        let number_width = start
            .map(|s| (s + items.len().saturating_sub(1) as u64).to_string().len())
            .unwrap_or(0);
        for (i, item) in items.iter().enumerate() {
            let (marker, marker_style) = match (item.checked, start) {
                (Some(true), _) => ("[x] ".to_string(), Style::default().fg(t.good)),
                (Some(false), _) => ("[ ] ".to_string(), Style::default().fg(t.muted)),
                (None, Some(first)) => (
                    format!("{:>number_width$}. ", first + i as u64),
                    Style::default().fg(t.accent_secondary),
                ),
                (None, None) => ("• ".to_string(), Style::default().fg(t.accent_secondary)),
            };
            let indent = " ".repeat(marker.width());
            let inner = prefix.nested(Span::styled(marker, marker_style), Span::raw(indent));
            prefix.first.clear();
            if item.blocks.is_empty() {
                // An empty item still shows its marker.
                let line = self.lines.last().map_or(1, |l| l.source_line);
                self.push(line, inner.first.clone());
            } else {
                self.blocks(&item.blocks, &inner, true);
            }
        }
    }

    fn code_block(&mut self, line: u32, lang: &Option<String>, code: &str, prefix: &mut Prefix) {
        let t = self.t;
        let bg = self.code_bg;
        let syntax = lang
            .as_deref()
            .map(|lang| tokenize_fence_lines(lang, code))
            .unwrap_or_default();
        let width = self.text_width(prefix);
        // One cell of padding before the code; the rest of the row is the code's.
        let room = width.saturating_sub(1).max(1);
        for (i, raw) in code.split('\n').enumerate() {
            let tokens = syntax.get(i).map(Vec::as_slice).unwrap_or(&[]);
            let code_spans = build_highlighted_code_spans(raw, &[], tokens, bg, bg, None, t);
            // A line longer than the pane goes on in the rows below it, marked as the same
            // line, so nothing of it is cut off.
            for (part, chunk) in split_cells(code_spans, room).into_iter().enumerate() {
                let mut spans = prefix.take_first();
                spans.push(if part == 0 {
                    Span::styled(" ", Style::default().bg(bg))
                } else {
                    Span::styled("↪", Style::default().fg(t.muted).bg(bg))
                });
                let used = 1 + chunk.iter().map(|s| s.content.width()).sum::<usize>();
                spans.extend(chunk);
                // Fill the row so the block reads as one panel.
                spans.push(Span::styled(
                    " ".repeat(width.saturating_sub(used)),
                    Style::default().bg(bg),
                ));
                // Each code line maps to its own source line: the fence opens one line above.
                self.push(line + 1 + i as u32, spans);
            }
        }
    }

    fn table(
        &mut self,
        line: u32,
        aligns: &[MdAlign],
        head: &[Vec<MdSpan>],
        rows: &[Vec<Vec<MdSpan>>],
        prefix: &mut Prefix,
    ) {
        let t = self.t;
        let columns = head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
        if columns == 0 {
            return;
        }
        let base = Style::default().fg(t.ink);
        let head_style = base.add_modifier(Modifier::BOLD);
        let links = self.links;
        let cell = |cells: &[Vec<MdSpan>], col: usize, style: Style| -> Vec<Piece> {
            // A hard break inside a cell is a space: the cell wraps where it has to.
            cells
                .get(col)
                .map(|spans| inline(t, spans, style, links))
                .unwrap_or_default()
                .into_iter()
                .map(|piece| {
                    if piece.span.content == "\n" {
                        Piece::plain(Span::raw(" "))
                    } else {
                        piece
                    }
                })
                .collect()
        };

        // Natural column widths, then shrink the widest until the table fits. A cell wider
        // than its column wraps inside it.
        let natural: Vec<usize> = (0..columns)
            .map(|col| {
                std::iter::once(row_width(&cell(head, col, head_style)))
                    .chain(rows.iter().map(|r| row_width(&cell(r, col, base))))
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let separators = (columns - 1) * 3;
        let budget = self.text_width(prefix).saturating_sub(separators);
        let narrowest: usize = natural.iter().map(|w| (*w).min(MIN_COLUMN_WIDTH)).sum();
        if budget < narrowest {
            // Too many columns for this pane: columns a few cells wide read worse than no
            // table at all.
            self.table_as_records(line, head, rows, columns, prefix);
            return;
        }
        let mut widths = natural;
        while widths.iter().sum::<usize>() > budget {
            let Some(widest) = widths.iter_mut().max() else {
                break;
            };
            *widest -= 1;
        }

        let border = Style::default().fg(t.border);
        // The terminal rows of one table row: as many as its tallest cell takes.
        let render_row = |cells: &[Vec<MdSpan>], style: Style| -> Vec<Vec<Piece>> {
            let wrapped: Vec<Vec<Vec<Piece>>> = widths
                .iter()
                .enumerate()
                .map(|(col, width)| wrap(&cell(cells, col, style), *width))
                .collect();
            let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
            (0..height)
                .map(|row| {
                    let mut pieces = Vec::new();
                    for (col, width) in widths.iter().enumerate() {
                        if col > 0 {
                            pieces.push(Piece::plain(Span::styled(" │ ", border)));
                        }
                        let content = wrapped[col].get(row).cloned().unwrap_or_default();
                        let pad = width.saturating_sub(row_width(&content));
                        let (left, right) = match aligns.get(col).copied().unwrap_or_default() {
                            MdAlign::Left => (0, pad),
                            MdAlign::Right => (pad, 0),
                            MdAlign::Center => (pad / 2, pad - pad / 2),
                        };
                        pieces.push(Piece::plain(Span::raw(" ".repeat(left))));
                        pieces.extend(content);
                        pieces.push(Piece::plain(Span::raw(" ".repeat(right))));
                    }
                    pieces
                })
                .collect()
        };

        for pieces in render_row(head, head_style) {
            let spans = prefix.take_first();
            self.push_text(line, spans, pieces);
        }

        let mut rule = prefix.rest.clone();
        for (col, width) in widths.iter().enumerate() {
            if col > 0 {
                rule.push(Span::styled("─┼─", border));
            }
            rule.push(Span::styled("─".repeat(*width), border));
        }
        self.push(line + 1, rule);

        for (i, row) in rows.iter().enumerate() {
            for pieces in render_row(row, base) {
                self.push_text(line + 2 + i as u32, prefix.rest.clone(), pieces);
            }
        }
    }

    /// A table whose columns do not fit side by side: every row becomes a short list of
    /// `heading: cell` lines, with a rule between rows.
    fn table_as_records(
        &mut self,
        line: u32,
        head: &[Vec<MdSpan>],
        rows: &[Vec<Vec<MdSpan>>],
        columns: usize,
        prefix: &mut Prefix,
    ) {
        let t = self.t;
        let base = Style::default().fg(t.ink);
        let label = Style::default()
            .fg(t.ink_secondary)
            .add_modifier(Modifier::BOLD);
        let width = self.text_width(prefix);
        for (i, row) in rows.iter().enumerate() {
            let source_line = line + 2 + i as u32;
            if i > 0 {
                let mut rule = prefix.rest.clone();
                rule.push(Span::styled(
                    "─".repeat(width.min(8)),
                    Style::default().fg(t.border),
                ));
                self.push(source_line, rule);
            }
            for col in 0..columns {
                let mut pieces = match head.get(col) {
                    Some(heading) if !heading.is_empty() => {
                        let mut pieces = inline(t, heading, label, self.links);
                        pieces.push(Piece::plain(Span::styled(": ", label)));
                        pieces
                    }
                    _ => Vec::new(),
                };
                if let Some(cell) = row.get(col) {
                    pieces.extend(inline(t, cell, base, self.links));
                }
                for row_pieces in wrap(&pieces, width) {
                    let spans = prefix.take_first();
                    self.push_text(source_line, spans, row_pieces);
                }
            }
        }
        if rows.is_empty() {
            // Only a header: show its cells, so the table is not lost.
            for heading in head {
                for row_pieces in wrap(&inline(t, heading, label, self.links), width) {
                    let spans = prefix.take_first();
                    self.push_text(line, spans, row_pieces);
                }
            }
        }
    }
}

/// Front matter: a panel of key and value rows above the document, in the colours of a code
/// block so it reads as apart from the text.
impl Layout<'_> {
    /// Lays out the front matter of a file, or its text as written when it was not read into
    /// properties, and leaves a blank line under it.
    fn front_matter(&mut self, front_matter: &FrontMatter) {
        if front_matter.properties.is_empty() {
            let label = Style::default()
                .fg(self.t.muted)
                .bg(self.code_bg)
                .add_modifier(Modifier::ITALIC);
            let caption = format!("Front matter · {}", front_matter.format.label());
            let caption = [Piece::plain(Span::styled(caption, label))];
            for row in wrap(&caption, self.panel_width()) {
                self.panel_row(1, 0, row);
            }
            // Each line of the block is a line of the file.
            self.raw_rows(front_matter, &front_matter.raw, 0, |i| {
                front_matter.raw_line(i)
            });
        } else {
            let keys = front_matter.properties.iter().map(|p| p.key.as_str());
            let key_width = self.key_width(keys, 0);
            for property in &front_matter.properties {
                self.property(front_matter, property, key_width);
            }
        }
        self.push(front_matter.line_count, Vec::new());
    }

    /// Cells inside the panel, which keeps one cell clear on each side.
    fn panel_width(&self) -> usize {
        self.width.saturating_sub(2).max(1)
    }

    /// One row of the panel: `pieces` after `indent` cells, filled to the width of the pane.
    fn panel_row(&mut self, source_line: u32, indent: usize, pieces: Vec<Piece>) {
        let bg = Style::default().bg(self.code_bg);
        let used = 1 + indent + row_width(&pieces);
        let fill = Span::styled(" ".repeat(self.width.saturating_sub(used)), bg);
        let lead = Span::styled(" ".repeat(1 + indent), bg);
        self.push_text(source_line, vec![lead], pieces);
        if let Some(row) = self.lines.last_mut() {
            row.line.spans.push(fill);
        }
    }

    /// The width of the key column for `keys`, indented by `indent`: that of the widest key,
    /// up to a share of the panel. A longer key gets a row to itself.
    fn key_width<'k>(&self, keys: impl Iterator<Item = &'k str>, indent: usize) -> usize {
        let room = self.panel_width().saturating_sub(indent);
        let cap = MAX_KEY_WIDTH.min(room / 3);
        keys.map(|key| drawable(key).width())
            .filter(|width| *width <= cap)
            .max()
            .unwrap_or(0)
    }

    fn property(&mut self, front_matter: &FrontMatter, property: &Property, key_width: usize) {
        let line = property.line;
        let key = property.key.as_str();
        match &property.value {
            PropertyValue::Text(text) => {
                let value = self.value(text);
                self.key_row(line, 0, false, key, key_width, value);
            }
            PropertyValue::List(items) => {
                let value = self.list_value(items);
                self.key_row(line, 0, false, key, key_width, value);
            }
            PropertyValue::Map(fields) => {
                self.key_row(line, 0, false, key, key_width, Vec::new());
                let width = self.key_width(fields.iter().map(|f| f.key.as_str()), KEY_INDENT);
                self.fields(line, fields, KEY_INDENT, width, false);
            }
            PropertyValue::Records(records) => {
                self.key_row(line, 0, false, key, key_width, Vec::new());
                // Every record is indented once more, under the dash that starts it.
                let indent = KEY_INDENT * 2;
                let keys = records.iter().flatten().map(|f| f.key.as_str());
                let width = self.key_width(keys, indent);
                for record in records {
                    if record.is_empty() {
                        let dash = Style::default().fg(self.t.muted).bg(self.code_bg);
                        self.panel_row(
                            line,
                            KEY_INDENT,
                            vec![Piece::plain(Span::styled("-", dash))],
                        );
                    }
                    self.fields(line, record, indent, width, true);
                }
            }
            PropertyValue::Raw(raw) => {
                self.key_row(line, 0, false, key, key_width, Vec::new());
                self.raw_rows(front_matter, raw, KEY_INDENT, |_| line);
            }
        }
    }

    fn fields(&mut self, line: u32, fields: &[Field], indent: usize, key_width: usize, dash: bool) {
        for (i, field) in fields.iter().enumerate() {
            let value = match &field.value {
                FieldValue::Text(text) => self.value(text),
                FieldValue::List(items) => self.list_value(items),
            };
            self.key_row(line, indent, dash && i == 0, &field.key, key_width, value);
        }
    }

    /// A scalar as inline text on the panel.
    fn value(&self, text: &str) -> Vec<Piece> {
        let base = Style::default().fg(self.t.ink).bg(self.code_bg);
        inline(self.t, &value_spans(text), base, self.links)
    }

    /// A list of scalars as one comma-separated line.
    fn list_value(&self, items: &[String]) -> Vec<Piece> {
        let comma = Style::default().fg(self.t.muted).bg(self.code_bg);
        let mut out = Vec::new();
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.push(Piece::plain(Span::styled(", ", comma)));
            }
            out.extend(self.value(&list_item(item)));
        }
        out
    }

    /// A key and its value: side by side when the panel has room for a value column, the
    /// value under the key when it has not or when the key is wider than its column. `dash`
    /// marks the row as the first of a list entry.
    fn key_row(
        &mut self,
        source_line: u32,
        indent: usize,
        dash: bool,
        key: &str,
        key_width: usize,
        value: Vec<Piece>,
    ) {
        let t = self.t;
        let bg = Style::default().bg(self.code_bg);
        let room = self.panel_width().saturating_sub(indent).max(1);
        let key = Piece::plain(Span::styled(
            drawable(key).into_owned(),
            bg.fg(t.accent_secondary),
        ));
        let key_cells = row_width(std::slice::from_ref(&key));
        let value_column = key_width + KEY_GAP;
        let beside = room.saturating_sub(value_column) >= MIN_TEXT_WIDTH;
        let (value_indent, value_width) = if beside {
            (value_column, room - value_column)
        } else {
            (KEY_INDENT, room.saturating_sub(KEY_INDENT).max(1))
        };
        // A value is shown with the spacing it has: a block scalar's indentation is content.
        let mut rows = if value.iter().all(|piece| piece.span.content.is_empty()) {
            Vec::new()
        } else {
            wrap_text(&value, value_width, true)
        };

        let mut lead_rows: Vec<Vec<Piece>> = Vec::new();
        if beside && key_cells <= key_width {
            let mut pieces = vec![key];
            if !rows.is_empty() {
                pieces.push(Piece::plain(Span::styled(
                    " ".repeat(value_column - key_cells),
                    bg,
                )));
                pieces.extend(rows.remove(0));
            }
            lead_rows.push(pieces);
        } else {
            lead_rows = wrap(&[key], room);
        }
        for (i, mut pieces) in lead_rows.into_iter().enumerate() {
            if dash && i == 0 && indent >= KEY_INDENT {
                pieces.insert(0, Piece::plain(Span::styled("- ", bg.fg(t.muted))));
                self.panel_row(source_line, indent - KEY_INDENT, pieces);
            } else {
                self.panel_row(source_line, indent, pieces);
            }
        }
        for pieces in rows {
            self.panel_row(source_line, indent + value_indent, pieces);
        }
    }

    /// Lines of the block shown as they are written, highlighted; a line longer than the
    /// panel goes on in the rows below it. `line_of` gives the file line of each.
    fn raw_rows(
        &mut self,
        front_matter: &FrontMatter,
        raw: &str,
        indent: usize,
        line_of: impl Fn(usize) -> u32,
    ) {
        let t = self.t;
        let bg = self.code_bg;
        let room = self.panel_width().saturating_sub(indent).max(1);
        for (i, text) in raw.split('\n').enumerate() {
            let text = drawable(text);
            let syntax = highlight_raw(front_matter.format, &text);
            let tokens = syntax.first().map(Vec::as_slice).unwrap_or(&[]);
            let code = build_highlighted_code_spans(&text, &[], tokens, bg, bg, None, t);
            for (part, chunk) in split_cells(code, room).into_iter().enumerate() {
                let mut spans = vec![Span::styled(" ".repeat(indent), Style::default().bg(bg))];
                spans.push(if part == 0 {
                    Span::styled(" ", Style::default().bg(bg))
                } else {
                    Span::styled("↪", Style::default().fg(t.muted).bg(bg))
                });
                let used = indent + 1 + chunk.iter().map(|s| s.content.width()).sum::<usize>();
                spans.extend(chunk);
                spans.push(Span::styled(
                    " ".repeat(self.width.saturating_sub(used)),
                    Style::default().bg(bg),
                ));
                self.push(line_of(i), spans);
            }
        }
    }
}

/// A front matter value as inline runs: its line breaks are kept and the web addresses
/// written out in it are links to themselves. Nothing else in it is read as anything.
fn value_spans(text: &str) -> Vec<MdSpan> {
    let mut spans: Vec<MdSpan> = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0
            && let Some(last) = spans.last_mut()
        {
            last.hard_break = true;
        }
        let mut at = 0;
        for url in value_urls(line) {
            if url.start > at {
                spans.push(MdSpan::plain(&line[at..url.start]));
            }
            let address = &line[url.clone()];
            spans.push(MdSpan {
                text: address.to_string(),
                link: Some(address.to_string()),
                ..MdSpan::default()
            });
            at = url.end;
        }
        // An empty line still needs a run, to carry its line break.
        if at < line.len() || at == 0 {
            spans.push(MdSpan::plain(&line[at..]));
        }
    }
    spans
}

/// Styles inline spans on top of `base`. A link shows its destination after its text, unless
/// `links` makes it a hyperlink, and an image shows as its alt text and source: the terminal
/// draws neither.
fn inline(t: &TuiTheme, spans: &[MdSpan], base: Style, links: LinkDisplay) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    // The destination of the link being read, shared by its runs so they count as one.
    let mut hyperlink: Option<Rc<str>> = None;
    for (i, span) in spans.iter().enumerate() {
        let mut style = base;
        if span.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if span.italic {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if span.strike {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        if span.code {
            style = style.fg(t.accent_secondary).bg(t.panel);
        }
        if span.link.is_some() {
            style = style.fg(t.info).add_modifier(Modifier::UNDERLINED);
        }

        let text = drawable(&span.text);
        if let Some(src) = &span.image {
            hyperlink = None;
            let src = drawable(src);
            let alt = if text.is_empty() { "image" } else { &*text };
            out.push(Piece::plain(Span::styled(
                format!("[image: {alt}]"),
                Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
            )));
            out.push(Piece::plain(Span::styled(
                format!(" ({src})"),
                Style::default().fg(t.muted),
            )));
        } else {
            let url = span.link.as_deref();
            let linked = url.filter(|url| links == LinkDisplay::Hyperlink && is_safe_url(url));
            hyperlink = match (linked, hyperlink.take()) {
                (Some(url), Some(open)) if &*open == url => Some(open),
                (Some(url), _) => Some(Rc::from(url)),
                (None, _) => None,
            };
            out.push(Piece {
                span: Span::styled(text.into_owned(), style),
                link: hyperlink.clone(),
            });
            // Name the destination once, after the last run of the link.
            let next_link = spans.get(i + 1).and_then(|s| s.link.as_deref());
            if let Some(url) = url
                && linked.is_none()
                && next_link != Some(url)
                && !link_text_names_url(spans, i, url)
            {
                out.push(Piece::plain(Span::styled(
                    format!(" ({})", drawable(url)),
                    Style::default().fg(t.muted),
                )));
            }
        }
        if span.hard_break {
            hyperlink = None;
            out.push(Piece::plain(Span::raw("\n")));
        }
    }
    out
}

/// `text` as it can be drawn: a tab or a line break is a space and other control characters
/// are left out. The terminal draws none of them, so counting them as cells would put
/// everything after them, and every link on the line, one cell off.
fn drawable(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(char::is_control) {
        return std::borrow::Cow::Borrowed(text);
    }
    text.chars()
        .filter_map(|c| match c {
            '\t' | '\n' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect::<String>()
        .into()
}

/// Whether the link ending at `end` already shows `url` as its text (an autolink).
fn link_text_names_url(spans: &[MdSpan], end: usize, url: &str) -> bool {
    let text: String = spans[..=end]
        .iter()
        .rev()
        .take_while(|s| s.link.as_deref() == Some(url))
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    text == url || url.strip_prefix("mailto:") == Some(text.as_str())
}

fn row_width(pieces: &[Piece]) -> usize {
    pieces.iter().map(|p| p.span.content.width()).sum()
}

/// Splits the spans of one line into rows of at most `width` cells. A line that fits is one
/// row; an empty line is one empty row.
fn split_cells(spans: Vec<Span<'static>>, width: usize) -> Vec<Vec<Span<'static>>> {
    let width = width.max(1);
    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0;
    for span in spans {
        let mut kept = String::new();
        for ch in span.content.chars() {
            let w = ch.width().unwrap_or(0);
            if used + w > width && used > 0 {
                if !kept.is_empty() {
                    rows.last_mut()
                        .expect("rows is never empty")
                        .push(Span::styled(std::mem::take(&mut kept), span.style));
                }
                rows.push(Vec::new());
                used = 0;
            }
            kept.push(ch);
            used += w;
        }
        if !kept.is_empty() {
            rows.last_mut()
                .expect("rows is never empty")
                .push(Span::styled(kept, span.style));
        }
    }
    rows
}

/// Word-wraps the spans of one line to `width` cells, as [`layout_markdown`] wraps a
/// paragraph: runs of whitespace collapse to one space and never start a row.
pub fn wrap_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Vec<Span<'static>>> {
    let pieces: Vec<Piece> = spans.into_iter().map(Piece::plain).collect();
    wrap(&pieces, width)
        .into_iter()
        .map(|row| row.into_iter().map(|piece| piece.span).collect())
        .collect()
}

/// Word-wraps styled spans to `width` cells. A `"\n"` span forces a line break; runs of
/// whitespace collapse to one space and never start a line. A word is everything between
/// two spaces, whatever its styling: `**bold**,` keeps its comma.
fn wrap(pieces: &[Piece], width: usize) -> Vec<Vec<Piece>> {
    wrap_text(pieces, width, false)
}

/// [`wrap`], which with `keep_spaces` keeps whitespace as it is written: the spaces a line
/// starts with and runs of them between words. For text whose spacing is part of what it
/// says, such as a front matter value. A row still breaks at whitespace, which is then not
/// drawn.
fn wrap_text(pieces: &[Piece], width: usize, keep_spaces: bool) -> Vec<Vec<Piece>> {
    let mut wrapper = Wrapper {
        rows: vec![Vec::new()],
        width: width.max(1),
        used: 0,
        pending_space: None,
        word: Vec::new(),
        keep_spaces,
        line_start: true,
    };
    for piece in pieces {
        let span = &piece.span;
        if span.content == "\n" {
            wrapper.end_word();
            wrapper.new_row();
            wrapper.line_start = true;
            continue;
        }
        let part = |text: &str| Piece {
            span: Span::styled(text.to_string(), span.style),
            link: piece.link.clone(),
        };
        let mut run_start = None;
        for (idx, ch) in span.content.char_indices() {
            if ch.is_whitespace() {
                if let Some(start) = run_start.take() {
                    wrapper.word.push(part(&span.content[start..idx]));
                }
                wrapper.end_word();
                match &mut wrapper.pending_space {
                    // One more space of a run that is kept.
                    Some(run) if keep_spaces && same_link(run, piece) => {
                        run.span.content.to_mut().push(' ');
                    }
                    _ => wrapper.pending_space = Some(part(" ")),
                }
            } else if run_start.is_none() {
                run_start = Some(idx);
            }
        }
        // The word may go on in the next span.
        if let Some(start) = run_start {
            wrapper.word.push(part(&span.content[start..]));
        }
    }
    wrapper.end_word();
    let mut rows = wrapper.rows;
    if rows.len() > 1 && rows.last().is_some_and(Vec::is_empty) {
        rows.pop();
    }
    rows
}

struct Wrapper {
    rows: Vec<Vec<Piece>>,
    width: usize,
    /// Cells used on the last row.
    used: usize,
    /// A space waiting to see whether a word follows it on this row. With `keep_spaces`,
    /// the whole run of them.
    pending_space: Option<Piece>,
    /// The styled runs of the word being collected.
    word: Vec<Piece>,
    /// Whitespace is drawn as written instead of as one space between words.
    keep_spaces: bool,
    /// Nothing has been placed since the text or a forced line break began: the row is the
    /// start of a line of the text, not the continuation of a wrapped one.
    line_start: bool,
}

impl Wrapper {
    fn new_row(&mut self) {
        self.rows.push(Vec::new());
        self.used = 0;
        self.pending_space = None;
    }

    fn append(&mut self, text: &str, like: &Piece) {
        if let Some(row) = self.rows.last_mut() {
            push_merged(row, text, like);
        }
        self.used += text.width();
    }

    /// Places the collected word: on this row if it fits, else on a new one, and across
    /// several rows only when it is longer than a whole row.
    fn end_word(&mut self) {
        let word = std::mem::take(&mut self.word);
        if word.is_empty() {
            return;
        }
        let word_width = row_width(&word);
        // The spaces a line of the text starts with are kept too, short of filling the row.
        let indents = self.keep_spaces && self.line_start;
        self.line_start = false;
        if indents && let Some(run) = &mut self.pending_space {
            let room = self.width.saturating_sub(1);
            let content = run.span.content.to_mut();
            content.truncate(content.len().min(room));
        }
        let space = match &self.pending_space {
            Some(run) if self.used > 0 || indents => run.span.content.width(),
            _ => 0,
        };
        if self.used > 0 && self.used + space + word_width > self.width {
            self.new_row();
        }
        if let Some(space) = self.pending_space.take()
            && (self.used > 0 || indents)
            && !space.span.content.is_empty()
        {
            // A space between two words of one link belongs to the link; any other is plain.
            let joins_link = space.link.is_some()
                && word.first().is_some_and(|next| same_link(&space, next))
                && self
                    .rows
                    .last()
                    .and_then(|row| row.last())
                    .is_some_and(|before| same_link(before, &space));
            let space = Piece {
                link: space.link.filter(|_| joins_link),
                span: space.span,
            };
            let run = space.span.content.to_string();
            self.append(&run, &space);
        }
        for piece in word {
            let mut rest: &str = &piece.span.content;
            // Measured once: a word of many rows is not measured again for each of them.
            let mut rest_width = rest.width();
            while !rest.is_empty() {
                let room = self.width.saturating_sub(self.used);
                if rest_width <= room {
                    self.append(rest, &piece);
                    break;
                }
                // Take what fits; an empty row takes at least one character.
                let mut cut = 0;
                let mut cut_width = 0;
                for (idx, ch) in rest.char_indices() {
                    let w = ch.width().unwrap_or(0);
                    if cut_width + w > room && (cut > 0 || self.used > 0) {
                        break;
                    }
                    cut = idx + ch.len_utf8();
                    cut_width += w;
                }
                self.append(&rest[..cut], &piece);
                rest = &rest[cut..];
                rest_width = rest_width.saturating_sub(cut_width);
                if !rest.is_empty() {
                    self.new_row();
                }
            }
        }
    }
}

fn same_link(a: &Piece, b: &Piece) -> bool {
    match (&a.link, &b.link) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// Appends text to a row, extending the last piece when style and link are the same.
fn push_merged(row: &mut Vec<Piece>, text: &str, like: &Piece) {
    match row.last_mut() {
        Some(last) if last.span.style == like.span.style && same_link(last, like) => {
            last.span.content.to_mut().push_str(text);
        }
        _ => row.push(Piece {
            span: Span::styled(text.to_string(), like.span.style),
            link: like.link.clone(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glintdiff_core::markdown::{parse_markdown, parse_markdown_file};
    use glintdiff_core::theme::Theme;

    use crate::theme::ColorSupport;

    fn theme() -> TuiTheme {
        TuiTheme::from_core(&Theme::dark(), ColorSupport::TrueColor)
    }

    /// The text of a laid-out line.
    fn text_of(line: &MdLine) -> String {
        line.line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn an_alert_is_a_titled_callout_and_any_other_quote_a_quote() {
        use glintdiff_core::markdown::SAMPLE_ALERTS;

        let lines = render(SAMPLE_ALERTS, 72);
        let screen = lines.join("\n");
        for expected in [
            "▎ ● Note\n▎ Useful information a reader should know, even when skimming.",
            "▎ ✦ Tip\n▎ Helpful advice",
            "▎ ◆ Important\n▎ Key information the reader needs to reach their goal:\n▎ • the first thing\n▎ • the second thing",
            "▎ ▲ Warning\n▎ Urgent information",
            "▎ ✖ Caution\n▎ Advises about risks",
            "▎  git push --force",
            // Not alerts: the marker line is text.
            "▎ An ordinary quote stays an ordinary quote.",
            "▎ [!DANGER] A kind that is not one of the five is shown as it is\n▎ written.",
            "  ▎ [!NOTE] Alerts stand at the top level of a document.",
        ] {
            assert!(
                screen.contains(expected),
                "missing {expected:?} in\n{screen}"
            );
        }
        // The marker line of an alert is not shown.
        for marker in [
            "[!NOTE]\n",
            "[!TIP]",
            "[!IMPORTANT]",
            "[!WARNING]",
            "[!CAUTION]",
        ] {
            assert!(!screen.contains(marker), "{marker:?} is shown in\n{screen}");
        }
    }

    #[test]
    fn an_alert_has_the_colour_of_its_kind_and_text_in_the_colour_of_text() {
        use glintdiff_core::markdown::AlertKind;

        let t = theme();
        for kind in AlertKind::ALL {
            let source = format!("> [!{}]\n> Body text.\n", kind.title().to_uppercase());
            let lines = layout_markdown(&parse_markdown(&source), 40, &t);
            assert_eq!(lines.len(), 2, "{kind:?}");
            let color = t.alert_color(kind);
            let title = &lines[0].line.spans;
            assert_eq!(title[0].content, "▎ ");
            assert_eq!(title[0].style.fg, Some(color));
            assert_eq!(
                title[1].content,
                format!("{} {}", t.alert_mark(kind), kind.title())
            );
            assert_eq!(title[1].style.fg, Some(color));
            assert!(title[1].style.add_modifier.contains(Modifier::BOLD));
            let body = &lines[1].line.spans;
            assert_eq!(body[0].style.fg, Some(color));
            // An ordinary quote dims its text; what an alert says is text like any other.
            assert_eq!(body[1].style.fg, Some(t.ink));
        }
        let quote = layout_markdown(&parse_markdown("> Body text.\n"), 40, &t);
        assert_eq!(quote[0].line.spans[1].style.fg, Some(t.ink_secondary));
    }

    #[test]
    fn every_row_of_an_alert_keeps_its_bar_and_its_source_line() {
        let source = "intro\n\n> [!WARNING]\n> A sentence that is long enough to wrap in a narrow pane.\n>\n> - an item that wraps as well, on more than one row\n\nafter\n";
        let lines = layout_markdown(&parse_markdown(source), 24, &theme());
        let texts: Vec<String> = lines.iter().map(text_of).collect();
        let first = texts.iter().position(|l| l.contains("Warning")).unwrap();
        let last = texts.iter().position(|l| l.trim() == "after").unwrap();
        // Everything from the title to the blank line before what follows is in the callout.
        for (i, text) in texts[first..last - 1].iter().enumerate() {
            assert!(text.starts_with('▎'), "row {i}: {text:?} in {texts:#?}");
            assert!(text.trim_end().chars().count() <= 24, "{text:?}");
        }
        assert!(!texts[last - 1].starts_with('▎'));
        // The title stands for the marker line; the text under it for its own lines.
        assert_eq!(lines[first].source_line, 3);
        assert_eq!(lines[first + 1].source_line, 4);
        let item = texts.iter().position(|l| l.contains("• an item")).unwrap();
        assert_eq!(lines[item].source_line, 6);
    }

    #[test]
    fn a_terminal_with_few_colours_gets_alert_marks_in_ascii() {
        use glintdiff_core::markdown::AlertKind;

        let t = TuiTheme::from_core(&Theme::dark(), ColorSupport::Ansi16);
        let source: String = AlertKind::ALL
            .iter()
            .map(|kind| format!("> [!{}]\n> text\n\n", kind.title()))
            .collect();
        let screen: Vec<String> = layout_markdown(&parse_markdown(&source), 40, &t)
            .iter()
            .map(text_of)
            .collect();
        let screen = screen.join("\n");
        for title in [
            "| (i) Note",
            "| (*) Tip",
            "| (!) Important",
            "| /!\\ Warning",
            "| (x) Caution",
        ] {
            assert!(screen.contains(title), "missing {title:?} in\n{screen}");
        }
        assert!(screen.is_ascii(), "{screen}");
        // Without colours at all, the title's word still says the kind.
        let plain = TuiTheme::from_core(&Theme::dark(), ColorSupport::NoColor);
        let lines = layout_markdown(&parse_markdown("> [!CAUTION]\n> text\n"), 40, &plain);
        assert_eq!(text_of(&lines[0]), "| (x) Caution");
    }

    #[test]
    fn an_address_written_out_in_a_file_is_a_link_named_once() {
        let t = theme();
        let lines = layout_markdown(
            &parse_markdown(
                "See https://example.com/a for more, or [here](https://example.com/b).\n",
            ),
            100,
            &t,
        );
        // The address is its own text: it is not written out a second time after itself,
        // as the destination of a link with other text is.
        assert_eq!(
            text_of(&lines[0]),
            "See https://example.com/a for more, or here (https://example.com/b)."
        );
        let drawn = lines[0]
            .line
            .spans
            .iter()
            .find(|span| span.content == "https://example.com/a")
            .expect("the address as one run");
        assert_eq!(drawn.style.fg, Some(t.info));
        assert!(drawn.style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn an_emoji_shortcode_is_its_emoji_and_as_wide_as_it_is_drawn() {
        let lines = render(
            ":rocket: Shipped, `:rocket:` is code\n\n> [!TIP]\n> :bulb: idea\n",
            60,
        );
        assert_eq!(
            lines,
            ["🚀 Shipped, :rocket: is code", "", "▎ ✦ Tip", "▎ 💡 idea"]
        );
        // An emoji is two cells wide: lines wrap where they do with it, not with its name.
        let wrapped = render(&":rocket: ".repeat(8), 20);
        assert_eq!(wrapped, ["🚀 🚀 🚀 🚀 🚀 🚀 🚀", "🚀"]);
    }

    fn render(source: &str, width: u16) -> Vec<String> {
        layout_markdown(&parse_markdown(source), width, &theme())
            .iter()
            .map(|l| {
                l.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn headings_get_rules_and_paragraphs_wrap_at_the_pane_width() {
        let lines = render("# Title\n\nalpha beta gamma delta epsilon\n\n## Next\n", 16);
        assert_eq!(
            lines,
            [
                "Title",
                "═════",
                "",
                "alpha beta gamma",
                "delta epsilon",
                "",
                "Next",
                "────",
            ]
        );
    }

    #[test]
    fn lists_show_markers_task_boxes_and_hanging_indents() {
        let lines = render(
            "- [x] done\n- [ ] todo item that wraps\n- plain\n  1. first\n  2. second\n",
            20,
        );
        assert_eq!(
            lines,
            [
                "[x] done",
                "[ ] todo item that",
                "    wraps",
                "• plain",
                "  1. first",
                "  2. second",
            ]
        );
    }

    #[test]
    fn ordered_lists_align_their_numbers() {
        let source = (1..=10)
            .map(|n| format!("{n}. item"))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = render(&source, 30);
        assert_eq!(lines[0], " 1. item");
        assert_eq!(lines[9], "10. item");
    }

    #[test]
    fn quotes_carry_a_bar_and_code_blocks_keep_their_lines() {
        let lines = render("> quoted text\n\n```rust\nfn main() {}\n```\n", 30);
        assert_eq!(lines[0], "▎ quoted text");
        assert_eq!(lines[2], " fn main() {}");
    }

    #[test]
    fn a_fenced_code_block_is_coloured_in_the_language_it_names() {
        use glintdiff_core::ast::SyntaxTokenKind;

        let t = theme();
        let cases = [
            (
                "```yaml\nname: glintdiff\n```\n",
                "name",
                SyntaxTokenKind::Attribute,
            ),
            (
                "```html\n<p class=\"main\">Hi</p>\n```\n",
                "class",
                SyntaxTokenKind::Attribute,
            ),
            (
                "```json\n{\"name\": \"x\"}\n```\n",
                "\"name\"",
                SyntaxTokenKind::Attribute,
            ),
            (
                "```toml\nname = \"x\"\n```\n",
                "name",
                SyntaxTokenKind::Attribute,
            ),
            (
                "```sql\nSELECT id FROM t\n```\n",
                "SELECT",
                SyntaxTokenKind::Keyword,
            ),
        ];
        for (source, token, kind) in cases {
            let expected = t.syntax_color(kind);
            let lines = layout_markdown(&parse_markdown(source), 40, &t);
            let code = lines
                .iter()
                .find(|line| text_of(line).contains(token))
                .unwrap_or_else(|| panic!("{source:?} lost {token:?}"));
            let coloured = code
                .line
                .spans
                .iter()
                .any(|span| span.content.as_ref() == token && span.style.fg == Some(expected));
            assert!(coloured, "{source:?} does not colour {token:?}");
        }

        // A fence no grammar names keeps its text in the plain colour.
        let attribute = t.syntax_color(SyntaxTokenKind::Attribute);
        let lines = layout_markdown(&parse_markdown("```\nname: glintdiff\n```\n"), 40, &t);
        let code = lines
            .iter()
            .find(|line| text_of(line).contains("name"))
            .expect("the code line");
        assert!(
            code.line
                .spans
                .iter()
                .all(|span| span.style.fg != Some(attribute)),
            "an unnamed fence took a syntax colour"
        );
    }

    #[test]
    fn tables_align_columns_and_shrink_to_fit() {
        let source = "| Name | Size |\n|:-----|-----:|\n| a.png | 12 |\n| b | 3 |\n";
        assert_eq!(
            render(source, 40),
            [
                "Name  │ Size",
                "──────┼─────",
                "a.png │   12",
                "b     │    3"
            ]
        );
    }

    #[test]
    fn a_table_too_wide_for_the_pane_wraps_its_cells() {
        let narrow = render(
            "| Column one | B |\n|---|---|\n| a long cell value | x |\n| y | z |\n",
            14,
        );
        assert_eq!(
            narrow,
            [
                "Column one │ B",
                "───────────┼──",
                "a long     │ x",
                "cell value │",
                "y          │ z",
            ]
        );
        // Every word of every cell is still there.
        let wide = "| Case | Before | After |\n|---|---|---|\n\
                    | Expired session | loops forever | one redirect |\n";
        let lines = render(wide, 30);
        assert!(lines.iter().all(|l| l.width() <= 30), "{lines:?}");
        let text = lines.join(" ");
        for word in ["Expired", "session", "loops", "forever", "one", "redirect"] {
            assert!(text.contains(word), "{word} is missing: {lines:?}");
        }
    }

    #[test]
    fn a_table_with_more_columns_than_fit_is_shown_as_records() {
        let source = "| Alpha | Beta | Gamma | Delta |\n|---|---|---|---|\n\
                      | one long | two long | three long | four long |\n| a | b | c | d |\n";
        assert_eq!(
            render(source, 20),
            [
                "Alpha: one long",
                "Beta: two long",
                "Gamma: three long",
                "Delta: four long",
                "────────",
                "Alpha: a",
                "Beta: b",
                "Gamma: c",
                "Delta: d",
            ]
        );
    }

    #[test]
    fn control_characters_are_not_laid_out_and_links_keep_their_cells() {
        let doc = parse_markdown("[a&#27;b](https://x.example) [c](https://y.example) d&#7;e\n");
        let lines =
            layout_markdown_with(&doc, 40, &theme(), LinkDisplay::Hyperlink, MdSurface::Main);
        let text: String = lines[0]
            .line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(text, "ab c de");
        let links: Vec<(u16, &str, &str)> = lines[0]
            .links
            .iter()
            .map(|l| (l.start, l.text.as_str(), l.url.as_str()))
            .collect();
        assert_eq!(
            links,
            [
                (0, "ab", "https://x.example"),
                (3, "c", "https://y.example")
            ]
        );
    }

    #[test]
    fn a_very_long_word_is_wrapped_without_measuring_it_for_every_row() {
        let word = "x".repeat(200_000);
        let started = std::time::Instant::now();
        let lines = render(&format!("| a | b |\n|---|---|\n| {word} | y |\n"), 30);
        assert!(lines.len() > 200_000 / 30, "{}", lines.len());
        assert!(lines.iter().all(|l| l.width() <= 30));
        // Seconds when every row measured the rest of the word again.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_code_line_longer_than_the_pane_goes_on_below() {
        let lines = render("```\nshort\nabcdefghijklmnopqrstuvwxyz\n```\n", 12);
        assert_eq!(lines, [" short", " abcdefghijk", "↪lmnopqrstuv", "↪wxyz"]);
    }

    #[test]
    fn links_name_their_destination_and_images_their_source() {
        let lines = render(
            "See [the docs](docs/guide.md), <https://example.com> and ![Logo](assets/logo.png).\n",
            200,
        );
        assert_eq!(
            lines,
            [
                "See the docs (docs/guide.md), https://example.com and [image: Logo] (assets/logo.png)."
            ]
        );
    }

    #[test]
    fn every_line_knows_its_source_line() {
        let doc = parse_markdown("# One\n\nBody\n\n```sh\necho a\necho b\n```\n\n- item\n");
        let lines = layout_markdown(&doc, 40, &theme());
        let of = |needle: &str| {
            lines
                .iter()
                .find(|l| l.line.spans.iter().any(|s| s.content.contains(needle)))
                .map(|l| l.source_line)
        };
        assert_eq!(of("One"), Some(1));
        assert_eq!(of("Body"), Some(3));
        assert_eq!(of("echo a"), Some(6));
        assert_eq!(of("echo b"), Some(7));
        assert_eq!(of("item"), Some(10));
    }

    #[test]
    fn a_word_longer_than_the_pane_is_split_not_lost() {
        let lines = render("abcdefghijklmnopqrstuvwxyz0123456789\n", 12);
        assert_eq!(lines, ["abcdefghijkl", "mnopqrstuvwx", "yz0123456789"]);
    }

    #[test]
    fn a_word_keeps_its_punctuation_across_style_changes() {
        // "bold," is one word even though the comma is not bold: with room for "bold" but
        // not for the comma, the whole word moves to the next line.
        assert_eq!(render("aaaaaaa **bold**, x\n", 12), ["aaaaaaa", "bold, x"]);
        // The same for the full stop after a link's destination.
        assert_eq!(
            render("a [link](x.md). End\n", 12),
            ["a link", "(x.md). End"]
        );
    }

    #[test]
    fn hard_breaks_start_a_new_line() {
        assert_eq!(render("one  \ntwo\n", 40), ["one", "two"]);
    }

    fn render_file(source: &str, width: u16) -> Vec<String> {
        layout_markdown(&parse_markdown_file(source), width, &theme())
            .iter()
            .map(|l| l.line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn front_matter_is_a_block_of_key_and_value_rows_above_the_document() {
        let source = "---\nname: verify\ndescription: Use when changes need checking before a \
                      commit or a push.\ntags: [a, b]\n---\n\n# Verify\n\nBody\n";
        let lines = render_file(source, 40);
        assert_eq!(
            lines,
            [
                " name         verify                    ",
                " description  Use when changes need     ",
                "              checking before a commit  ",
                "              or a push.                ",
                " tags         a, b                      ",
                "",
                "Verify",
                "══════",
                "",
                "Body",
            ]
        );
        // Neither the rule nor the heading CommonMark makes of the delimiters.
        assert!(
            lines
                .iter()
                .all(|l| !l.contains('─') && !l.contains("name: verify"))
        );

        // The block is one panel: every row is filled to the pane in the colour of a code
        // block, and belongs to the line of the file its key is on.
        let t = theme();
        let laid_out = layout_markdown(&parse_markdown_file(source), 40, &t);
        for row in &laid_out[..5] {
            assert!(row.line.spans.iter().all(|s| s.style.bg == Some(t.panel)));
            assert_eq!(row.line.width(), 40);
        }
        assert_eq!(
            laid_out.iter().map(|l| l.source_line).collect::<Vec<_>>(),
            [2, 3, 3, 3, 4, 5, 7, 7, 7, 9]
        );
    }

    #[test]
    fn a_long_key_or_a_narrow_pane_puts_the_value_under_its_key() {
        assert_eq!(
            render_file(
                "---\na-very-long-key-name-indeed: value here\nk: v\n---\n",
                30
            ),
            [
                " a-very-long-key-name-indeed  ",
                "    value here                ",
                " k  v                         ",
            ]
        );
        let narrow = render_file(
            "---\nname: verify\ndescription: Use when changes need checking.\n---\n",
            20,
        );
        assert_eq!(
            narrow,
            [
                " name  verify       ",
                " description        ",
                "       Use when     ",
                "       changes need ",
                "       checking.    ",
            ]
        );
        // Nothing is cut off, however narrow the pane.
        for width in 1..24 {
            let text: String = render_file(
                "---\ndescription: Use when changes need checking.\nlist: [one, two]\n---\n",
                width,
            )
            .concat()
            .split_whitespace()
            .collect();
            assert!(
                text.contains("Usewhenchangesneedchecking.") && text.contains("one,two"),
                "width {width}: {text}"
            );
        }
    }

    #[test]
    fn nested_front_matter_is_indented_and_what_was_not_read_is_shown_as_written() {
        let source = "---\nauthor:\n  name: Jane\n  langs: [en, da]\nlinks:\n  - name: Docs\n    \
                      url: https://example.com/docs\n  - name: Code\nmenu:\n  main:\n    \
                      weight: 1\ntext: |\n  one\n\n  two\n---\nBody\n";
        let lines: Vec<String> = render_file(source, 44)
            .iter()
            .map(|l| l.trim_end().to_string())
            .collect();
        assert_eq!(
            lines,
            [
                " author",
                "   name   Jane",
                "   langs  en, da",
                " links",
                "   - name  Docs",
                "     url   https://example.com/docs",
                "   - name  Code",
                " menu",
                "   main:",
                "     weight: 1",
                " text    one",
                "",
                "         two",
                "",
                "Body",
            ]
        );
    }

    #[test]
    fn front_matter_that_is_not_keys_is_shown_as_written_under_its_format() {
        let lines = render_file("---\n- a\n- b: \"c\" # d\n---\nBody\n", 30);
        assert_eq!(
            lines,
            [
                " Front matter · YAML          ",
                " - a                          ",
                " - b: \"c\" # d                 ",
                "",
                "Body",
            ]
        );
        let toml = render_file("+++\n[a.b]\nc = 1\n+++\n", 30);
        assert_eq!(toml[0].trim_end(), " Front matter · TOML");
        assert_eq!(toml[1].trim_end(), " [a.b]");

        // Highlighted, and every line of it is its own line of the file.
        let t = theme();
        let doc = parse_markdown_file("---\n- a\n- b: \"c\" # d\n---\nBody\n");
        let laid_out = layout_markdown(&doc, 30, &t);
        assert_eq!(
            laid_out.iter().map(|l| l.source_line).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        let colours: std::collections::HashSet<_> = laid_out[2]
            .line
            .spans
            .iter()
            .filter(|s| !s.content.trim().is_empty())
            .map(|s| s.style.fg)
            .collect();
        assert!(colours.len() >= 3, "key, string and comment: {colours:?}");

        // A line longer than the pane goes on below it.
        let long = render_file("---\n- abcdefghijklmnopqrstuvwxyz\n---\n", 14);
        assert_eq!(
            long,
            [
                " Front matter ",
                " · YAML       ",
                " - abcdefghij ",
                "↪klmnopqrstuv ",
                "↪wxyz         "
            ]
        );
    }

    #[test]
    fn a_web_address_in_a_front_matter_value_is_a_link_and_nothing_else_is() {
        let source = "---\nhome: see https://example.com/a, [not](a-link.md) **plain**\n\
                      list: [https://b.example, c]\n---\n";
        let doc = parse_markdown_file(source);
        let lines =
            layout_markdown_with(&doc, 80, &theme(), LinkDisplay::Hyperlink, MdSurface::Main);
        let text: String = lines[0]
            .line
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        // The value is text: Markdown in it is not rendered.
        assert_eq!(
            text.trim_end(),
            " home  see https://example.com/a, [not](a-link.md) **plain**"
        );
        assert_eq!(
            lines[0].links,
            [MdLink {
                start: 11,
                text: "https://example.com/a".to_string(),
                url: "https://example.com/a".to_string(),
            }]
        );
        assert_eq!(lines[1].links.len(), 1);
        assert_eq!(
            (lines[1].links[0].start, lines[1].links[0].url.as_str()),
            (7, "https://b.example")
        );
        // Where links are spelled out, an address is not written twice.
        assert_eq!(
            render_file(source, 80)[1].trim_end(),
            " list  https://b.example, c"
        );
    }

    #[test]
    fn a_front_matter_value_keeps_its_spacing() {
        // The indentation of a block scalar and runs of spaces are part of the value.
        let lines: Vec<String> = render_file(
            "---\ntext: |\n  first\n    indented\n      more  here\nq: \"x    y\"\n---\n",
            40,
        )
        .iter()
        .map(|l| l.trim_end().to_string())
        .collect();
        assert_eq!(
            lines,
            [
                " text  first",
                "         indented",
                "           more  here",
                " q     x    y",
            ]
        );
        // A row still breaks between words, and what it breaks at is not drawn.
        let wrapped: Vec<String> = render_file("---\ntext: |\n    one two   three four\n---\n", 24)
            .iter()
            .map(|l| l.trim_end().to_string())
            .collect();
        assert_eq!(wrapped, [" text  one two   three", "       four"]);
        // Indentation wider than the pane does not push the text out of it.
        for width in 8..30 {
            let source = format!("---\nt: |\n  a\n  {}deep\n---\n", " ".repeat(40));
            let rows = render_file(&source, width);
            assert!(
                rows.iter().all(|l| l.width() <= usize::from(width)),
                "{width}: {rows:?}"
            );
            assert!(
                rows.concat().replace(' ', "").contains("deep"),
                "{width}: {rows:?}"
            );
        }
        // Markdown paragraphs are wrapped as they always were: one space between words.
        assert_eq!(render("a    b\n   c\n", 40), ["a b c"]);
    }

    #[test]
    fn a_list_entry_with_a_comma_is_quoted_in_the_line() {
        assert_eq!(
            render_file("---\ntags: [\"a, b\", c, \"\"]\n---\n", 40)[0].trim_end(),
            " tags  \"a, b\", c, \"\""
        );
    }

    #[test]
    fn a_document_without_front_matter_is_laid_out_as_before() {
        for source in [
            "---\n\n# Title\n\n---\n\nBody\n",
            "# Title\n\nBody\n",
            "---\nname: x\n",
        ] {
            assert_eq!(render_file(source, 30), {
                let plain: Vec<String> = layout_markdown(&parse_markdown(source), 30, &theme())
                    .iter()
                    .map(|l| l.line.spans.iter().map(|s| s.content.as_ref()).collect())
                    .collect();
                plain
            });
        }
    }

    #[test]
    fn the_largest_front_matter_is_laid_out_quickly() {
        use glintdiff_core::front_matter::MAX_FRONT_MATTER_BYTES;
        let cap = MAX_FRONT_MATTER_BYTES - 64;
        let started = std::time::Instant::now();
        for body in [
            // One value of one long word, one of many words, one of many addresses.
            format!("a: {}", "x".repeat(cap)),
            format!("a: {}", "word ".repeat(cap / 5)),
            format!("a: {}", "https://example.com/x ".repeat(cap / 22)),
            format!("a: [{}]", "item, ".repeat(cap / 6)),
            format!("a: |\n{}", "  line\n".repeat(cap / 7)),
            // Shown as written: many short lines, and one long one.
            "- item\n".repeat(cap / 7),
            format!("- {}", "y".repeat(cap)),
            // Lines that are highlighted piece by piece: every quote pair is a string. A
            // block over the reading cap is still shown, up to the size of a previewed file.
            format!("- {}", "\"".repeat(1024 * 1024 - 64)),
            "\"".repeat(1024 * 1024 - 64),
            format!("a: {{{}", "\"".repeat(cap)),
            format!("- {}", "'x' # ".repeat(100_000)),
        ] {
            let lines = render_file(&format!("---\n{}\n---\nBody\n", body.trim_end()), 60);
            assert!(lines.len() > 100, "{}", lines.len());
            assert!(lines.iter().all(|l| l.width() <= 60));
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }
}
