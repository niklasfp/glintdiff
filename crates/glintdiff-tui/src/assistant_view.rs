//! Renders the review assistant inspector tab and its question box.
//!
//! The transcript, quick actions, and citations come from the frontend-neutral
//! `glintdiff_core::assistant` chat model; this module only lays them out for the terminal.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use glintdiff_core::assistant::answer::{Answer, Answers};
use glintdiff_core::assistant::code_mode::code_mode_agent;
use glintdiff_core::assistant::{ChatEntry, ToolStatus};
use glintdiff_core::code_mode_trust::asks_and_reads;
use glintdiff_core::comment_labels::display_name;

use crate::cells::clip;
use crate::comment_view::{CommentBody, link_display};
use crate::markdown_view::{MdLine, MdLink, MdSurface};
use crate::state::{AppModel, FocusPane};

/// The answers of a conversation, prepared and parsed when their text arrived
/// (`AppModel::refresh_answers`), with their recent layouts.
pub type AnswerBodies = Answers<CommentBody>;

/// How far an answer is indented.
const ANSWER_INDENT: u16 = 3;

/// A line of the transcript.
#[derive(Clone, Default)]
struct TranscriptLine {
    line: Line<'static>,
    /// The links of an answer's line, by their cells; `None` for a line that is no answer's.
    links: Option<Vec<MdLink>>,
}

impl From<Line<'static>> for TranscriptLine {
    fn from(line: Line<'static>) -> Self {
        Self { line, links: None }
    }
}

