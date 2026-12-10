//! The details of the Review Queue's selected pull request in the terminal: the pane beside
//! the rows on a wide terminal, or below them on a narrow one.
//!
//! What the pane says comes from `glintdiff_core::review_queue::detail::DetailView`, which the
//! desktop app draws from too; this module only lays it out. The description is Markdown from
//! the host, prepared by core: it is parsed once when the selected pull request's description
//! changes ([`DetailPane::set_description`]) and laid out once per width, so a frame only
//! slices the rows in view out of that layout.

use std::cell::{Cell, RefCell};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use glintdiff_core::comment_time::Clock;
use glintdiff_core::description::{Description, parse_prepared};
use glintdiff_core::issues::StateCategory;
use glintdiff_core::markdown::{MarkdownDoc, plain_text_doc};
use glintdiff_core::review_queue::detail::{CheckOutcome, DetailStatus, DetailView};
use glintdiff_core::review_queue::text::{clipped_line, one_line};

use crate::activity_view::Spin;
use crate::links::{LinkState, is_safe_url, link_style};
use crate::markdown_view::{LinkDisplay, MdLine, MdSurface, layout_markdown_with};
use crate::theme::TuiTheme;
use crate::view::{border_track, render_scrollbar, wrap_words};

/// What a description's layout depends on: the width, how links show, and the theme.
type LayoutKey = (u16, LinkDisplay, TuiTheme);

/// The description of the pull request shown, its layout, and where the pane is scrolled to.
#[derive(Debug, Default)]
pub struct DetailPane {
    description: Description,
    /// The description, parsed once when it was set.
    doc: MarkdownDoc,
    /// The description laid out for a width, a way of showing links and a theme.
    layout: RefCell<Option<(LayoutKey, Vec<MdLine>)>>,
    /// The first row in view.
    scroll: Cell<usize>,
    /// Rows the last frame had room for, and the most it could be scrolled, for the keys.
    page: Cell<usize>,
    max_scroll: Cell<usize>,
}

impl DetailPane {
    /// Takes the description to show. Called when the details change, never while drawing.
    pub fn set_description(&mut self, description: &Description) {
        if *description == self.description {
            return;
        }
        self.doc = match description {
            Description::Empty => MarkdownDoc::default(),
            Description::Markdown(markdown) => parse_prepared(markdown),
            Description::Plain { text, .. } => plain_text_doc(text),
        };
        self.description = description.clone();
        self.layout.replace(None);
    }

    /// Back to the top, for another pull request.
    pub fn to_top(&self) {
        self.scroll.set(0);
    }

    /// Scrolls by `delta` rows, within what the last frame drew.
    pub fn scroll_by(&self, delta: isize) {
        let next = self.scroll.get().saturating_add_signed(delta);
        self.scroll.set(next.min(self.max_scroll.get()));
    }

    /// Rows a page key moves.
    pub fn page(&self) -> usize {
        self.page.get().max(1)
    }

    /// To the last row.
    pub fn to_bottom(&self) {
        self.scroll.set(self.max_scroll.get());
    }

    /// The first row in view.
    pub fn scroll(&self) -> usize {
        self.scroll.get()
    }

    /// The description laid out at `width`, laid out again only when that or the theme
    /// changed.
    fn laid_out(
        &self,
        width: u16,
        links: LinkDisplay,
        t: &TuiTheme,
    ) -> std::cell::Ref<'_, [MdLine]> {
        let key = (width, links, t.clone());
        let stale = self
            .layout
            .borrow()
            .as_ref()
            .is_none_or(|(laid_for, _)| *laid_for != key);
        if stale {
            let mut lines = Vec::new();
            if let Description::Plain { note, .. } = &self.description {
                for mut line in layout_markdown_with(
                    &plain_text_doc(note),
                    width,
                    t,
                    LinkDisplay::Spelled,
                    MdSurface::Panel,
                ) {
                    for span in &mut line.line.spans {
                        span.style = Style::default().fg(t.warn);
                    }
                    lines.push(line);
                }
            }
            if !self.description.is_empty() {
                lines.extend(layout_markdown_with(
                    &self.doc,
                    width,
                    t,
                    links,
                    MdSurface::Panel,
                ));
            }
            self.layout.replace(Some((key, lines)));
        }
        std::cell::Ref::map(self.layout.borrow(), |layout| {
            layout
                .as_ref()
                .map_or(&[][..], |(_, lines)| lines.as_slice())
        })
    }
}

/// A link on a row of the pane: its first cell from the row's start, its text and address.
struct RowLink {
    row: usize,
    x: u16,
    text: String,
    url: String,
}

/// The pane's rows above the description, built per frame: a few dozen at most.
struct Rows<'a> {
    lines: Vec<Line<'static>>,
    links: Vec<RowLink>,
    width: usize,
    t: &'a TuiTheme,
    hyperlinks: bool,
}

