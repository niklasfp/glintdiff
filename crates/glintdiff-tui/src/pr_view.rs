//! The PR & Jira tab of the side panel: the review's pull request with its description, checks
//! and threads, then the review's issues, primary first. Every pull request number and issue
//! key is a link ([`crate::links`]), and the pull request, its threads and the issues are rows
//! the cursor can rest on (`AppModel::pr_tab_items`).
//!
//! The description is Markdown from the host. It is prepared once when the review's context
//! is set ([`PrTabState::set_description`]), laid out once per panel width, and drawn by
//! slicing the rows in view out of that layout, so a long description costs nothing per frame.
//! The tab scrolls by rows: `j` / `k` go to the next row the cursor can rest on while it is in
//! view and scroll a row otherwise, which is how a description longer than the panel is read.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use glintdiff_core::description::{Description, parse_prepared};
use glintdiff_core::markdown::{MarkdownDoc, MdBlock, MdBlockKind, MdSpan, plain_text_doc};
use glintdiff_core::providers::{DiscussionEntry, IssueRow, PullRequestInfo};
use glintdiff_core::pull_request::without_pull_request;
use glintdiff_core::references::{IssuePin, LinkResolver};
use glintdiff_core::review_threads::location_label;

use crate::comment_view::{BodyLayout, body_lines, link_display};
use crate::links::{key_span, link_span, linked_spans};
use crate::markdown_view::{
    LinkDisplay, MdLine, MdLink, MdSurface, layout_markdown_with, wrap_spans,
};
use crate::state::{AppModel, FocusPane, InspectorTab, Msg, Overlay, PrTabItem};
use crate::theme::TuiTheme;
use crate::view::{border_track, fill_row, render_scrollbar};

/// What the PR tab keeps between frames: the prepared description, its layout, and where the
/// tab is scrolled to.
#[derive(Debug, Default)]
pub struct PrTabState {
    description: Description,
    /// The description, parsed once when it was set.
    doc: MarkdownDoc,
    /// The description laid out for `laid_out_for`, with a blank row above and below.
    lines: Vec<MdLine>,
    laid_out_for: Option<(u16, LinkDisplay, TuiTheme)>,
    /// First row of the tab in view.
    pub scroll: usize,
    /// The cursor the last frame showed: when it moves, the view follows it.
    shown_cursor: Option<usize>,
    /// The rows of each cursor item, the row count and the rows in view, as last drawn. The
    /// keys that scroll are worked out from these.
    item_rows: Vec<Range<usize>>,
    total_rows: usize,
    viewport: usize,
}

impl PrTabState {
    /// Takes the description to show. Called when the review's context changes, never while
    /// drawing. The reading position is kept: the reviewer may be in the middle of it.
    pub fn set_description(&mut self, description: Description) {
        if description == self.description {
            return;
        }
        self.doc = match &description {
            Description::Empty => MarkdownDoc::default(),
            Description::Markdown(markdown) => parse_prepared(markdown),
            Description::Plain { text, .. } => plain_text_doc(text),
        };
        self.description = description;
        self.lines.clear();
        self.laid_out_for = None;
    }

    pub fn description(&self) -> &Description {
        &self.description
    }

    /// Rows the description takes at the width it was last drawn at.
    pub fn description_rows(&self) -> usize {
        self.lines.len()
    }

    fn lay_out(&mut self, width: u16, links: LinkDisplay, t: &TuiTheme, known: &LinkResolver) {
        let key = (width, links, t.clone());
        if self.laid_out_for.as_ref() == Some(&key) {
            return;
        }
        self.laid_out_for = Some(key);
        self.lines.clear();
        if self.description.is_empty() {
            return;
        }
        let blank = |source_line| MdLine {
            line: Line::default(),
            source_line,
            links: Vec::new(),
        };
        self.lines.push(blank(0));
        if let Description::Plain { note, .. } = &self.description {
            let note = layout_markdown_with(
                &plain_text_doc(note),
                width,
                t,
                LinkDisplay::Spelled,
                MdSurface::Panel,
            );
            for mut line in note {
                for span in &mut line.line.spans {
                    span.style = Style::default().fg(t.warn);
                }
                self.lines.push(line);
            }
            self.lines.push(blank(0));
        }
        // Where destinations are written out, a key is shown alone, as everywhere else in
        // the tab: its address is on the issue's own row.
        let spelled;
        let doc = match links {
            LinkDisplay::Hyperlink => &self.doc,
            LinkDisplay::Spelled => {
                spelled = MarkdownDoc {
                    front_matter: None,
                    blocks: without_key_links(&self.doc.blocks, known),
                };
                &spelled
            }
        };
        self.lines
            .extend(layout_markdown_with(doc, width, t, links, MdSurface::Panel));
        let last = self.lines.last().map_or(0, |l| l.source_line);
        self.lines.push(blank(last));
    }

