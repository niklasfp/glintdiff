//! The preview card of an issue or pull request link in the terminal.
//!
//! The pointer resting on a link of the frame (while the terminal gives GlintDiff the mouse),
//! or `K` on the pull request or an issue of the `PR & Jira` tab, shows a card with what is
//! known about it. What the card holds, when its details are fetched and what is kept comes
//! from `glintdiff-core::link_preview`, which the desktop app draws from too; this module only
//! finds the link and draws the box. The details are fetched on a thread of their own, never
//! on the event loop.

use std::time::Instant;

use glintdiff_core::autolinks::template_host;
use glintdiff_core::link_preview::{
    CardBody, LinkCardFetches, LinkPreviews, LinkTarget, PreviewCard, StateTone, local_card,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::state::{AppModel, InspectorTab, Overlay};
use crate::theme::TuiTheme;
use glintdiff_core::focus::FocusPane;

/// The widest a card is drawn, in columns.
const CARD_WIDTH: u16 = 64;
/// The most lines of a title, and of an excerpt.
const TITLE_LINES: usize = 2;
const EXCERPT_LINES: usize = 3;

/// The card of the TUI: the link it is for, where it is on screen, and the fetches on their
/// way.
#[derive(Debug, Default)]
pub struct LinkCardState {
    pub previews: LinkPreviews,
    /// The cell the card is anchored to: the first cell of its link.
    pub at: Option<(u16, u16)>,
    pub fetches: LinkCardFetches,
    /// The card was asked for with `K`, not by the pointer: moving the mouse over text
    /// leaves it up, and only another link replaces it.
    pub peeked: bool,
}

/// The card target of the link to `url`, as the review's links and settings read it.
pub fn target_for(model: &AppModel, url: &str) -> Option<LinkTarget> {
    let jira_host = model
        .config
        .atlassian
        .base_url
        .as_deref()
        .and_then(template_host);
    LinkTarget::from_url(
        url,
        &model.external.links,
        jira_host.as_deref(),
        model.config.github.host.as_deref(),
    )
}

/// The link of the frame on the cell `(column, row)`, and the cell it starts on.
pub fn link_at(model: &AppModel, column: u16, row: u16) -> Option<(String, u16, u16)> {
    model
        .links
        .frame
        .iter()
        .find(|link| {
            link.y == row && column >= link.x && usize::from(column - link.x) < link.cells.len()
        })
        .map(|link| (link.url.clone(), link.x, link.y))
}

/// Whether the pointer moving to `(column, row)` changes which link it rests on: only then is
/// the move a message, so moving the mouse over text wakes no redraw.
pub fn hover_changes(model: &AppModel, column: u16, row: u16) -> bool {
    let now = link_at(model, column, row).and_then(|(url, ..)| target_for(model, &url));
    if now.is_none() && model.link_card.peeked {
        return false;
    }
    now.as_ref().map(|t| &t.url) != model.link_card.previews.hovered().map(|t| &t.url)
}

/// The pointer rests on `(column, row)` from `now` on.
pub fn hover(model: &mut AppModel, column: u16, row: u16, now: Instant) {
    let found = link_at(model, column, row)
        .and_then(|(url, x, y)| target_for(model, &url).map(|t| (t, x, y)));
    match found {
        Some((target, x, y)) => {
            let local = local_card(
                &target,
                &model.external,
                Some(&model.queue.queue),
                Some(&model.queue.details),
            );
            model.link_card.previews.hover(Some(target), local, now);
            model.link_card.at = Some((x, y));
            model.link_card.peeked = false;
        }
        // A card asked for with `K` stays while the pointer moves over text.
        None if model.link_card.peeked => {}
        None => {
            model.link_card.previews.hover(None, None, now);
            model.link_card.at = None;
        }
    }
}

/// `K` in the `PR & Jira` tab: the card of the pull request or issue under the cursor, at
/// once. Returns the sentence for the status line when there is none.
pub fn peek(model: &mut AppModel, now: Instant) -> Result<(), String> {
    let Some((label, url)) = model.focused_reference() else {
        return Err("Put the cursor on the pull request or an issue to see its card.".into());
    };
    let Some(url) = url else {
        return Err(format!("{label} has no link, so it has no card."));
    };
    let Some(target) = target_for(model, &url) else {
        return Err(format!("{label} is not an issue or a pull request."));
    };
    let local = local_card(
        &target,
        &model.external,
        Some(&model.queue.queue),
        Some(&model.queue.details),
    );
    // Anchored to where the side panel drew the link (the header can show the same one),
    // else to the first place it is drawn.
    let drawn = || model.links.frame.iter().filter(|link| link.url == url);
    let in_side_panel = drawn().find(|link| {
        model.hits.at(link.x, link.y).iter().any(|hit| {
            matches!(
                hit,
                crate::mouse::Hit::Pane(FocusPane::Inspector) | crate::mouse::Hit::SideRow(_)
            )
        })
    });
    model.link_card.at = in_side_panel
        .or_else(|| drawn().next())
        .map(|link| (link.x, link.y));
    model.link_card.previews.peek(target, local, now);
    model.link_card.peeked = true;
    Ok(())
}

/// Takes the card down.
pub fn dismiss(model: &mut AppModel) {
    model.link_card.previews.dismiss();
    model.link_card.peeked = false;
}

/// Whether `K` peeks a card: the side panel has the keyboard and shows `PR & Jira`.
pub fn peeks_here(model: &AppModel) -> bool {
    model.overlay == Overlay::None
        && model.inspector_open
        && model.focus == FocusPane::Inspector
        && model.inspector_tab == InspectorTab::PrAndIssues
}

/// Whether a card is on screen: a link only hovered, whose card the dwell has not shown yet,
/// leaves `Esc` to what else it does.
pub fn is_shown(model: &AppModel, now: Instant) -> bool {
    model.link_card.previews.is_showing(now)
}

fn tone_style(t: &TuiTheme, tone: StateTone) -> Style {
    if t.no_color {
        return Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    }
    let bg = match tone {
        StateTone::Open => t.good,
        StateTone::Draft | StateTone::Neutral => t.muted,
        StateTone::Merged => t.accent_secondary,
        StateTone::Closed => t.crit,
    };
    Style::default()
        .fg(t.bg)
        .bg(bg)
        .add_modifier(Modifier::BOLD)
}

/// The card's lines at `inner` columns.
pub fn card_lines(card: &PreviewCard, model: &AppModel, inner: usize) -> Vec<Line<'static>> {
    let t = &model.tui_theme;
    let muted = Style::default().fg(t.muted);
    let mut lines = Vec::new();
    let mut heading = vec![Span::styled(
        card.heading(),
        Style::default().fg(t.info).add_modifier(Modifier::BOLD),
    )];
    if let Some(state) = card.state() {
        heading.push(Span::raw("  "));
        heading.push(Span::styled(
            format!(" {} ", state.label()),
            tone_style(t, state.tone()),
        ));
    }
    lines.push(Line::from(heading));
    let title = card.title();
    if !title.is_empty() {
        for line in crate::view::wrap_words(title, inner)
            .into_iter()
            .take(TITLE_LINES)
        {
            lines.push(Line::from(Span::styled(
                line,
                Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
            )));
        }
    }
    for meta in card.meta_lines(&model.clock) {
        lines.push(Line::from(Span::styled(clip(&meta, inner), muted)));
    }
    if !card.excerpt().is_empty() {
        for line in crate::view::wrap_words(card.excerpt(), inner)
            .into_iter()
            .take(EXCERPT_LINES)
        {
            lines.push(Line::from(Span::styled(
                line,
                Style::default().fg(t.ink_secondary),
            )));
        }
    }
    if let Some(note) = card.note() {
        let style = match card.body {
            CardBody::Loading => muted.add_modifier(Modifier::ITALIC),
            _ => Style::default().fg(t.warn),
        };
        for line in crate::view::wrap_words(note, inner) {
            lines.push(Line::from(Span::styled(line, style)));
        }
    }
    lines.push(Line::from(Span::styled(clip(&card.url(), inner), muted)));
    lines
}

