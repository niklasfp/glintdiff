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

use glintdiff_core::assistant::{ChatEntry, ToolStatus};
use glintdiff_core::comment_labels::display_name;

use crate::links::link_span;
use crate::state::{AppModel, FocusPane};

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
    let mut card_actions: Vec<(usize, crate::mouse::Action)> = Vec::new();
    if model.code_mode()
        && let Some(prompt) = chat.waiting_permission()
    {
        model.permission_card_drawn.set(Some(prompt.id));
        for (line, action) in crate::code_mode_view::permission_card(model, prompt, width) {
            if let Some(action) = action {
                card_actions.push((bottom.len(), action));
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
    for (row, action) in &card_actions {
        let y = area
            .y
            .saturating_add((transcript_height + note_row + row) as u16);
        model
            .hits
            .add_row(area, y, 1, crate::mouse::Hit::Action(*action));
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
    let mut lines = if chat.entries.is_empty() {
        empty_state(model, width)
    } else {
        let tail = transcript_tail(
            model,
            &chat.entries,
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
    while lines.len() < transcript_height {
        lines.push(Line::raw(""));
    }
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
            "It reads files without asking, but asks you before opening .env and Git-ignored files, and before every edit, command and web fetch. Press A to ask (Tab: quick actions), ga to go back to Ask.",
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

/// Wraps transcript entries from the end until `want` lines are available.
fn transcript_tail(
    model: &AppModel,
    entries: &[ChatEntry],
    width: usize,
    want: usize,
) -> Vec<Line<'static>> {
    let mut reversed: Vec<Line<'static>> = Vec::new();
    for entry in entries.iter().rev() {
        let mut lines = entry_lines(model, entry, width);
        if matches!(entry, ChatEntry::User { .. }) {
            lines.insert(0, Line::raw(""));
        }
        reversed.extend(lines.into_iter().rev());
        if reversed.len() >= want {
            break;
        }
    }
    reversed.reverse();
    reversed
}

/// The assistant's answer as wrapped lines in which issue references are links.
///
/// A word longer than the line is cut across rows, so a reference at a cut edge may be only
/// part of a key. It is left as plain text rather than linked to a shorter key.
fn answer_lines(model: &AppModel, text: &str, body_width: usize) -> Vec<Line<'static>> {
    let base = Style::default().fg(model.tui_theme.ink);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let rows = wrap(paragraph, body_width);
        let full = |row: &String| row.width() >= body_width;
        for (i, row) in rows.iter().enumerate() {
            let cut_at_end = i + 1 < rows.len() && full(row);
            let continues = i > 0 && full(&rows[i - 1]);
            let segments = model.external.links.segments(row);
            let last = segments.len().saturating_sub(1);
            let mut spans = vec![Span::raw("   ")];
            spans.extend(
                segments
                    .into_iter()
                    .enumerate()
                    .map(|(n, segment)| match segment.url {
                        Some(url) if !(cut_at_end && n == last) && !(continues && n == 0) => {
                            link_span(model, segment.text, &url, base)
                        }
                        _ => Span::styled(segment.text.to_string(), base),
                    }),
            );
            lines.push(Line::from(spans));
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
        ChatEntry::User { text } => prefixed(
            text,
            " › ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        ChatEntry::Assistant { text, streaming } => {
            // An answer still arriving may end in half a key: it is linked once complete.
            let mut lines = if *streaming {
                prefixed(text, "   ", Style::default().fg(t.ink))
            } else {
                answer_lines(model, text, body_width)
            };
            if *streaming && let Some(last) = lines.last_mut() {
                last.spans
                    .push(Span::styled("▍", Style::default().fg(t.accent)));
            }
            lines
        }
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
            " The agent runs in this worktree and reads its files without asking. Opening a .env or Git-ignored file, and every edit, command and web fetch, waits for your answer in the AI tab.",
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

/// Cuts `text` to at most `max` terminal columns, marking the cut with an ellipsis.
fn clip(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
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
    fn wrap_and_clip_respect_terminal_width() {
        assert_eq!(
            wrap("the quick brown fox", 10),
            vec!["the quick", "brown fox"]
        );
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("", 10), vec![""]);
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("a long sentence", 8), "a long …");
        assert_eq!(one_line("a\n  b\tc"), "a b c");
    }
}