    fn max_scroll(&self) -> usize {
        self.total_rows.saturating_sub(self.viewport)
    }

    /// Whether every row of `item` is in view.
    fn in_view(&self, item: usize) -> bool {
        self.item_rows.get(item).is_some_and(|rows| {
            rows.start >= self.scroll && rows.end <= self.scroll + self.viewport
        })
    }
}

/// Lets the PR tab handle a movement key before the ordinary reducer does: it scrolls by rows
/// as well as moving its cursor. Returns `true` when the message was consumed.
pub fn intercept(model: &mut AppModel, msg: &Msg) -> bool {
    if model.focus != FocusPane::Inspector
        || model.inspector_tab != InspectorTab::PrAndIssues
        || model.overlay != Overlay::None
        // Not drawn yet: there are no rows to scroll by.
        || model.pr_tab.viewport == 0
    {
        return false;
    }
    let items = model.pr_tab.item_rows.len();
    let cursor = model.inspector_cursor.min(items.saturating_sub(1));
    let tab = &mut model.pr_tab;
    let max_scroll = tab.max_scroll();
    tab.scroll = tab.scroll.min(max_scroll);
    let cursor = match msg {
        Msg::MoveDown => {
            if cursor + 1 < items && tab.in_view(cursor + 1) {
                cursor + 1
            } else if tab.scroll < max_scroll {
                tab.scroll += 1;
                cursor
            } else {
                (cursor + 1).min(items.saturating_sub(1))
            }
        }
        Msg::MoveUp => {
            if cursor > 0 && tab.in_view(cursor - 1) {
                cursor - 1
            } else if tab.scroll > 0 {
                tab.scroll -= 1;
                cursor
            } else {
                cursor.saturating_sub(1)
            }
        }
        Msg::HalfPageDown(step) => {
            if tab.scroll < max_scroll {
                tab.scroll = (tab.scroll + (*step).max(1)).min(max_scroll);
                // The cursor stays in view when anything it can rest on is.
                if tab.in_view(cursor) {
                    cursor
                } else {
                    (cursor..items).find(|i| tab.in_view(*i)).unwrap_or(cursor)
                }
            } else {
                items.saturating_sub(1)
            }
        }
        Msg::HalfPageUp(step) => {
            if tab.scroll > 0 {
                tab.scroll = tab.scroll.saturating_sub((*step).max(1));
                if tab.in_view(cursor) {
                    cursor
                } else {
                    (0..=cursor)
                        .rev()
                        .find(|i| tab.in_view(*i))
                        .unwrap_or(cursor)
                }
            } else {
                0
            }
        }
        Msg::JumpTop => {
            tab.scroll = 0;
            0
        }
        Msg::JumpBottom => {
            tab.scroll = max_scroll;
            items.saturating_sub(1)
        }
        _ => return false,
    };
    if items > 0 {
        model.inspector_cursor = cursor;
        // The view was moved here on purpose: drawing must not move it to the cursor again.
        model.pr_tab.shown_cursor = Some(cursor);
    }
    true
}