impl Rows<'_> {
    fn push(&mut self, line: Line<'static>) {
        self.lines.push(line);
    }

    fn blank(&mut self) {
        self.lines.push(Line::default());
    }

    /// `text` wrapped to the pane, each line in `style`, the first after `lead`.
    fn wrapped(&mut self, lead: &str, text: &str, style: Style) {
        let indent = " ".repeat(lead.width());
        let room = self.width.saturating_sub(lead.width()).max(8);
        for (i, chunk) in wrap_words(text, room).into_iter().enumerate() {
            let prefix = if i == 0 {
                lead.to_string()
            } else {
                indent.clone()
            };
            self.lines.push(Line::from(vec![
                Span::styled(prefix, Style::default().fg(self.t.muted)),
                Span::styled(chunk, style),
            ]));
        }
    }

    fn heading(&mut self, label: &'static str) {
        self.blank();
        self.lines.push(Line::styled(
            label,
            Style::default()
                .fg(self.t.muted)
                .add_modifier(Modifier::BOLD),
        ));
    }

    /// A span that links to `url` where the terminal shows links: it is placed on the cells
    /// it is drawn on. Elsewhere it is plain text.
    fn link(
        &mut self,
        spans: &mut Vec<Span<'static>>,
        text: String,
        url: Option<&str>,
        base: Style,
    ) {
        // A link the pane's edge would cut is cut here, so its cells still read as its text.
        let x: usize = spans.iter().map(|span| span.content.width()).sum();
        let text = fit(&text, self.width.saturating_sub(x));
        // A link cut down to its `…` alone says nothing of where it goes: it stays text.
        let readable = !text.is_empty() && text != "…";
        match url.filter(|url| self.hyperlinks && is_safe_url(url) && readable) {
            Some(url) => {
                self.links.push(RowLink {
                    row: self.lines.len(),
                    x: u16::try_from(x).unwrap_or(u16::MAX),
                    text: text.clone(),
                    url: url.to_string(),
                });
                spans.push(Span::styled(text, link_style(self.t, base)));
            }
            None => spans.push(Span::styled(text, base)),
        }
    }
}

/// `text` cut to `room` cells, with `…` where it was cut.
fn fit(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_string();
    }
    if room == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w + 1 > room {
            break;
        }
        used += w;
        out.push(ch);
    }
    out.push('…');
    out
}

fn state_color(category: StateCategory, t: &TuiTheme) -> ratatui::style::Color {
    match category {
        StateCategory::Open | StateCategory::Started => t.good,
        StateCategory::Done => t.accent,
        StateCategory::Canceled => t.crit,
        StateCategory::Unknown => t.muted,
    }
}

/// The rows above the description.
fn head_rows(rows: &mut Rows<'_>, detail: &DetailView, clock: &Clock, spin: Spin) {
    let t = rows.t;
    let mut first = vec![];
    rows.link(
        &mut first,
        one_line(&detail.label),
        Some(&detail.url),
        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
    );
    first.push(Span::raw("  "));
    first.push(Span::styled(
        one_line(detail.state.label()),
        Style::default().fg(state_color(detail.state.category, t)),
    ));
    rows.push(Line::from(first));
    rows.wrapped(
        "",
        &clipped_line(&detail.title, 200),
        Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
    );
    rows.wrapped(
        "",
        &format!(
            "@{} · {} · updated {}",
            clipped_line(&detail.author, 40),
            clipped_line(&detail.branches, 120),
            clock.short(detail.updated_at)
        ),
        Style::default().fg(t.ink_secondary),
    );
    if let Some(sentence) = detail.status_sentence() {
        let (lead, color) = match detail.status {
            DetailStatus::Loading | DetailStatus::Refreshing => {
                (format!("{} ", spin.glyph()), t.info)
            }
            DetailStatus::Outdated(_) | DetailStatus::Unavailable(_) => ("! ".to_string(), t.warn),
            DetailStatus::Loaded => (String::new(), t.muted),
        };
        rows.wrapped(&lead, &sentence, Style::default().fg(color));
    }

    rows.blank();
    let label = |text: &'static str| format!("{text:<9}");
    let facts: [(&'static str, &str); 4] = [
        ("Why you", &detail.why),
        ("Size", &detail.size),
        ("Checks", &detail.checks),
        ("Threads", &detail.threads),
    ];
    for (name, value) in facts {
        if !value.is_empty() {
            rows.wrapped(&label(name), &one_line(value), Style::default().fg(t.ink));
        }
    }
    if let Some(local) = &detail.local {
        rows.wrapped(&label("Here"), &one_line(local), Style::default().fg(t.ink));
    }
    if !detail.labels.is_empty() {
        let labels: Vec<String> = detail.labels.iter().map(|l| one_line(l)).collect();
        rows.wrapped(
            &label("Labels"),
            &labels.join(", "),
            Style::default().fg(t.ink),
        );
    }

    if detail.decision.is_some() || !detail.reviewers.is_empty() {
        rows.heading("REVIEWS");
        if let Some(decision) = detail.decision {
            rows.wrapped("", decision, Style::default().fg(t.ink));
        }
        for reviewer in &detail.reviewers {
            rows.wrapped(
                &format!("{}  ", clipped_line(&reviewer.name, 40)),
                &reviewer.status,
                Style::default().fg(t.muted),
            );
        }
    }

    if !detail.check_lines.is_empty() {
        rows.heading("CHECKS");
        for check in &detail.check_lines {
            let (glyph, color) = match check.outcome {
                CheckOutcome::Passed => ("✓ ", t.good),
                CheckOutcome::Failed => ("✗ ", t.crit),
                CheckOutcome::Pending => ("• ", t.warn),
                CheckOutcome::Neutral => ("– ", t.muted),
            };
            rows.push(Line::from(vec![
                Span::styled(glyph, Style::default().fg(color)),
                Span::styled(
                    clipped_line(&check.name, rows.width.saturating_sub(2)),
                    Style::default().fg(t.ink),
                ),
            ]));
        }
    }

    if !detail.linked_issues.is_empty() {
        rows.heading("ISSUES");
        for issue in &detail.linked_issues {
            let mut spans = vec![Span::styled(
                format!("{} ", one_line(&issue.badge)),
                Style::default().fg(t.muted),
            )];
            rows.link(
                &mut spans,
                one_line(&issue.display_key),
                issue.url.as_deref(),
                Style::default().fg(t.ink),
            );
            if let Some(state) = &issue.state {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    one_line(state.label()),
                    Style::default().fg(state_color(state.category, t)),
                ));
            }
            let used: usize = spans.iter().map(|span| span.content.width()).sum();
            if let Some(title) = &issue.title {
                let room = rows.width.saturating_sub(used + 2);
                if room > 4 {
                    spans.push(Span::raw("  "));
                    spans.push(Span::styled(
                        clipped_line(title, room),
                        Style::default().fg(t.ink_secondary),
                    ));
                }
            }
            rows.push(Line::from(spans));
            if !issue.origin.is_empty() {
                rows.wrapped("   ", &issue.origin, Style::default().fg(t.muted));
            }
        }
    }

    for note in &detail.notes {
        rows.blank();
        rows.wrapped("", note, Style::default().fg(t.muted));
    }
    if !detail.description.is_empty() {
        rows.heading("DESCRIPTION");
    }
}