/// Renders the assistant tab body: transcript on top, then draft comments and citations the
/// reviewer can act on, then a status line. Cost is bounded by the visible height.
pub fn render_assistant_tab(model: &AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = &model.tui_theme;
    let width = area.width.saturating_sub(1) as usize;
    let height = area.height as usize;
    if height == 0 || width < 8 {
        return;
    }
    let active = model.focus == FocusPane::Inspector;
    let chat = model.shown_assistant();

    // The `[Ask | Code]` toggle, or the `Read-only` badge, pinned above the transcript.
    let mut area = area;
    let mut height = height;
    if let Some((line, segments)) = crate::code_mode_view::mode_row(model) {
        frame.render_widget(
            Paragraph::new(vec![line]).style(t.panel_style()),
            Rect { height: 1, ..area },
        );
        let segments: Vec<(&str, Option<crate::mouse::Action>)> = segments
            .iter()
            .map(|(text, action)| (text.as_str(), *action))
            .collect();
        model
            .hits
            .add_segments(area.x, area.y, area.right(), &segments);
        area = Rect {
            y: area.y.saturating_add(1),
            height: area.height.saturating_sub(1),
            ..area
        };
        height = area.height as usize;
        if height == 0 {
            return;
        }
    }

    // Why Code Mode cannot run with this agent, once the reviewer asked for it, and the way to
    // Settings → Assistant, pinned under the toggle.
    for (line, segments) in crate::code_mode_view::note_rows(model, width) {
        if height <= 1 {
            break;
        }
        frame.render_widget(
            Paragraph::new(vec![line]).style(t.panel_style()),
            Rect { height: 1, ..area },
        );
        let segments: Vec<(&str, Option<crate::mouse::Action>)> = segments
            .iter()
            .map(|(text, action)| (text.as_str(), *action))
            .collect();
        model
            .hits
            .add_segments(area.x, area.y, area.right(), &segments);
        area = Rect {
            y: area.y.saturating_add(1),
            height: area.height.saturating_sub(1),
            ..area
        };
        height = area.height as usize;
    }

    // Selectable rows: the files-modified chip of Code Mode, pending drafts, then citations
    // from the latest answer.
    let citations = model.assistant_citations();
    let mut selectable: Vec<Line<'static>> = Vec::new();
    if let Some(count) = model.files_chip() {
        selectable.push(crate::code_mode_view::chip_line(model, count));
    }
    for proposal in &chat.proposals {
        selectable.push(Line::from(vec![
            Span::styled(" ● ", Style::default().fg(t.tag_color(&proposal.label))),
            Span::styled(
                display_name(&proposal.label),
                Style::default()
                    .fg(t.tag_color(&proposal.label))
                    .add_modifier(Modifier::BOLD),
            ),
            crate::view::blocking_chip(proposal.blocking, t),
            Span::raw(" "),
            Span::styled(
                clip(
                    &format!("{}: {}", proposal.location(), one_line(&proposal.body)),
                    // ` ● `, the label, ` · blocking` and the space after them.
                    width.saturating_sub(
                        display_name(&proposal.label).chars().count()
                            + 4
                            + if proposal.blocking { 11 } else { 0 },
                    ),
                ),
                Style::default().fg(t.ink),
            ),
        ]));
    }
    for citation in &citations {
        selectable.push(Line::from(vec![
            Span::styled(" ↪ ", Style::default().fg(t.info)),
            Span::styled(
                clip(&citation.label(), width.saturating_sub(3)),
                Style::default().fg(t.info),
            ),
        ]));
    }

    let mut bottom: Vec<Line<'static>> = Vec::new();
    // The drafts and citations shown, under the header row.
    let mut selectable_rows = 0..0;
    if !selectable.is_empty() {
        let header = if chat.proposals.is_empty() && model.files_chip().is_some() {
            " Enter: open".to_string()
        } else if chat.proposals.is_empty() {
            " Jump to (Enter)".to_string()
        } else {
            format!(
                " Drafts ({}) · Enter: accept · x: dismiss",
                chat.proposals.len()
            )
        };
        bottom.push(Line::styled(
            clip(&header, width),
            Style::default()
                .fg(t.ink_secondary)
                .add_modifier(Modifier::BOLD),
        ));
        // Keep the list to at most half the tab, windowed around the cursor.
        let max_rows = (height / 2).saturating_sub(2).max(1);
        let cursor = model.inspector_cursor.min(selectable.len() - 1);
        let start = (cursor + 1).saturating_sub(max_rows);
        selectable_rows = start..(start + max_rows).min(selectable.len());
        for (idx, line) in selectable
            .into_iter()
            .enumerate()
            .skip(start)
            .take(max_rows)
        {
            bottom.push(if active && idx == cursor {
                line.style(t.cursor_style())
            } else {
                line
            });
        }
    }
    // The request that waits for the reviewer, with its buttons, above the status line.
    let mut card_hits: Vec<(usize, crate::mouse::Hit)> = Vec::new();
    if model.code_mode()
        && let Some(prompt) = chat.waiting_permission()
    {
        model.permission_card_drawn.set(Some(prompt.id));
        // The status line keeps its row.
        let room = height.saturating_sub(bottom.len() + 1);
        for (line, hit) in crate::code_mode_view::permission_card(model, prompt, width, room) {
            if let Some(hit) = hit {
                card_hits.push((bottom.len(), hit));
            }
            bottom.push(line);
        }
    }
    bottom.push(status_line(model, width));

    // The browsing note takes a row of its own, so the newest line stays in view; a tab with
    // no row to give it keeps the rows it has.
    let note = model
        .is_read_only_browse()
        .then_some(glintdiff_core::refs::BROWSE_AI_NOTE)
        .filter(|_| height > bottom.len());
    let note_row = usize::from(note.is_some());
    let transcript_height = height.saturating_sub(bottom.len() + note_row);
    for (row, hit) in card_hits {
        let y = area
            .y
            .saturating_add((transcript_height + note_row + row) as u16);
        model.hits.add_row(area, y, 1, hit);
    }
    // The header row comes first, after the transcript and the note, then a row per draft or
    // citation.
    let first = area
        .y
        .saturating_add((transcript_height + note_row) as u16)
        .saturating_add(1);
    for (offset, idx) in selectable_rows.enumerate() {
        model.hits.add_row(
            area,
            first.saturating_add(offset as u16),
            1,
            crate::mouse::Hit::SideRow(idx),
        );
    }
    let mut lines: Vec<TranscriptLine> = if chat.entries.is_empty() {
        empty_state(model, width)
            .into_iter()
            .map(TranscriptLine::from)
            .collect()
    } else {
        let tail = transcript_tail(
            model,
            &chat.entries,
            model.shown_answers(),
            width,
            transcript_height + model.assistant_scroll,
        );
        let scroll = model
            .assistant_scroll
            .min(tail.len().saturating_sub(transcript_height));
        let end = tail.len() - scroll;
        let start = end.saturating_sub(transcript_height);
        tail[start..end].to_vec()
    };
    lines.truncate(transcript_height);
    // The links of an answer are where it was laid out, and nothing else in it is one.
    for (row, line) in lines.iter().enumerate() {
        let Some(links) = &line.links else { continue };
        let y = area.y.saturating_add((note_row + row) as u16);
        for link in links {
            let x = area.x.saturating_add(link.start);
            model.links.place(x, y, &link.text, &link.url);
        }
        model.links.mark_foreign(Rect {
            y,
            height: 1,
            ..area
        });
    }
    let mut lines: Vec<Line<'static>> = lines.into_iter().map(|line| line.line).collect();
    lines.resize(transcript_height, Line::raw(""));
    if let Some(note) = note {
        // The assistant answers about the review; the browsed ref is not what it read.
        lines.insert(
            0,
            Line::styled(format!(" {note}"), Style::default().fg(t.warn)),
        );
    }
    lines.extend(bottom);
    frame.render_widget(Paragraph::new(lines).style(t.panel_style()), area);
}