/// Draws the tab into `body`, the space below the tab row of the side panel at `area`.
pub fn render_pr_tab(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect, body: Rect) {
    let t = model.tui_theme.clone();
    let active = model.focus == FocusPane::Inspector;
    let viewport = usize::from(body.height);

    // One column of room on each side of the description.
    let text_width = body.width.saturating_sub(2).max(1);
    let links = if model.links.enabled {
        LinkDisplay::Hyperlink
    } else {
        LinkDisplay::Spelled
    };
    model
        .pr_tab
        .lay_out(text_width, links, &t, &model.external.links);

    let mut rows = tab_rows(model, active, body.width);
    let description_rows = model.pr_tab.lines.len();
    let description = rows.description_at..rows.description_at + description_rows;
    for range in &mut rows.items {
        if range.start >= rows.description_at {
            range.start += description_rows;
            range.end += description_rows;
        }
    }
    // Where a row of the tab is drawn, counting the description's rows above it.
    let shifted = |row: usize| {
        if row >= rows.description_at {
            row + description_rows
        } else {
            row
        }
    };
    let markdown_rows: std::collections::HashSet<usize> =
        rows.foreign.iter().map(|&row| shifted(row)).collect();
    let markdown_links: Vec<(usize, u16, MdLink)> = rows
        .links
        .iter()
        .map(|(row, start, link)| (shifted(*row), *start, link.clone()))
        .collect();
    let total = rows.lines.len() + description_rows;

    let cursor = model.inspector_cursor;
    let tab = &mut model.pr_tab;
    tab.item_rows = rows.items;
    tab.total_rows = total;
    tab.viewport = viewport;
    if active && tab.shown_cursor != Some(cursor) {
        // The cursor moved without scrolling: bring all of its rows into view.
        if let Some(item) = tab.item_rows.get(cursor) {
            if item.end > tab.scroll + viewport {
                tab.scroll = item.end.saturating_sub(viewport);
            }
            tab.scroll = tab.scroll.min(item.start);
        }
        tab.shown_cursor = Some(cursor);
    }
    tab.scroll = tab.scroll.min(tab.max_scroll());
    let scroll = tab.scroll;
    if viewport == 0 {
        return;
    }

    let mut visible: Vec<Line<'static>> = Vec::with_capacity(viewport);
    for row in scroll..(scroll + viewport).min(total) {
        let y = body.y + (row - scroll) as u16;
        if let Some(item) = model.pr_tab.item_rows.iter().position(|r| r.contains(&row)) {
            model
                .hits
                .add_row(body, y, 1, crate::mouse::Hit::SideRow(item));
        }
        if markdown_rows.contains(&row) {
            // A review thread's body: its links are placed where they were drawn, and its
            // other underlined text is the writer's.
            for (_, start, link) in markdown_links.iter().filter(|(at, ..)| *at == row) {
                model
                    .links
                    .place(body.x.saturating_add(*start), y, &link.text, &link.url);
            }
            model.links.mark_foreign(Rect {
                y,
                height: 1,
                ..body
            });
        }
        if row < description.start {
            visible.push(rows.lines[row].clone());
        } else if row >= description.end {
            visible.push(rows.lines[row - description_rows].clone());
        } else {
            let line = &model.pr_tab.lines[row - description.start];
            for link in &line.links {
                let x = body.x.saturating_add(1).saturating_add(link.start);
                model.links.place(x, y, &link.text, &link.url);
            }
            let mut spans = vec![Span::raw(" ")];
            spans.extend(line.line.spans.iter().cloned());
            visible.push(Line::from(spans));
        }
    }
    // The description's underlined text is the host's: only the links placed above count.
    let shown_from = description.start.max(scroll);
    let shown_to = description.end.min(scroll + viewport);
    if shown_from < shown_to {
        model.links.mark_foreign(Rect {
            y: body.y + (shown_from - scroll) as u16,
            height: (shown_to - shown_from) as u16,
            ..body
        });
    }

    frame.render_widget(Paragraph::new(visible).style(t.panel_style()), body);
    render_scrollbar(
        frame,
        &t,
        border_track(area, body),
        t.border_style(active),
        total,
        viewport,
        scroll,
    );
}

/// `blocks` with the links taken off the references the resolver links itself: their text
/// stays, and what they point to is not written out after every one of them.
pub(crate) fn without_key_links(blocks: &[MdBlock], known: &LinkResolver) -> Vec<MdBlock> {
    let spans = |spans: &[MdSpan]| -> Vec<MdSpan> {
        spans
            .iter()
            .map(|span| {
                let is_key = span
                    .link
                    .as_deref()
                    .is_some_and(|url| known.resolve_key(&span.text).url.as_deref() == Some(url));
                MdSpan {
                    link: span.link.clone().filter(|_| !is_key),
                    ..span.clone()
                }
            })
            .collect()
    };
    blocks
        .iter()
        .map(|block| MdBlock {
            line: block.line,
            kind: match &block.kind {
                MdBlockKind::Heading { level, text } => MdBlockKind::Heading {
                    level: *level,
                    text: spans(text),
                },
                MdBlockKind::Paragraph { text } => MdBlockKind::Paragraph { text: spans(text) },
                MdBlockKind::List { start, items } => MdBlockKind::List {
                    start: *start,
                    items: items
                        .iter()
                        .map(|item| glintdiff_core::markdown::MdListItem {
                            checked: item.checked,
                            blocks: without_key_links(&item.blocks, known),
                        })
                        .collect(),
                },
                MdBlockKind::Quote { alert, blocks } => MdBlockKind::Quote {
                    alert: *alert,
                    blocks: without_key_links(blocks, known),
                },
                MdBlockKind::Table { aligns, head, rows } => MdBlockKind::Table {
                    aligns: aligns.clone(),
                    head: head.iter().map(|cell| spans(cell)).collect(),
                    rows: rows
                        .iter()
                        .map(|row| row.iter().map(|cell| spans(cell)).collect())
                        .collect(),
                },
                other @ (MdBlockKind::CodeBlock { .. }
                | MdBlockKind::Rule
                | MdBlockKind::Html { .. }) => other.clone(),
            },
        })
        .collect()
}