/// Draws the details of `detail` in `area`, scrolled to where `pane` is. `links` is where the
/// terminal's links are kept, while it shows them; without it, a link's address is written out.
/// `track` is the column the scroll bar is drawn on.
#[allow(clippy::too_many_arguments)]
pub fn render(
    detail: &DetailView,
    pane: &DetailPane,
    clock: &Clock,
    spin: Spin,
    t: &TuiTheme,
    links: Option<&LinkState>,
    focused: bool,
    frame: &mut Frame<'_>,
    area: Rect,
    block_area: Rect,
) {
    if area.width < 8 || area.height == 0 {
        return;
    }
    // One column of room on each side.
    let body = Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(2),
        ..area
    };
    let width = usize::from(body.width);
    let mut rows = Rows {
        lines: Vec::new(),
        links: Vec::new(),
        width,
        t,
        hyperlinks: links.is_some(),
    };
    head_rows(&mut rows, detail, clock, spin);
    let display = if links.is_some() {
        LinkDisplay::Hyperlink
    } else {
        LinkDisplay::Spelled
    };
    let description = pane.laid_out(body.width, display, t);
    let head = rows.lines.len();
    let total = head + description.len();
    let viewport = usize::from(body.height);
    let max_scroll = total.saturating_sub(viewport);
    pane.max_scroll.set(max_scroll);
    pane.page.set(viewport.saturating_sub(1).max(1));
    let scroll = pane.scroll.get().min(max_scroll);
    pane.scroll.set(scroll);

    let mut visible: Vec<Line<'static>> = Vec::with_capacity(viewport);
    for row in scroll..(scroll + viewport).min(total) {
        let y = body.y + u16::try_from(row - scroll).unwrap_or(u16::MAX);
        if row < head {
            if let Some(links) = links {
                for link in rows.links.iter().filter(|link| link.row == row) {
                    links.place(body.x.saturating_add(link.x), y, &link.text, &link.url);
                }
            }
            visible.push(rows.lines[row].clone());
        } else {
            let line = &description[row - head];
            if let Some(links) = links {
                for link in &line.links {
                    links.place(body.x.saturating_add(link.start), y, &link.text, &link.url);
                }
            }
            visible.push(line.line.clone());
        }
    }
    // Every link of the pane is placed above: none of its text may be taken for a link the
    // review underneath registered by its text, which can name another repository's issue.
    if let Some(links) = links {
        links.mark_foreign(body);
    }
    frame.render_widget(Paragraph::new(visible).style(t.surface_style()), body);
    let border = if focused {
        Style::default().fg(t.border_focus)
    } else {
        Style::default().fg(t.border)
    };
    render_scrollbar(
        frame,
        t,
        border_track(block_area, area),
        border,
        total,
        viewport,
        scroll,
    );
}