fn status_line(model: &AppModel, width: usize) -> Line<'static> {
    let t = &model.tui_theme;
    let (text, style) = match model.shown_assistant().activity() {
        Some(activity) => (
            format!(" {activity}  Esc: stop"),
            Style::default().fg(t.warn),
        ),
        None if !model.config.assistant.is_enabled() => (
            " Assistant off · , Settings → Assistant".to_string(),
            Style::default().fg(t.muted),
        ),
        None if model.code_mode() => (
            " A ask the agent · C clear · ga Ask · ^u/^d scroll".to_string(),
            Style::default().fg(t.warn),
        ),
        None => (
            " A ask · C clear · ^u/^d scroll".to_string(),
            Style::default().fg(t.muted),
        ),
    };
    Line::styled(clip(&text, width), style)
}

/// What the agent of Code Mode asks about and what it reads without asking.
fn what_it_asks(model: &AppModel) -> &'static str {
    code_mode_agent(&model.config.assistant)
        .map_or("It asks you before every edit.", asks_and_reads)
}

fn empty_state(model: &AppModel, width: usize) -> Vec<Line<'static>> {
    let t = &model.tui_theme;
    let mut lines = Vec::new();
    let mut push = |text: &str, style: Style| {
        for row in wrap(text, width.saturating_sub(1)) {
            lines.push(Line::styled(format!(" {row}"), style));
        }
    };
    if model.code_mode() {
        push(
            "Code Mode: ask the agent to change code in this worktree.",
            Style::default().fg(t.warn),
        );
        push(
            &format!(
                "{} Press A to ask (Tab: quick actions), ga to go back to Ask.",
                what_it_asks(model)
            ),
            Style::default().fg(t.muted),
        );
        push(&quick_actions_line(model), Style::default().fg(t.muted));
        push(
            &format!("Agent: {}", model.config.assistant.summary()),
            Style::default().fg(t.muted),
        );
    } else if model.config.assistant.is_enabled() {
        push(
            "Ask the review assistant about this diff.",
            Style::default().fg(t.ink),
        );
        push(
            "Press A to ask; Tab in the question box cycles quick actions.",
            Style::default().fg(t.muted),
        );
        push(&quick_actions_line(model), Style::default().fg(t.muted));
        push(
            &format!("Backend: {}", model.config.assistant.summary()),
            Style::default().fg(t.muted),
        );
    } else {
        push("The review assistant is off.", Style::default().fg(t.ink));
        push(
            "Press , and choose a backend under Assistant: Claude Code, the Anthropic API, or an OpenAI-compatible API.",
            Style::default().fg(t.muted),
        );
    }
    lines
}

/// The quick actions of this view and mode, named on one line of the empty tab.
fn quick_actions_line(model: &AppModel) -> String {
    let labels: Vec<&str> = model.quick_actions().iter().map(|a| a.label()).collect();
    format!("Quick actions: {}", labels.join(" · "))
}