/// Cells the body of a review thread's comment is indented by.
const THREAD_BODY_INDENT: usize = 4;

/// The rows of the tab without the description, which goes in at `description_at`.
struct TabRows {
    lines: Vec<Line<'static>>,
    description_at: usize,
    /// The rows of each cursor item, in the order of `AppModel::pr_tab_items`.
    items: Vec<Range<usize>>,
    /// The links on rows of Markdown (the bodies of review threads): the row, the cell the
    /// link starts at, and the link.
    links: Vec<(usize, u16, MdLink)>,
    /// Rows of Markdown, whose underlined text is the writer's.
    foreign: Vec<usize>,
}

fn tab_rows(model: &AppModel, active: bool, width: u16) -> TabRows {
    let t = &model.tui_theme;
    let items = model.pr_tab_items();
    let cursor_item = active
        .then(|| items.get(model.inspector_cursor).copied())
        .flatten();
    let mut out = Rows {
        lines: Vec::new(),
        items: Vec::new(),
        description_at: 0,
        cursor_item,
        cursor_style: t.cursor_style(),
        width,
        links: Vec::new(),
        foreign: Vec::new(),
    };

    if model.syncing_external {
        let said = glintdiff_core::activity::Activity::syncing_context().text();
        out.plain(
            &format!(" {} {said}", model.spin.glyph()),
            Style::default().fg(t.info),
        );
    }

    match &model.external.pull_request {
        Some(pr) => pull_request_lines(model, pr, &mut out),
        None => out.plain(
            match without_pull_request(&model.context, &model.target) {
                Some(_) => " Only a local branch has its PR looked up",
                None => " No cached PR (press S to sync GitHub)",
            },
            Style::default().fg(t.muted),
        ),
    }

    out.push(Line::raw(""));
    let rows = model.external.issue_rows();
    if rows.is_empty() {
        out.plain(
            " No issue references in branch, commits or PR",
            Style::default().fg(t.muted),
        );
    }
    if model.external.issue_pin == IssuePin::Cleared {
        out.plain(
            " No primary issue (cleared by you; - deduces it again)",
            Style::default().fg(t.warn),
        );
    }
    let related = rows.iter().filter(|r| !r.primary).count();
    for (idx, row) in rows.iter().enumerate() {
        let heading = Style::default()
            .fg(t.ink_secondary)
            .add_modifier(Modifier::BOLD);
        if row.primary {
            out.plain(" Primary issue", heading);
        } else if idx == rows.len() - related {
            out.plain(&format!(" Related ({related})"), heading);
        }
        issue_lines(model, row, PrTabItem::Issue(idx), &mut out);
    }
    if !rows.is_empty() {
        if rows.iter().all(|r| r.details.is_none()) && !model.syncing_external {
            out.plain(
                " (S: fetch titles and states)",
                Style::default().fg(t.muted),
            );
        }
        out.plain(
            " (Enter: open · y: copy link · *: pin · -: no issue)",
            Style::default().fg(t.muted),
        );
    }

    TabRows {
        lines: out.lines,
        description_at: out.description_at,
        items: out.items,
        links: out.links,
        foreign: out.foreign,
    }
}

struct Rows {
    /// Rows as they are drawn: every line is wrapped to the panel when it is added.
    lines: Vec<Line<'static>>,
    items: Vec<Range<usize>>,
    description_at: usize,
    cursor_item: Option<PrTabItem>,
    cursor_style: Style,
    width: u16,
    links: Vec<(usize, u16, MdLink)>,
    foreign: Vec<usize>,
}

impl Rows {
    fn plain(&mut self, text: &str, style: Style) {
        self.push(Line::styled(text.to_string(), style));
    }

    fn push(&mut self, line: Line<'static>) {
        self.lines.extend(wrap_line(line, self.width));
    }