/// `text` cut to `width` columns, `…` marking a cut.
fn clip(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        if out.width() + 2 > width {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// Where a card of `width` × `height` goes for a link at `at`: under the link's row, above it
/// when there is no room below, inside `area`.
pub fn card_area(at: Option<(u16, u16)>, width: u16, height: u16, area: Rect) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    let (x, y) = match at {
        Some((x, y)) => {
            let below = y.saturating_add(1);
            let y = if below.saturating_add(height) <= area.bottom() {
                below
            } else {
                y.saturating_sub(height).max(area.y)
            };
            (x.min(area.right().saturating_sub(width)), y)
        }
        None => (
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
        ),
    };
    Rect {
        x: x.max(area.x),
        y,
        width,
        height,
    }
}

/// Draws the card, when one is up, over the frame. Called before the frame's links are
/// collected, so a link the card covers is no link.
pub fn render(model: &AppModel, frame: &mut Frame<'_>, area: Rect) {
    let Some(card) = model.link_card.previews.card(Instant::now(), &model.clock) else {
        return;
    };
    if area.width < 12 || area.height < 5 {
        return;
    }
    let width = CARD_WIDTH.min(area.width.saturating_sub(2)).max(12);
    let inner = usize::from(width.saturating_sub(4));
    let lines = card_lines(&card, model, inner);
    let height = (lines.len() as u16).saturating_add(2);
    let popup = card_area(model.link_card.at, width, height, area);
    let t = &model.tui_theme;
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(
            " Preview · Esc ",
            Style::default().fg(t.muted),
        ))
        .style(t.panel_style())
        .border_style(Style::default().fg(t.border_focus));
    frame.render_widget(
        Paragraph::new(lines)
            .style(t.panel_style())
            .block(block.padding(ratatui::widgets::Padding::horizontal(1))),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_goes_under_its_link_and_above_it_near_the_bottom() {
        let area = Rect::new(0, 0, 100, 30);
        assert_eq!(
            card_area(Some((10, 5)), 40, 8, area),
            Rect::new(10, 6, 40, 8)
        );
        assert_eq!(
            card_area(Some((10, 25)), 40, 8, area),
            Rect::new(10, 17, 40, 8)
        );
        // Kept inside the frame on the right.
        assert_eq!(
            card_area(Some((90, 5)), 40, 8, area),
            Rect::new(60, 6, 40, 8)
        );
    }

    #[test]
    fn a_long_line_is_clipped_with_a_mark() {
        assert_eq!(
            clip("https://example.com/a/very/long/path", 12),
            "https://exa…"
        );
        assert_eq!(clip("short", 12), "short");
    }
}