/// Lays transcript entries out from the end until `want` lines are available.
fn transcript_tail(
    model: &AppModel,
    entries: &[ChatEntry],
    answers: &AnswerBodies,
    width: usize,
    want: usize,
) -> Vec<TranscriptLine> {
    let mut reversed: Vec<TranscriptLine> = Vec::new();
    for (index, entry) in entries.iter().enumerate().rev() {
        let mut lines = match (entry, answers.get(index)) {
            (ChatEntry::Assistant { streaming, .. }, Some(answer)) => {
                answer_lines(model, answer, *streaming, width)
            }
            _ => entry_lines(model, entry, width)
                .into_iter()
                .map(TranscriptLine::from)
                .collect(),
        };
        if matches!(entry, ChatEntry::User { .. }) {
            lines.insert(0, TranscriptLine::default());
        }
        reversed.extend(lines.into_iter().rev());
        if reversed.len() >= want {
            break;
        }
    }
    reversed.reverse();
    reversed
}

fn line_before(rows: &[MdLine], row: usize) -> Option<&Line<'static>> {
    rows.get(row.checked_sub(1)?).map(|row| &row.line)
}

fn line_text(line: Option<&Line<'static>>) -> String {
    let spans = line.into_iter().flat_map(|line| &line.spans);
    spans.map(|span| span.content.as_ref()).collect()
}

/// The issue keys on a row of an answer, where the terminal has no links of its own: they are
/// shown without their address then, and a click on one still opens it. A word longer than the
/// row is cut, so a key at such an edge can be part of a longer one and is left alone.
fn key_links(model: &AppModel, before: String, row: &str, width: usize) -> Vec<MdLink> {
    let segments = model.external.links.segments(row);
    let last = segments.len().saturating_sub(1);
    let mut start = 0;
    let mut links = Vec::new();
    for (n, segment) in segments.into_iter().enumerate() {
        let at_edge = n == 0 && before.width() >= width || n == last && row.width() >= width;
        if let Some(url) = segment.url.filter(|_| !at_edge) {
            links.push(MdLink {
                start: start as u16,
                text: segment.text.to_string(),
                url: url.to_string(),
            });
        }
        start += segment.text.width();
    }
    links
}

/// Underlines the `width` cells of `line` from `start` on.
fn underline(line: &mut Line<'static>, start: usize, width: usize) {
    let mut spans = Vec::with_capacity(line.spans.len() + 2);
    let mut at = 0;
    for span in line.spans.drain(..) {
        let mut parts: [String; 3] = Default::default();
        for c in span.content.chars() {
            let part = usize::from(at >= start) + usize::from(at >= start + width);
            parts[part].push(c);
            at += c.width().unwrap_or(0);
        }
        for (part, words) in parts.into_iter().enumerate() {
            let style = match part {
                1 => span.style.add_modifier(Modifier::UNDERLINED),
                _ => span.style,
            };
            if !words.is_empty() {
                spans.push(Span::styled(words, style));
            }
        }
    }
    line.spans = spans;
}

/// An answer laid out as Markdown.
fn answer_lines(
    model: &AppModel,
    answer: &Answer<CommentBody>,
    streaming: bool,
    width: usize,
) -> Vec<TranscriptLine> {
    let t = &model.tui_theme;
    let body_width = (width as u16).saturating_sub(ANSWER_INDENT).max(4);
    let mut lines: Vec<TranscriptLine> = Vec::new();
    for piece in answer.pieces() {
        let laid_out_rows = piece.value.lines_for(crate::comment_view::BodyLayout {
            width: body_width,
            links: link_display(model.links.enabled),
            surface: MdSurface::Panel,
            theme: t,
            known: &model.external.links,
        });
        if !lines.is_empty() && !laid_out_rows.is_empty() {
            lines.push(TranscriptLine::default());
        }
        lines.extend(laid_out_rows.iter().enumerate().map(|(row, laid_out)| {
            let mut line = laid_out.line.clone();
            let keys = match model.links.enabled {
                true => Vec::new(),
                false => key_links(
                    model,
                    line_text(line_before(&laid_out_rows, row)),
                    &line_text(Some(&line)),
                    usize::from(body_width),
                ),
            };
            for key in &keys {
                underline(&mut line, usize::from(key.start), key.text.width());
            }
            line.spans
                .insert(0, Span::raw(" ".repeat(usize::from(ANSWER_INDENT))));
            let links = laid_out.links.iter().cloned().chain(keys).map(|mut link| {
                link.start = link.start.saturating_add(ANSWER_INDENT);
                link
            });
            TranscriptLine {
                line,
                links: Some(links.collect()),
            }
        }));
    }
    if streaming {
        if lines.is_empty() {
            lines.push(Line::raw("   ").into());
        }
        if let Some(last) = lines.last_mut() {
            last.line
                .spans
                .push(Span::styled("▍", Style::default().fg(t.accent)));
        }
    }
    lines
}