    /// Adds the row of `item`, highlighted when the cursor is on it.
    fn item(&mut self, line: Line<'static>, item: PrTabItem) {
        let start = self.lines.len();
        let on_cursor = self.cursor_item == Some(item);
        for row in wrap_line(line, self.width) {
            self.lines.push(if on_cursor {
                fill_row(row, self.cursor_style, self.width)
            } else {
                row
            });
        }
        self.items.push(start..self.lines.len());
    }

    /// Adds `lines`, Markdown laid out `indent` cells in, to the rows of the item added last.
    fn item_text(&mut self, lines: &[MdLine], indent: usize, item: PrTabItem) {
        let on_cursor = self.cursor_item == Some(item);
        for laid_out in lines {
            let row = self.lines.len();
            for link in &laid_out.links {
                let start = (indent as u16).saturating_add(link.start);
                self.links.push((row, start, link.clone()));
            }
            self.foreign.push(row);
            let mut spans = vec![Span::raw(" ".repeat(indent))];
            spans.extend(laid_out.line.spans.iter().cloned());
            let line = Line::from(spans);
            self.lines.push(if on_cursor {
                fill_row(line, self.cursor_style, self.width)
            } else {
                line
            });
        }
        if let Some(rows) = self.items.last_mut() {
            rows.end = self.lines.len();
        }
    }
}

/// Word-wraps `line` to `width` cells. Rows after the first are indented like the first, so
/// an indented entry stays under its own start.
fn wrap_line(line: Line<'static>, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    if line.width() <= width {
        return vec![line];
    }
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let indent = text.len() - text.trim_start_matches(' ').len();
    // Deep indentation in a narrow panel must leave room for the text itself.
    let indent = indent.min(width / 2);
    let style = line.style;
    wrap_spans(line.spans, width - indent)
        .into_iter()
        .map(|row| {
            let mut spans = vec![Span::raw(" ".repeat(indent))];
            spans.extend(row);
            Line::from(spans).style(style)
        })
        .collect()
}

fn pull_request_lines(model: &AppModel, pr: &PullRequestInfo, out: &mut Rows) {
    let t = &model.tui_theme;
    out.item(
        Line::from(vec![
            Span::raw(" "),
            link_span(
                model,
                format!("PR #{}", pr.number),
                &pr.url,
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                format!("[{}]", pr.state.to_uppercase()),
                Style::default().fg(t.good),
            ),
        ]),
        PrTabItem::PullRequest,
    );
    let mut title = vec![Span::raw(" ")];
    title.extend(linked_spans(model, &pr.title, Style::default().fg(t.ink)));
    out.push(Line::from(title));
    out.plain(
        &format!(" {} <- {}", pr.base_ref, pr.head_ref),
        Style::default().fg(t.muted),
    );
    out.plain(
        " (S: sync · P: publish review)",
        Style::default().fg(t.muted),
    );

    // The description is laid out apart from these rows and drawn here.
    out.description_at = out.lines.len();

    if !pr.checks.is_empty() {
        out.plain(
            &format!(" Checks ({}):", pr.checks.len()),
            Style::default()
                .fg(t.ink_secondary)
                .add_modifier(Modifier::BOLD),
        );
        for chk in &pr.checks {
            let color = match chk.badge() {
                "✓" => t.good,
                "✗" => t.crit,
                "◔" => t.warn,
                _ => t.muted,
            };
            let concl = chk.conclusion.as_deref().unwrap_or(chk.status.as_str());
            out.push(Line::from(vec![
                Span::styled(format!("  {} ", chk.badge()), Style::default().fg(color)),
                Span::styled(chk.name.clone(), Style::default().fg(t.ink)),
                Span::styled(format!(" ({concl})"), Style::default().fg(t.muted)),
            ]));
        }
    }

    // What of the discussion could not be read, or was cut off, before what was read.
    for note in pr.discussion.notes() {
        out.plain(&format!(" {note}"), Style::default().fg(t.warn));
    }

    let body_layout = |out: &Rows, indent: usize| BodyLayout {
        width: out.width.saturating_sub(indent as u16 + 1).max(1),
        links: link_display(model.links.enabled),
        surface: MdSurface::Panel,
        theme: t,
        known: &model.external.links,
    };

    if !pr.threads.is_empty() {
        out.plain(
            &format!(" PR Threads ({}):", pr.threads.len()),
            Style::default()
                .fg(t.ink_secondary)
                .add_modifier(Modifier::BOLD),
        );
        for (idx, th) in pr.threads.iter().enumerate() {
            let first = th.comments.first();
            let mut head = vec![
                Span::styled(
                    if th.is_resolved { "  ✓ " } else { "  ● " },
                    Style::default().fg(if th.is_resolved { t.good } else { t.warn }),
                ),
                Span::styled(location_label(th), Style::default().fg(t.info)),
            ];
            if let Some(c) = first {
                head.push(Span::styled(
                    format!("  @{}", c.author),
                    Style::default()
                        .fg(t.ink_secondary)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            let more = th.comments.len().saturating_sub(1);
            if more > 0 {
                head.push(Span::styled(
                    format!("  +{more} {}", if more == 1 { "reply" } else { "replies" }),
                    Style::default().fg(t.muted),
                ));
            }
            out.item(Line::from(head), PrTabItem::Thread(idx));
            // The first comment of the thread, as Markdown under its author.
            if let Some(c) = first {
                let lines = body_lines(
                    &model.comment_bodies,
                    &c.body,
                    body_layout(out, THREAD_BODY_INDENT),
                );
                out.item_text(&lines, THREAD_BODY_INDENT, PrTabItem::Thread(idx));
            }
        }
    }

    // The reviews' summaries and the comments on the conversation, oldest first.
    let entries = pr.discussion_entries();
    if !entries.is_empty() {
        out.plain(
            &format!(" Discussion ({}):", entries.len()),
            Style::default()
                .fg(t.ink_secondary)
                .add_modifier(Modifier::BOLD),
        );
        for (idx, entry) in entries.iter().enumerate() {
            let review = matches!(entry, DiscussionEntry::Review(_));
            out.item(
                Line::from(vec![
                    Span::styled(
                        if review { "  ◆ " } else { "  ○ " },
                        Style::default().fg(t.info),
                    ),
                    Span::styled(
                        format!("@{}", entry.author()),
                        Style::default()
                            .fg(t.ink_secondary)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" {} · {}", entry.phrase(), model.clock.short(entry.at())),
                        Style::default().fg(t.muted),
                    ),
                ]),
                PrTabItem::Discussion(idx),
            );
            if !entry.body().trim().is_empty() {
                let lines = body_lines(
                    &model.comment_bodies,
                    entry.body(),
                    body_layout(out, THREAD_BODY_INDENT),
                );
                out.item_text(&lines, THREAD_BODY_INDENT, PrTabItem::Discussion(idx));
            }
        }
    }
}

fn issue_lines(model: &AppModel, row: &IssueRow<'_>, item: PrTabItem, out: &mut Rows) {
    let t = &model.tui_theme;
    let mut head = vec![
        Span::raw(if row.pinned { " ★ " } else { "   " }),
        key_span(
            model,
            row.key,
            row.url,
            Style::default()
                .fg(t.accent_secondary)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(issue) = row.details {
        head.push(Span::styled(
            format!(" [{}]", issue.state.label()),
            Style::default().fg(t.warn),
        ));
        if let Some(kind) = issue.kind_badge() {
            head.push(Span::styled(
                format!(" {kind}"),
                Style::default().fg(t.muted),
            ));
        }
    }
    out.item(Line::from(head), item);

    if let Some(issue) = row.details {
        let mut title = vec![Span::raw("   ")];
        title.extend(linked_spans(
            model,
            &issue.title,
            Style::default().fg(t.ink),
        ));
        out.push(Line::from(title));
    }
    let origin = if row.url.is_some() {
        row.origin.clone()
    } else {
        format!("{} · no link", row.origin)
    };
    out.plain(&format!("   {origin}"), Style::default().fg(t.muted));

    let Some(issue) = row.details else { return };
    if let Some(ref ac) = issue.acceptance_criteria_md {
        for ac_line in ac.lines().take(3) {
            out.plain(
                &format!("    {ac_line}"),
                Style::default().fg(t.ink_secondary),
            );
        }
    } else if !issue.description_md.is_empty() {
        for d_line in issue.description_md.lines().take(2) {
            out.plain(
                &format!("    {d_line}"),
                Style::default().fg(t.ink_secondary),
            );
        }
    }
    for doc in &issue.linked_docs {
        out.push(Line::from(vec![
            Span::styled("    Doc: ", Style::default().fg(t.info)),
            link_span(model, doc.title.clone(), &doc.url, Style::default()),
        ]));
        if let Some(ref ex) = doc.excerpt_md {
            let cut: String = ex.chars().take(120).collect();
            out.plain(&format!("     {cut}"), Style::default().fg(t.muted));
        }
    }
}