fn entry_lines(model: &AppModel, entry: &ChatEntry, width: usize) -> Vec<Line<'static>> {
    let t = &model.tui_theme;
    let body_width = width.saturating_sub(3).max(4);
    let prefixed = |text: &str, first: &str, style: Style| -> Vec<Line<'static>> {
        text.split('\n')
            .flat_map(|paragraph| wrap(paragraph, body_width))
            .enumerate()
            .map(|(i, row)| {
                let prefix = if i == 0 { first } else { "   " };
                Line::styled(format!("{prefix}{row}"), style)
            })
            .collect()
    };
    match entry {
        ChatEntry::User { text, .. } => prefixed(
            text,
            " › ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        // An answer that was not prepared is shown as the text it is.
        ChatEntry::Assistant { text, .. } => prefixed(text, "   ", Style::default().fg(t.ink)),
        ChatEntry::Tool {
            summary, status, ..
        } => {
            let color = match status {
                ToolStatus::Running => t.warn,
                ToolStatus::Done => t.muted,
                ToolStatus::Failed => t.crit,
            };
            vec![Line::styled(
                clip(&format!("   {} {summary}", status.badge()), width),
                Style::default().fg(color),
            )]
        }
        ChatEntry::Notice { text } => prefixed(text, " · ", Style::default().fg(t.warn)),
        ChatEntry::Error { text } => prefixed(text, " ✗ ", Style::default().fg(t.crit)),
        ChatEntry::Permission { prompt, decision } => {
            crate::code_mode_view::permission_entry(model, prompt, *decision, width)
        }
        ChatEntry::FilesModified { count } => vec![Line::styled(
            clip(
                &if *count == 1 {
                    " ◆ 1 file modified".to_string()
                } else {
                    format!(" ◆ {count} files modified")
                },
                width,
            ),
            Style::default().fg(t.muted),
        )],
    }
}

/// Renders the question box opened with `A`.
pub fn render_assistant_prompt(
    model: &AppModel,
    frame: &mut Frame<'_>,
    popup: Rect,
    input: &str,
    quick: Option<usize>,
) {
    let t = &model.tui_theme;
    let ctx = model.assistant_context();
    if model.code_mode() {
        render_code_prompt(model, frame, popup, input, &ctx, quick);
        return;
    }
    let block = Block::default()
        .title(" Ask the review assistant (Enter: send · Tab: quick action · Esc: cancel) ")
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(Style::default().fg(t.border_focus));

    let mut focus = match &ctx.focused_path {
        Some(path) => path.clone(),
        None => format!("branch {}", ctx.branch),
    };
    if let Some((index, _)) = &ctx.hunk {
        focus.push_str(&format!(" · hunk {index}"));
    }
    if let Some((_, line)) = ctx.cursor {
        focus.push_str(&format!(" · line {line}"));
    }

    let mut lines = vec![
        Line::from(vec![
            Span::styled(" Context: ", Style::default().fg(t.muted)),
            Span::styled(focus, Style::default().fg(t.info)),
            Span::styled(
                format!("   ({})", model.config.assistant.summary()),
                Style::default().fg(t.muted),
            ),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " > ",
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{input}▏"),
                Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::raw(""),
        Line::styled(" Quick actions:", Style::default().fg(t.ink_secondary)),
    ];
    lines.extend(quick_action_lines(model, &ctx, quick));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        " The assistant can read this review through GlintDiff's tools. It cannot edit files, and comments it suggests stay drafts until you accept them.",
        Style::default().fg(t.muted),
    ));

    frame.render_widget(
        Paragraph::new(lines)
            .style(t.surface_style())
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

/// The quick actions of this view and mode, as the question box lists them: the selected one
/// marked, and the ones that do not apply to what is focused dimmed.
fn quick_action_lines(
    model: &AppModel,
    ctx: &glintdiff_core::assistant::PromptContext,
    quick: Option<usize>,
) -> Vec<Line<'static>> {
    let t = &model.tui_theme;
    let mut lines = Vec::new();
    for (i, action) in model.quick_actions().iter().enumerate() {
        let available = action.prompt(ctx).is_some();
        let selected = quick == Some(i);
        let prefix = if selected { " ▸ " } else { "   " };
        let mut line = Line::from(vec![
            Span::raw(prefix),
            Span::styled(
                action.label(),
                Style::default().fg(if available { t.ink } else { t.muted }),
            ),
            Span::styled(
                if available {
                    ""
                } else {
                    "  (not available here)"
                },
                Style::default().fg(t.muted),
            ),
        ]);
        if selected {
            line = line.style(t.cursor_style());
        }
        lines.push(line);
    }
    lines
}

/// The question box in Code Mode: amber, with the Code Mode placeholder and Code Mode's quick
/// actions.
fn render_code_prompt(
    model: &AppModel,
    frame: &mut Frame<'_>,
    popup: Rect,
    input: &str,
    ctx: &glintdiff_core::assistant::PromptContext,
    quick: Option<usize>,
) {
    use glintdiff_core::assistant::code_mode::{CODE_MODE_BADGE, CODE_MODE_PLACEHOLDER};
    let t = &model.tui_theme;
    let block = Block::default()
        .title(format!(
            " {CODE_MODE_BADGE} · ask the agent to change code (Enter: send · Tab: quick action · Esc: cancel) "
        ))
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(Style::default().fg(t.warn));
    let input_span = if input.is_empty() {
        Span::styled(
            format!("▏{CODE_MODE_PLACEHOLDER}"),
            Style::default().fg(t.muted),
        )
    } else {
        Span::styled(
            format!("{input}▏"),
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        )
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(" Worktree: ", Style::default().fg(t.muted)),
            Span::styled(
                model.context.workdir.display().to_string(),
                Style::default().fg(t.info),
            ),
            Span::styled(
                format!("   ({})", model.config.assistant.summary()),
                Style::default().fg(t.muted),
            ),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " > ",
                Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
            ),
            input_span,
        ]),
        Line::raw(""),
        Line::styled(" Quick actions:", Style::default().fg(t.ink_secondary)),
    ];
    lines.extend(quick_action_lines(model, ctx, quick));
    lines.extend([
        Line::raw(""),
        Line::styled(
            format!(
                " The agent runs in this worktree. {} You answer in the AI tab.",
                what_it_asks(model)
            ),
            Style::default().fg(t.warn),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(lines)
            .style(t.surface_style())
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Greedy word wrap to `width` terminal columns; words longer than a line are split.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0;
    for word in text.split(' ') {
        let w = word.width();
        if used > 0 && used + 1 + w > width {
            lines.push(std::mem::take(&mut current));
            used = 0;
        }
        if w > width {
            for ch in word.chars() {
                let cw = ch.width().unwrap_or(0);
                if used + cw > width {
                    lines.push(std::mem::take(&mut current));
                    used = 0;
                }
                current.push(ch);
                used += cw;
            }
            continue;
        }
        if used > 0 {
            current.push(' ');
            used += 1;
        }
        current.push_str(word);
        used += w;
    }
    lines.push(current);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_respects_terminal_width() {
        assert_eq!(
            wrap("the quick brown fox", 10),
            vec!["the quick", "brown fox"]
        );
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("", 10), vec![""]);
        assert_eq!(one_line("a\n  b\tc"), "a b c");
    }
}
