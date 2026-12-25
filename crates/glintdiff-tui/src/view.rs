//! Pure $O(\text{viewport})$ `ratatui` renderer for `glintdiff-tui`.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use glintdiff_core::ast::{SyntaxSpan, SyntaxTokenKind};
use glintdiff_core::comment_labels::{LabelPick, LabelSet, display_name};
use glintdiff_core::comment_time::Clock;
use glintdiff_core::diff::{DiffLine, DiffLineKind};
use glintdiff_core::git::FileChangeStat;
use glintdiff_core::pull_request::review_title;
use glintdiff_core::review_scope::RangePart;
use glintdiff_core::review_threads::{self, CommentFilter, CommentItem, ShownThread};
use glintdiff_core::search::{InFileFind, TextMatch};
use glintdiff_core::store::{CommentState, DiffSide, ReviewComment};
use glintdiff_core::workspace_view::SourceGutterChange;

use crate::assistant_view::{render_assistant_prompt, render_assistant_tab};
use crate::comment_view;
use crate::links::{key_span, link_span, linked_spans, unlink_clipped};
use crate::mouse::{Action, Hit};
use crate::pr_view::render_pr_tab;
use crate::settings::render_settings_overlay;
use crate::state::{
    AppModel, COMMENT_BODY_INDENT, DiffVisualRow, FocusPane, InspectorTab, MainViewMode, NavRow,
    NavScope, Overlay, REPLY_BODY_INDENT, WorkspaceView,
};
use crate::symbols_view::render_symbols_tab;
use crate::theme::TuiTheme;

/// Renders the entire GlintDiff TUI frame in $O(\text{viewport})$ time.
pub fn render(model: &mut AppModel, frame: &mut Frame<'_>) {
    let area = frame.area();
    let t = model.tui_theme.clone();
    // Image areas are reserved anew by every frame that shows a picture preview.
    model.preview.image_slots.clear();
    // So are links: the renderers register the ones this frame shows.
    model.links.begin_frame();
    // And what the mouse can reach.
    model.hits.begin_frame(area);
    // And the permission card of Code Mode, which counts from the first frame that shows it.
    model.permission_card_drawn.set(None);
    model.permission_no_room.set(None);
    model.permission_scroll_max.set(0);

    // Paint the base canvas so light, high-contrast, and custom themes stay legible
    // regardless of the host terminal's default background color.
    if !t.no_color {
        frame.render_widget(Block::default().style(t.surface_style()), area);
    }

    let browsing = model.is_read_only_browse();
    let header_height =
        1 + u16::from(model.dirty_banner) + u16::from(model.crash.is_some()) + u16::from(browsing);
    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(model, frame, v_chunks[0]);
    render_workspace(model, frame, v_chunks[1]);
    crate::code_mode_view::status_for_room(model);
    render_footer(model, frame, v_chunks[2]);

    if model.overlay != Overlay::None {
        render_overlay(model, frame, area);
    }

    // A link's preview card goes over everything, before the links are collected: a link it
    // covers is no link.
    crate::link_card::render(model, frame, area);

    // The frame is complete: note which of its cells are links.
    model.links.end_frame(frame.buffer_mut());
    let now = model.card_clock.now();
    crate::code_mode_view::card_drawn(model, now);
}

fn render_header(model: &AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = &model.tui_theme;
    let s = &model.summary;
    let view = model.view();
    let view_style = |shown: WorkspaceView| {
        if view == shown {
            t.badge_style()
        } else {
            Style::default().fg(t.muted)
        }
    };
    let switch_spans = vec![
        Span::styled("[", Style::default().fg(t.muted)),
        Span::styled(
            WorkspaceView::Review.label(),
            view_style(WorkspaceView::Review),
        ),
        Span::styled(" | ", Style::default().fg(t.muted)),
        Span::styled(WorkspaceView::Repo.label(), view_style(WorkspaceView::Repo)),
        Span::styled("] ", Style::default().fg(t.muted)),
    ];
    let switch_width: usize = switch_spans.iter().map(Span::width).sum();

    let mut base = vec![
        Span::styled(" GlintDiff ", t.badge_style()),
        Span::raw(" "),
        // The branch under review: for a pull request, its head branch.
        Span::styled(
            review_title(&model.context, model.external.pull_request.as_ref()).to_string(),
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" -> ", Style::default().fg(t.muted)),
        Span::styled(model.context.base_ref.clone(), Style::default().fg(t.warn)),
    ];
    // The target's name. The read-only badge belongs to Repo View's snapshot review only.
    let target = if model.context.part.fell_back() {
        // A part was asked for and there is none: the whole is shown, and named.
        model.target.with_part(RangePart::All).label()
    } else {
        model.target.label()
    };
    let target_label = if view == WorkspaceView::Repo && !model.target.is_checked_out() {
        format!("{target} · read-only")
    } else {
        target
    };
    base.extend([
        Span::styled("  [", Style::default().fg(t.muted)),
        Span::styled(target_label, Style::default().fg(t.accent_secondary)),
        Span::styled("]  ", Style::default().fg(t.muted)),
    ]);
    // The worktree this window shows, when the repository has linked worktrees: a press
    // opens the Worktree Switcher.
    let mut worktree_badge = None;
    if let Some(badge) = model.worktree_badge() {
        let used: usize = base.iter().map(Span::width).sum();
        let span = Span::styled(
            format!("{badge} "),
            Style::default()
                .fg(t.accent_secondary)
                .add_modifier(Modifier::BOLD),
        );
        if used + span.width() <= usize::from(area.width) {
            worktree_badge = Some((used, span.width()));
        }
        base.push(span);
    }
    // The review's pull request and primary issue, each a link.
    let bold = Style::default().add_modifier(Modifier::BOLD);
    if let Some(pr) = &model.external.pull_request {
        base.push(link_span(
            model,
            format!("PR #{}", pr.number),
            &pr.url,
            bold,
        ));
        base.push(Span::raw("  "));
    }
    if let Some(issue) = &model.external.primary_issue {
        base.push(key_span(
            model,
            &issue.key,
            issue.url.as_deref(),
            bold.fg(t.accent_secondary),
        ));
        base.push(Span::raw("  "));
    }
    if view == WorkspaceView::Review {
        base.extend([
            Span::styled(
                format!("{}/{} reviewed", s.reviewed_files, s.total_files),
                Style::default().fg(t.good),
            ),
            Span::styled(" · ", Style::default().fg(t.muted)),
            Span::styled(
                format!("{} stale", s.stale_files),
                if s.stale_files > 0 {
                    Style::default().fg(t.warn).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(t.muted)
                },
            ),
            Span::styled(" · ", Style::default().fg(t.muted)),
            Span::styled(
                format!("{} notes", s.open_comments + s.addressed_comments),
                if s.open_comments + s.addressed_comments > 0 {
                    Style::default().fg(t.info)
                } else {
                    Style::default().fg(t.muted)
                },
            ),
            Span::styled(
                // While line counts are still missing the totals are of the rows that have them.
                format!(
                    "  +{} -{}{}",
                    s.total_additions,
                    s.total_deletions,
                    if model.counts_missing { " …" } else { "" }
                ),
                Style::default().fg(t.ink_secondary),
            ),
        ]);
    }

    let panels = panel_indicator(model);
    let panels_width = u16::try_from(panels.width()).unwrap_or(u16::MAX);
    let panels_take = PANEL_INDICATOR_GAP + usize::from(panels_width);
    let width = usize::from(area.width);
    let base_before_chip: usize = base.iter().map(Span::width).sum();
    let one_word = |shown: WorkspaceView| {
        vec![Span::styled(
            format!(" {} ", shown.label()),
            view_style(shown),
        )]
    };
    let one_word_width = one_word(view).iter().map(Span::width).sum::<usize>();

    // Repo View's dirty summary chip leads back to the review. It keeps its place at the left
    // while its own text and the one-word switcher fit; the panel indicator gives way first.
    let chip = (view == WorkspaceView::Repo).then(|| {
        format!(
            " {} ",
            glintdiff_core::workspace_view::repo_chip_label(
                s.shown_files,
                s.total_additions,
                s.total_deletions
            )
        )
    });
    let chip_width = chip
        .as_ref()
        .map(|chip| unicode_width::UnicodeWidthStr::width(chip.as_str()))
        .unwrap_or(0);
    let show_chip = chip.is_some()
        && base_before_chip + chip_width + one_word_width + PANEL_INDICATOR_GAP <= width;
    let chip_x = if show_chip {
        let at = area.x + u16::try_from(base_before_chip).unwrap_or(u16::MAX);
        if let Some(chip) = &chip {
            base.push(Span::styled(
                chip.clone(),
                Style::default().fg(t.info).add_modifier(Modifier::BOLD),
            ));
        }
        Some(at)
    } else {
        None
    };
    let base_used: usize = base.iter().map(Span::width).sum();
    let room = width.saturating_sub(base_used);

    // Repo View always draws the switcher, full and then as one word of its own: a wider
    // terminal never loses it and a narrow one never clips it to nothing. The panel indicator
    // gives way to it. Review View has no switcher, so its header is exactly main's.
    let full_switch_width = switch_width;
    let (switch_spans, switch_width) = if view == WorkspaceView::Repo {
        if room >= full_switch_width {
            (switch_spans, full_switch_width)
        } else {
            (one_word(WorkspaceView::Repo), one_word_width)
        }
    } else {
        (Vec::new(), 0)
    };
    let full_switch = switch_width == full_switch_width && switch_width > 0;
    let show_panels =
        room >= switch_width + panels_take && base_used + switch_width + panels_take <= width;
    let switch_x = area
        .right()
        .saturating_sub(
            u16::try_from(if show_panels { panels_take } else { 0 }).unwrap_or(u16::MAX),
        )
        .saturating_sub(u16::try_from(switch_width).unwrap_or(u16::MAX));
    let mut spans = base;
    if switch_width > 0 && view == WorkspaceView::Repo {
        // Repo View keeps its switcher even in a narrow terminal: what comes before it is
        // cut to the room that is left rather than drawing the switcher past the edge.
        cut_spans_to(&mut spans, usize::from(switch_x.saturating_sub(area.x)));
    }
    let used: usize = spans.iter().map(Span::width).sum();
    let padding = usize::from(switch_x.saturating_sub(area.x)).saturating_sub(used);
    if switch_width > 0 {
        spans.push(Span::raw(" ".repeat(padding)));
        spans.extend(switch_spans);
    }
    let main_width = if show_panels {
        area.width
            .saturating_sub(panels_width.saturating_add(PANEL_INDICATOR_GAP as u16))
    } else {
        area.width
    };

    // The header is one row, clipped at the terminal edge: a link that does not fit is not one.
    let mut lines = vec![unlink_clipped(Line::from(spans), main_width)];
    // A banner is clicked for what its key does.
    if let Some(banner) = crate::crash_view::banner(model) {
        let y = area.y.saturating_add(lines.len() as u16);
        let text: String = banner.spans.iter().map(|s| s.content.as_ref()).collect();
        model.hits.add_segments(
            area.x,
            y,
            area.right(),
            &[(&text, Some(Action::OpenCrashReport))],
        );
        lines.push(unlink_clipped(banner, area.width));
    }
    if let Some(browse) = model
        .browse_ref()
        .filter(|_| model.view() == WorkspaceView::Repo)
    {
        let banner = format!(" {} ", browse.banner());
        let hint = format!(" {} ", glintdiff_core::refs::BROWSE_RETURN_HINT);
        let y = area.y.saturating_add(lines.len() as u16);
        model.hits.add_segments(
            area.x,
            y,
            area.right(),
            &[
                (banner.as_str(), Some(Action::ReturnToWorkingTree)),
                (hint.as_str(), None),
            ],
        );
        lines.push(Line::from(vec![
            Span::styled(banner, t.banner_style()),
            Span::styled(hint, Style::default().fg(t.muted)),
        ]));
    }
    if model.dirty_banner {
        let text = match model.changed_file_notice() {
            Some(notice) => format!(" {notice} Press r to show the change. "),
            None => " Changes detected — press r to reload ".to_string(),
        };
        let y = area.y.saturating_add(lines.len() as u16);
        model
            .hits
            .add_segments(area.x, y, area.right(), &[(&text, Some(Action::Reload))]);
        lines.push(Line::from(vec![Span::styled(text, t.banner_style())]));
    }

    frame.render_widget(Paragraph::new(lines).style(t.bar_style()), area);
    // The switcher and the dirty summary are pressable, as their keys are.
    if full_switch {
        model.hits.add_segments(
            switch_x,
            area.y,
            area.right(),
            &[
                ("[", None),
                (
                    WorkspaceView::Review.label(),
                    Some(Action::SetWorkspaceView(WorkspaceView::Review)),
                ),
                (" | ", None),
                (
                    WorkspaceView::Repo.label(),
                    Some(Action::SetWorkspaceView(WorkspaceView::Repo)),
                ),
                ("] ", None),
            ],
        );
    } else if switch_width > 0 {
        let label = format!(" {} ", view.label());
        model.hits.add_segments(
            switch_x,
            area.y,
            area.right(),
            &[(&label, Some(Action::SetWorkspaceView(view.toggled())))],
        );
    }
    if let Some(chip_x) = chip_x
        && let Some(chip) = chip
    {
        model.hits.add_segments(
            chip_x,
            area.y,
            area.right(),
            &[(&chip, Some(Action::SetWorkspaceView(WorkspaceView::Review)))],
        );
    }
    if let Some((used, width)) = worktree_badge {
        let x = area
            .x
            .saturating_add(u16::try_from(used).unwrap_or(u16::MAX));
        let width = u16::try_from(width).unwrap_or(1).max(1);
        model.hits.add(
            Rect {
                x,
                y: area.y,
                width,
                height: 1,
            },
            Hit::Action(Action::OpenWorktrees),
        );
    }
    if show_panels && area.height > 0 {
        let at = Rect {
            x: area.x + area.width - panels_width,
            y: area.y,
            width: panels_width,
            height: 1,
        };
        // Each panel's label and square toggle it, as its key does.
        let labels: Vec<String> = panels.spans.iter().map(|s| s.content.to_string()).collect();
        frame.render_widget(Paragraph::new(panels).style(t.bar_style()), at);
        let actions = [
            Some(Action::ToggleFiles),
            Some(Action::ToggleFiles),
            None,
            Some(Action::ToggleSidePanel),
            Some(Action::ToggleSidePanel),
            None,
        ];
        let segments: Vec<(&str, Option<Action>)> =
            labels.iter().map(String::as_str).zip(actions).collect();
        model.hits.add_segments(at.x, at.y, area.right(), &segments);
    }
}

/// Columns kept free between the header's text and the panel indicator.
const PANEL_INDICATOR_GAP: usize = 2;

/// Which side panels are open, with the key that toggles each: a filled square for an open
/// panel, a hollow one for a hidden one, so the two differ without colour too.
fn panel_indicator(model: &AppModel) -> Line<'static> {
    let t = &model.tui_theme;
    let panel = |label: &'static str, open: bool| {
        let style = if open {
            Style::default().fg(t.accent)
        } else {
            Style::default().fg(t.muted)
        };
        [
            Span::styled(label, Style::default().fg(t.ink_secondary)),
            Span::styled(if open { " \u{25a0}" } else { " \u{25a1}" }, style),
        ]
    };
    let mut spans = Vec::with_capacity(6);
    spans.extend(panel("b:files", model.nav_open));
    spans.push(Span::raw("  "));
    spans.extend(panel("i:side panel", model.inspector_open));
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn render_workspace(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    let show_inspector = model.inspector_open && area.width >= 80;
    let show_nav = model.nav_open && area.width >= 50;

    let mut constraints = Vec::new();
    if show_nav {
        constraints.push(Constraint::Percentage(24));
    }
    if show_inspector {
        constraints.push(Constraint::Min(40));
        constraints.push(Constraint::Percentage(24));
    } else {
        constraints.push(Constraint::Min(40));
    }

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(area);

    let mut idx = 0;
    if show_nav {
        model.hits.add(panes[idx], Hit::Pane(FocusPane::Files));
        render_navigator(model, frame, panes[idx]);
        idx += 1;
    }

    let diff_area = panes[idx];
    model.hits.add(diff_area, Hit::Pane(FocusPane::Diff));
    idx += 1;
    let rail_col = u16::from(show_overview_rail(model, diff_area));
    let inner_diff_width = diff_area.width.saturating_sub(2 + rail_col);
    model.sync_diff_width(inner_diff_width);
    render_diff_pane(model, frame, diff_area);

    if show_inspector && idx < panes.len() {
        model.hits.add(panes[idx], Hit::Pane(FocusPane::Inspector));
        render_inspector(model, frame, panes[idx]);
    }
}

/// The navigator's title: the scope and its filters. Repo View's file filters are named here
/// while they show fewer files; Review View's All Files list is the whole repository.
fn nav_title(model: &AppModel) -> String {
    match model.nav_scope {
        NavScope::AllFiles => {
            // The filters are Repo View's; Review View's All Files list is the whole
            // repository and its title does not change.
            let summary = (model.view() == WorkspaceView::Repo)
                .then(|| model.tree_filter_summary())
                .flatten();
            match summary {
                Some(summary) => format!(" Files [All Files · {summary}] "),
                None => format!(" Files [All Files · {}] ", model.repo_files.len()),
            }
        }
        NavScope::Changed => format!(
            " Files [{}|{}] ",
            model.nav_mode.label(),
            model.nav_filter.label()
        ),
    }
}

fn render_navigator(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    if model.view() == WorkspaceView::Repo && model.history.is_commits() {
        crate::history_view::render_navigator(model, frame, area);
        return;
    }
    if model.view() == WorkspaceView::Repo
        && model.history.sub_view == crate::state::NavSubView::Branches
    {
        crate::branches_view::render_navigator(model, frame, area);
        return;
    }
    let t = model.tui_theme.clone();
    let active = model.focus == FocusPane::Files;
    let title = nav_title(model);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(t.panel_style())
        .border_style(t.border_style(active));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let height = inner.height as usize;
    model.nav_viewport = height;
    if height == 0 {
        return;
    }

    // Keep nav_cursor within visible scroll window, unless the wheel scrolled the view and
    // the cursor has not moved since.
    if model.nav_wheel_anchor == Some(model.nav_cursor) {
        model.nav_scroll = model
            .nav_scroll
            .min(model.nav_rows.len().saturating_sub(height));
    } else {
        model.nav_wheel_anchor = None;
        if model.nav_cursor < model.nav_scroll {
            model.nav_scroll = model.nav_cursor;
        } else if model.nav_cursor >= model.nav_scroll + height {
            model.nav_scroll = model.nav_cursor + 1 - height;
        }
    }

    if model.nav_rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                if model.changes_loading {
                    " Listing changes…"
                } else {
                    " No matching changed files"
                },
                Style::default().fg(t.muted),
            ))
            .style(t.panel_style()),
            inner,
        );
        return;
    }

    let start = model.nav_scroll;
    let end = (start + height).min(model.nav_rows.len());
    let mut lines = Vec::with_capacity(end - start);

    for (row_idx, row) in model.nav_rows[start..end].iter().enumerate() {
        let abs_idx = start + row_idx;
        let is_cur = abs_idx == model.nav_cursor;
        model
            .hits
            .add_row(inner, inner.y + row_idx as u16, 1, Hit::NavRow(abs_idx));
        let line = match row {
            NavRow::GroupHeader {
                bucket,
                count,
                collapsed,
            } => {
                let arrow = if *collapsed { "▸" } else { "▾" };
                let color = if *bucket == glintdiff_core::classify::TriageBucket::StaleOrFlagged {
                    t.warn
                } else {
                    t.info
                };
                Line::from(vec![Span::styled(
                    format!("{arrow} {} ({count})", bucket.label()),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )])
            }
            NavRow::DirHeader {
                label,
                depth,
                collapsed,
                has_changes,
                file_count,
                ..
            } => {
                let indent = "  ".repeat(*depth);
                let arrow = if *collapsed { "▸" } else { "▾" };
                let mut spans = vec![
                    Span::raw(indent),
                    Span::styled(format!("{arrow} "), Style::default().fg(t.muted)),
                    Span::styled(
                        label.clone(),
                        Style::default().fg(if *has_changes { t.accent } else { t.ink }),
                    ),
                ];
                if *has_changes {
                    spans.push(Span::styled(" ●", Style::default().fg(t.accent)));
                }
                spans.push(Span::styled(
                    format!(" ({file_count})"),
                    Style::default().fg(t.muted),
                ));
                Line::from(spans)
            }
            NavRow::RepoFile {
                name,
                entry_idx,
                depth,
                badge,
                ..
            } => {
                let indent = "  ".repeat(*depth + 1);
                if let Some(idx) = entry_idx
                    && let Some(entry) = model.entries.get(*idx)
                {
                    let status_color = t.status_color(entry.status);
                    let mut spans = vec![
                        Span::raw(indent),
                        Span::styled(
                            format!("{} ", entry.badge()),
                            Style::default()
                                .fg(status_color)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ];
                    if let Some(badge) = badge {
                        spans.push(Span::styled(
                            format!("{} ", badge.label()),
                            Style::default().fg(
                                if *badge == glintdiff_core::workspace_view::TreeBadge::Deleted {
                                    t.crit
                                } else {
                                    t.accent
                                },
                            ),
                        ));
                    }
                    spans.push(Span::styled(name.clone(), Style::default().fg(t.ink)));
                    if entry.open_comments + entry.addressed_comments > 0 {
                        spans.push(Span::styled(
                            format!(" [{}]", entry.open_comments + entry.addressed_comments),
                            Style::default().fg(t.info),
                        ));
                    }
                    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
                    let room = (inner.width as usize).saturating_sub(used);
                    spans.extend(change_spans(&entry.stat, &t, room));
                    Line::from(spans)
                } else {
                    let mut spans = vec![Span::raw(indent)];
                    match badge {
                        Some(badge) => spans.push(Span::styled(
                            format!("{} ", badge.label()),
                            Style::default().fg(
                                if *badge == glintdiff_core::workspace_view::TreeBadge::Deleted {
                                    t.crit
                                } else {
                                    t.accent
                                },
                            ),
                        )),
                        None => spans.push(Span::styled("· ", Style::default().fg(t.muted))),
                    }
                    spans.push(Span::styled(name.clone(), Style::default().fg(t.muted)));
                    Line::from(spans)
                }
            }
            NavRow::File { entry_idx, depth } => {
                let entry = &model.entries[*entry_idx];
                let indent = "  ".repeat(*depth);
                let status_color = t.status_color(entry.status);
                let comments = entry.open_comments + entry.addressed_comments;
                let comment_badge = if comments > 0 {
                    format!(" [{comments}]")
                } else {
                    String::new()
                };
                // What is left of the row for the path and what changed in it: the indent,
                // the two badges and the comment count come first.
                let fixed = indent.chars().count() + 4 + comment_badge.chars().count();
                let room = (inner.width as usize).saturating_sub(fixed);
                let path_len = entry.stat.path.chars().count();
                let change = change_spans(&entry.stat, &t, room.saturating_sub(path_len));
                let change_width: usize = change.iter().map(|s| s.content.chars().count()).sum();
                // A file's line counts get the room they always had; the short ids of a
                // submodule pointer are kept whole and the path is cut to fit before them.
                let reserved = if entry.stat.submodule.is_some() {
                    fixed + change_width
                } else {
                    14
                };
                // At least the ellipsis: a budget of nothing would print the path whole.
                let name = short_file_label(
                    &entry.stat.path,
                    (inner.width as usize).saturating_sub(reserved).max(1),
                );
                let mut spans = vec![
                    Span::raw(indent),
                    Span::styled(
                        format!("{} ", entry.badge()),
                        Style::default()
                            .fg(status_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{} ", entry.stat.kind.badge()),
                        Style::default().fg(t.muted),
                    ),
                    Span::styled(name, Style::default().fg(t.ink)),
                ];
                if comments > 0 {
                    spans.push(Span::styled(comment_badge, Style::default().fg(t.info)));
                }
                spans.extend(change);
                Line::from(spans)
            }
        };

        let styled_line = if is_cur {
            fill_row(line, t.cursor_style(), inner.width)
        } else {
            line
        };
        lines.push(styled_line);
    }

    frame.render_widget(Paragraph::new(lines).style(t.panel_style()), inner);
    render_scrollbar(
        frame,
        &t,
        border_track(area, inner),
        t.border_style(active),
        model.nav_rows.len(),
        height,
        model.nav_scroll,
    );
}

fn show_overview_rail(model: &AppModel, area: Rect) -> bool {
    model.config.diff.overview_rail
        && !(model.view() == WorkspaceView::Repo && model.history.inspector.is_some())
        && !model.preview.active
        && area.width >= 6
}

fn render_diff_pane(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = model.tui_theme.clone();
    let active = model.focus == FocusPane::Diff;
    let rail_visible = show_overview_rail(model, area);
    let block_area = if rail_visible {
        Rect {
            width: area.width.saturating_sub(1),
            ..area
        }
    } else {
        area
    };
    let side_by_side = model.diff_layout.effective_side_by_side_with_min(
        block_area.width.saturating_sub(2),
        model.config.diff.side_by_side_min_cols,
    );
    let layout_tag = if side_by_side { "Split" } else { "Unified" };
    let ws_tag = if model.diff_opts.ignore_whitespace {
        " · -w"
    } else {
        ""
    };

    if model.view() == WorkspaceView::Repo
        && let Some(inspector) = &model.history.inspector
    {
        let title = format!(
            " {} {} ",
            inspector.detail.short_oid, inspector.detail.subject
        );
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .style(t.surface_style())
            .border_style(t.border_style(active));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        crate::history_view::render_inspector(model, frame, inner);
        return;
    }
    let title = if model.main_view_mode == MainViewMode::Source {
        let blame = if model.blame.shown { " · Blame" } else { "" };
        let rev = model
            .source_rev
            .as_deref()
            .map(|rev| format!(" @ {}", rev.chars().take(8).collect::<String>()))
            .unwrap_or_default();
        match &model.source_view {
            Some(sv) => format!(
                " {} [Source{rev}{blame} · {} lines] ",
                sv.path,
                sv.blob.text.lines().count()
            ),
            None => " Source ".to_string(),
        }
    } else {
        match &model.focused {
            Some(f) => {
                let hunk_info = if f.hunk_progress.total_hunks > 0 {
                    format!(
                        " ({}/{} hunks · {} stale)",
                        f.hunk_progress.reviewed_hunks,
                        f.hunk_progress.total_hunks,
                        f.hunk_progress.stale_hunks
                    )
                } else {
                    String::new()
                };
                if f.stat.is_submodule() {
                    // No lines, so no layout to name.
                    format!(" {} [Submodule] ", f.stat.path)
                } else {
                    format!(" {} [{layout_tag}{ws_tag}]{hunk_info} ", f.stat.path)
                }
            }
            None => format!(" Diff [{layout_tag}] "),
        }
    };
    let title = crate::preview::pane_title(model).unwrap_or(title);

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(t.border_style(active));

    let full_inner = block.inner(block_area);
    frame.render_widget(block, block_area);
    if rail_visible {
        let rail_strip = Rect {
            x: area.right().saturating_sub(1),
            y: area.y,
            width: 1,
            height: area.height,
        };
        let buf = frame.buffer_mut();
        for y in rail_strip.y..rail_strip.bottom() {
            buf[(rail_strip.x, y)]
                .set_symbol(" ")
                .set_style(t.surface_style());
        }
    }

    // Find is a bar at the bottom of the pane, as in vim: the lines above it do not move and
    // the match the reader walks to stays in the rows the bar leaves.
    let find_open =
        model.overlay == Overlay::FindInFile && model.main_view_mode == MainViewMode::Source;
    let inner = if find_open {
        Rect {
            height: full_inner.height.saturating_sub(1),
            ..full_inner
        }
    } else {
        full_inner
    };

    let height = inner.height as usize;
    if height == 0 {
        return;
    }

    if model.loading_file {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " Loading diff...",
                Style::default().fg(t.warn),
            ))
            .style(t.surface_style()),
            inner,
        );
        return;
    }

    if model.preview.active {
        crate::preview::render_preview(model, frame, area, inner);
        return;
    }

    if model.diff_rows.is_empty() {
        let empty = if model.view() == WorkspaceView::Repo {
            " Select a repository file to read it."
        } else {
            " Select a file to inspect its diff."
        };
        frame.render_widget(
            Paragraph::new(Line::styled(empty, Style::default().fg(t.muted)))
                .style(t.surface_style()),
            inner,
        );
        return;
    }

    // The blame strip under the rows names the cursor line's commit; the rows take the row
    // above it.
    let strip_area = Rect {
        x: inner.x,
        y: inner.bottom().saturating_sub(1),
        width: inner.width,
        height: 1,
    };
    let strip = crate::blame_view::strip_line(model, inner.width as usize);
    let inner = if strip.is_some() {
        Rect {
            height: inner.height.saturating_sub(1),
            ..inner
        }
    } else {
        inner
    };

    // The cursor stays in view: it moves with the wheel, so a key never acts on a row the
    // reader cannot see.
    let len = model.diff_rows.len();
    model.diff_cursor = model.diff_cursor.min(len - 1);
    if model.diff_cursor < model.diff_scroll {
        model.diff_scroll = model.diff_cursor;
    } else if model.diff_cursor >= model.diff_scroll + height {
        model.diff_scroll = model.diff_cursor + 1 - height;
    }
    let mut fitting = height;
    if model.soft_wrap {
        // A row is as tall as it wraps to: the last rows can be scrolled into view, the
        // cursor's row stays in view, and the rows that fit are counted in screen rows.
        let rows_of = |model: &AppModel, idx: usize| {
            wrapped_rows(
                diff_row_line(model, &t, idx, inner.y, inner, active),
                inner.width,
            )
        };
        let mut last_page = len;
        let mut filled = 0;
        while last_page > 0 {
            let rows = rows_of(model, last_page - 1);
            if filled + rows > height {
                break;
            }
            filled += rows;
            last_page -= 1;
        }
        model.diff_scroll = model.diff_scroll.min(last_page.min(len - 1));
        if model.diff_cursor >= model.diff_scroll {
            let mut used: usize = (model.diff_scroll..=model.diff_cursor)
                .map(|idx| rows_of(model, idx))
                .sum();
            while used > height && model.diff_scroll < model.diff_cursor {
                used -= rows_of(model, model.diff_scroll);
                model.diff_scroll += 1;
            }
        }
        let mut used = 0;
        fitting = 0;
        for idx in model.diff_scroll..len {
            used += rows_of(model, idx);
            if used > height {
                break;
            }
            fitting += 1;
        }
        fitting = fitting.max(1);
    }
    model.diff_viewport = fitting;

    let start = model.diff_scroll;
    let end = (start + height).min(len);
    let mut rendered: Vec<Line<'static>> = Vec::with_capacity(end - start);
    for abs_idx in start..end {
        let row_y = inner.y.saturating_add((abs_idx - start) as u16);
        rendered.push(diff_row_line(model, &t, abs_idx, row_y, inner, active));
    }

    // Where each row is drawn, for the mouse: a row is as tall as it wraps to.
    let mut y = inner.y;
    for (offset, line) in rendered.iter().enumerate() {
        if y >= inner.bottom() {
            break;
        }
        let rows = if model.soft_wrap {
            wrapped_rows(line.clone(), inner.width)
        } else {
            1
        };
        let rows = u16::try_from(rows).unwrap_or(u16::MAX);
        model
            .hits
            .add_row(inner, y, rows, Hit::DiffRow(start + offset));
        // The blame gutter of a source line opens the commit that last changed it.
        let blame_cells = if model.view() == WorkspaceView::Repo
            && model.main_view_mode == MainViewMode::Source
            && model.blame.shown
        {
            crate::blame_view::gutter_width(inner.width as usize)
        } else {
            0
        };
        if blame_cells > 0
            && let Some(DiffVisualRow::SourceLine { line_no, .. }) =
                model.diff_rows.get(start + offset)
            && crate::blame_view::commit_at(model, *line_no).is_some()
        {
            model.hits.add(
                Rect {
                    x: inner.x,
                    y,
                    width: u16::try_from(blame_cells).unwrap_or(u16::MAX),
                    height: rows,
                },
                Hit::Blame {
                    row: start + offset,
                    line: *line_no,
                },
            );
        }
        // The gutter of a source line is a pressable way back to Review View.
        if model.view() == WorkspaceView::Repo
            && let Some(DiffVisualRow::SourceLine { line_no, .. }) =
                model.diff_rows.get(start + offset)
            && model
                .source_gutter
                .as_ref()
                .is_some_and(|gutter| gutter.at(*line_no).is_some_and(|line| line.is_marked()))
        {
            model.hits.add(
                Rect {
                    x: inner
                        .x
                        .saturating_add(u16::try_from(blame_cells).unwrap_or(u16::MAX)),
                    y,
                    width: inner.width.min(2),
                    height: rows,
                },
                Hit::Gutter {
                    row: start + offset,
                    line: *line_no,
                },
            );
        }
        y = y.saturating_add(rows);
    }

    let mut para = Paragraph::new(rendered).style(t.surface_style());
    if model.soft_wrap {
        para = para.wrap(Wrap { trim: false });
    }
    frame.render_widget(para, inner);
    render_scrollbar(
        frame,
        &t,
        border_track(block_area, inner),
        t.border_style(active),
        model.diff_rows.len(),
        height,
        model.diff_scroll,
    );
    if rail_visible {
        let rail_area = Rect {
            x: area.right().saturating_sub(1),
            y: inner.y,
            width: 1,
            height: inner.height,
        };
        render_overview_rail(model, frame, &t, rail_area);
    }
    if let Some(line) = strip {
        frame.render_widget(Paragraph::new(line).style(t.surface_style()), strip_area);
    }
    if find_open {
        let bar = Rect {
            y: full_inner.y + full_inner.height.saturating_sub(1),
            height: 1,
            ..full_inner
        };
        render_find_bar(model, frame, &t, bar);
    }
}

/// Draws the 1-column overview rail on the right edge of the diff/source pane, beside the
/// scroll thumb.
fn render_overview_rail(model: &AppModel, frame: &mut Frame<'_>, t: &TuiTheme, area: Rect) {
    use glintdiff_core::overview_rail::{BucketWinner, HunkMarkKind};

    if area.width == 0 || area.height == 0 {
        return;
    }
    model.hits.add(
        area,
        Hit::OverviewRail {
            top: area.y,
            height: area.height,
        },
    );
    let buckets = model.overview_buckets(usize::from(area.height));
    let buf = frame.buffer_mut();
    for row_idx in 0..usize::from(area.height) {
        let y = area.y.saturating_add(row_idx as u16);
        let cell = &mut buf[(area.x, y)];
        let Some(winner) = buckets.get(row_idx).and_then(|b| b.winner()) else {
            cell.set_symbol(" ").set_style(t.surface_style());
            continue;
        };
        if t.no_color {
            let (sym, modifier) = match winner {
                BucketWinner::Comment => ("C", Modifier::BOLD),
                BucketWinner::GitHubThread => ("T", Modifier::BOLD),
                BucketWinner::FindMatch => ("/", Modifier::BOLD),
                BucketWinner::Hunk(h) => {
                    let s = match h.kind {
                        HunkMarkKind::Added => "+",
                        HunkMarkKind::Deleted => "-",
                        HunkMarkKind::Changed => "~",
                    };
                    let m = if h.reviewed {
                        Modifier::DIM
                    } else {
                        Modifier::empty()
                    };
                    (s, m)
                }
            };
            cell.set_symbol(sym)
                .set_style(Style::default().add_modifier(modifier));
            continue;
        }
        match winner {
            BucketWinner::Comment => {
                cell.set_symbol("▐")
                    .set_style(Style::default().fg(t.overview_comment).bg(t.bg));
            }
            BucketWinner::GitHubThread => {
                cell.set_symbol("▐")
                    .set_style(Style::default().fg(t.overview_thread).bg(t.bg));
            }
            BucketWinner::FindMatch => {
                cell.set_symbol("▐")
                    .set_style(Style::default().fg(t.overview_find).bg(t.bg));
            }
            BucketWinner::Hunk(h) => {
                let add = if h.reviewed {
                    t.overview_add_reviewed
                } else {
                    t.overview_add
                };
                let del = if h.reviewed {
                    t.overview_del_reviewed
                } else {
                    t.overview_del
                };
                match h.kind {
                    HunkMarkKind::Added => {
                        cell.set_symbol("▐")
                            .set_style(Style::default().fg(add).bg(t.bg));
                    }
                    HunkMarkKind::Deleted => {
                        cell.set_symbol("▐")
                            .set_style(Style::default().fg(del).bg(t.bg));
                    }
                    HunkMarkKind::Changed => {
                        // Left half delete colour, right half add colour in one column.
                        cell.set_symbol("▌")
                            .set_style(Style::default().fg(del).bg(add));
                    }
                }
            }
        }
    }
}

/// Find's one-line bar at the bottom of the main pane.
fn render_find_bar(model: &AppModel, frame: &mut Frame<'_>, t: &TuiTheme, area: Rect) {
    let query = model.find_query().cloned().unwrap_or_default();
    let flags = match (query.options.regex, query.options.case_sensitive) {
        (true, true) => "regex · aa",
        (true, false) => "regex · Aa",
        (false, true) => "literal · aa",
        (false, false) => "literal · Aa",
    };
    let count = model
        .find
        .as_ref()
        .map(|find| find.count_label())
        .unwrap_or_default();
    let line = Line::from(vec![
        Span::styled(
            " Find ",
            Style::default()
                .fg(t.on_accent)
                .bg(t.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {} ", query.text), Style::default().fg(t.ink)),
        Span::styled("█", Style::default().fg(t.accent)),
        Span::styled(format!("  {count}"), Style::default().fg(t.muted)),
        Span::styled(
            format!("  [{flags}]  Enter/Tab next · S-Tab prev · Alt-r regex · Alt-c case · Esc"),
            Style::default().fg(t.muted),
        ),
    ]);
    frame.render_widget(Paragraph::new(line).style(t.panel_style()), area);
}

/// The line of row `abs_idx` of the main pane, as drawn on the screen row `row_y` of `inner`.
/// Under soft wrap nothing is placed by position, so the line can also be built only to learn
/// how many rows it wraps to.
fn diff_row_line(
    model: &AppModel,
    t: &TuiTheme,
    abs_idx: usize,
    row_y: u16,
    inner: Rect,
    active: bool,
) -> Line<'static> {
    let Some(row) = model.diff_rows.get(abs_idx) else {
        return Line::default();
    };
    let is_cur = active && abs_idx == model.diff_cursor;
    let col_width = inner.width as usize;
    let line = match row {
        DiffVisualRow::ExpandGap { hidden_lines, .. } => Line::from(vec![Span::styled(
            format!(
                "  ... {hidden_lines} hidden lines (press Enter/E to expand +20, F for full file) ..."
            ),
            Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
        )]),
        DiffVisualRow::HunkHeader {
            hunk_index,
            header,
            status,
        } => Line::from(vec![
            Span::styled(
                format!(" [{}] Hunk #{} ", status.badge(), hunk_index + 1),
                Style::default()
                    .fg(t.status_color(*status))
                    .bg(t.hunk_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{header} "),
                Style::default().fg(t.hunk_fg).bg(t.hunk_bg),
            ),
        ]),
        DiffVisualRow::UnifiedLine { line, .. } => {
            render_unified_line(line, &model.old_syntax, &model.new_syntax, t)
        }
        DiffVisualRow::SplitRow { row, .. } => {
            render_split_row(row, col_width, &model.old_syntax, &model.new_syntax, t)
        }
        DiffVisualRow::SourceLine { line_no, content } => {
            let syn = model
                .source_syntax
                .get(line_no.saturating_sub(1) as usize)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut spans = Vec::new();
            if model.view() == WorkspaceView::Repo && model.blame.shown {
                spans.extend(crate::blame_view::line_spans(
                    model,
                    t,
                    *line_no,
                    inner.width as usize,
                ));
            }
            if model.view() == WorkspaceView::Repo {
                let mark = model
                    .source_gutter
                    .as_ref()
                    .and_then(|gutter| gutter.at(*line_no))
                    .copied()
                    .unwrap_or_default();
                let bar_style = match mark.change {
                    SourceGutterChange::Added => Style::default().fg(t.good),
                    SourceGutterChange::Modified => Style::default().fg(t.warn),
                    SourceGutterChange::Unchanged if mark.deleted_before || mark.deleted_after => {
                        Style::default().fg(t.crit)
                    }
                    SourceGutterChange::Unchanged => Style::default().fg(t.muted),
                };
                spans.push(Span::styled(
                    format!("{} ", mark.bar()),
                    bar_style.add_modifier(Modifier::BOLD),
                ));
                if mark.comments > 0 {
                    spans.push(Span::styled("●", Style::default().fg(t.info)));
                } else {
                    spans.push(Span::raw(" "));
                }
            }
            spans.push(Span::styled(
                format!("{line_no:>5} │ "),
                Style::default().fg(t.muted),
            ));
            // The matches are in document order: the row asks for its line by binary search,
            // not by walking the whole list.
            let find_matches = model
                .find
                .as_ref()
                .filter(|find| !find.query.text.is_empty())
                .map(|find| find.matches_on_line(*line_no))
                .unwrap_or(&[]);
            if !find_matches.is_empty() {
                let current = model
                    .find
                    .as_ref()
                    .and_then(InFileFind::current_match)
                    .filter(|found| found.line == *line_no);
                spans.extend(source_find_spans(content, find_matches, current, t));
            } else {
                spans.extend(build_highlighted_code_spans(
                    content,
                    &[],
                    syn,
                    t.bg,
                    t.bg,
                    None,
                    t,
                ));
            }
            Line::from(spans)
        }
        DiffVisualRow::InlineComment { comment } => card_outline(
            render_inline_comment(comment, &model.clock, t),
            CardEdge::Top,
            t.comment_border,
            t.comment_bg,
            inner.width,
        ),
        DiffVisualRow::CommentEnd => card_outline(
            Line::default(),
            CardEdge::Bottom,
            t.comment_border,
            t.comment_bg,
            inner.width,
        ),
        DiffVisualRow::CommentText { body, line, reply } => {
            let indent = if *reply {
                REPLY_BODY_INDENT
            } else {
                COMMENT_BODY_INDENT
            };
            let lines = comment_view::body_lines(
                &model.comment_bodies,
                body,
                model.diff_comment_layout(indent),
            );
            let background = Style::default().bg(t.comment_bg);
            match lines.get(*line) {
                Some(laid_out) => {
                    let y = row_y;
                    // Rows are where they are drawn only while no line above them wraps.
                    if !model.soft_wrap {
                        for link in &laid_out.links {
                            let x = inner
                                .x
                                .saturating_add(indent as u16)
                                .saturating_add(link.start);
                            model.links.place(x, y, &link.text, &link.url);
                        }
                        // The underlined text of a body is its writer's: only placed
                        // links count.
                        model.links.mark_foreign(Rect {
                            y,
                            height: 1,
                            ..inner
                        });
                    }
                    card_outline(
                        comment_view::card_line(&laid_out.line, indent, background, inner.width),
                        CardEdge::Side,
                        t.comment_border,
                        t.comment_bg,
                        inner.width,
                    )
                }
                None => card_outline(
                    Line::default(),
                    CardEdge::Side,
                    t.comment_border,
                    t.comment_bg,
                    inner.width,
                ),
            }
        }
        DiffVisualRow::CommentReply {
            author,
            kind,
            created_at,
        } => card_outline(
            comment_view::fill(
                Line::from(vec![
                    Span::styled("    ↳ ", Style::default().fg(t.muted).bg(t.comment_bg)),
                    Span::styled(
                        author.clone(),
                        Style::default()
                            .fg(t.ink_secondary)
                            .bg(t.comment_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" ({kind}) · {}", model.clock.short(*created_at)),
                        Style::default().fg(t.muted).bg(t.comment_bg),
                    ),
                ]),
                Style::default().bg(t.comment_bg),
                inner.width,
            ),
            CardEdge::Side,
            t.comment_border,
            t.comment_bg,
            inner.width,
        ),
        DiffVisualRow::ThreadHeading { thread, copy_of } => {
            let mut line = card_outline(
                render_thread_heading(model, *thread, *copy_of, t),
                CardEdge::Top,
                t.github_border,
                t.comment_bg,
                inner.width,
            );
            // Rows are where they are drawn only while no line above them wraps.
            if !model.soft_wrap
                && let Some(thread) = model.pr_threads().get(*thread)
            {
                let shown = glintdiff_core::review_threads::ShownThread {
                    thread,
                    copy_of: *copy_of,
                };
                place_thread_link(model, shown, &mut line, inner.x, row_y);
            }
            line
        }
        DiffVisualRow::ThreadNote { text } => card_outline(
            comment_view::fill(
                Line::from(Span::styled(
                    format!("    {text}"),
                    Style::default().fg(t.warn).bg(t.comment_bg),
                )),
                Style::default().bg(t.comment_bg),
                inner.width,
            ),
            CardEdge::Side,
            t.github_border,
            t.comment_bg,
            inner.width,
        ),
        DiffVisualRow::ThreadAuthor { author, created_at } => card_outline(
            comment_view::fill(
                Line::from(vec![
                    Span::styled("    ↳ ", Style::default().fg(t.muted).bg(t.comment_bg)),
                    Span::styled(
                        format!("@{author}"),
                        Style::default()
                            .fg(t.ink_secondary)
                            .bg(t.comment_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" · {}", model.clock.short(*created_at)),
                        Style::default().fg(t.muted).bg(t.comment_bg),
                    ),
                ]),
                Style::default().bg(t.comment_bg),
                inner.width,
            ),
            CardEdge::Side,
            t.github_border,
            t.comment_bg,
            inner.width,
        ),
        DiffVisualRow::ThreadText { body, line, reply } => {
            let indent = crate::state::thread_body_indent(*reply);
            let lines = comment_view::body_lines(
                &model.comment_bodies,
                body,
                model.diff_comment_layout(indent),
            );
            let background = Style::default().bg(t.comment_bg);
            match lines.get(*line) {
                Some(laid_out) => {
                    if !model.soft_wrap {
                        for link in &laid_out.links {
                            let x = inner
                                .x
                                .saturating_add(indent as u16)
                                .saturating_add(link.start);
                            model.links.place(x, row_y, &link.text, &link.url);
                        }
                        model.links.mark_foreign(Rect {
                            y: row_y,
                            height: 1,
                            ..inner
                        });
                    }
                    card_outline(
                        comment_view::card_line(&laid_out.line, indent, background, inner.width),
                        CardEdge::Side,
                        t.github_border,
                        t.comment_bg,
                        inner.width,
                    )
                }
                None => card_outline(
                    Line::default(),
                    CardEdge::Side,
                    t.github_border,
                    t.comment_bg,
                    inner.width,
                ),
            }
        }
        DiffVisualRow::ThreadEnd => card_outline(
            Line::default(),
            CardEdge::Bottom,
            t.github_border,
            t.comment_bg,
            inner.width,
        ),
        DiffVisualRow::Notice { text } => Line::from(Span::styled(
            format!(" {text}"),
            Style::default().fg(t.warn),
        )),
        DiffVisualRow::Detail { label, value } => Line::from(vec![
            Span::styled(format!("   {label:<10} "), Style::default().fg(t.muted)),
            Span::styled(value.clone(), Style::default().fg(t.ink)),
        ]),
        DiffVisualRow::Hint { text } => Line::from(Span::styled(
            format!(" {text}"),
            Style::default().fg(t.muted),
        )),
    };

    let is_highlighted = model.highlighted_line.as_ref().is_some_and(|(hp, hl, hs)| {
        model.focused_path.as_deref() == Some(hp.as_str())
            && match (row, *hs) {
                (DiffVisualRow::UnifiedLine { line, .. }, DiffSide::New) => {
                    line.new_line == Some(*hl)
                }
                (DiffVisualRow::UnifiedLine { line, .. }, DiffSide::Old) => {
                    line.old_line == Some(*hl)
                }
                (DiffVisualRow::SplitRow { row, .. }, DiffSide::New) => {
                    row.right.as_ref().and_then(|l| l.new_line) == Some(*hl)
                }
                (DiffVisualRow::SplitRow { row, .. }, DiffSide::Old) => {
                    row.left.as_ref().and_then(|l| l.old_line) == Some(*hl)
                }
                _ => false,
            }
    });

    if is_cur {
        fill_row(line, t.cursor_style(), inner.width)
    } else if is_highlighted {
        fill_row(
            line,
            Style::default().bg(t.hunk_bg).add_modifier(Modifier::BOLD),
            inner.width,
        )
    } else {
        line
    }
}

/// How many screen rows `line` takes in a pane `width` wide under soft wrap.
fn wrapped_rows(line: Line<'static>, width: u16) -> usize {
    Paragraph::new(line)
        .wrap(Wrap { trim: false })
        .line_count(width)
        .max(1)
}

fn render_unified_line(
    line: &DiffLine,
    old_syntax: &[Vec<SyntaxSpan>],
    new_syntax: &[Vec<SyntaxSpan>],
    t: &TuiTheme,
) -> Line<'static> {
    let old_no = line
        .old_line
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".to_string());
    let new_no = line
        .new_line
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".to_string());

    let (sign, bg, emph_bg, sign_color, syn_spans) = match line.kind {
        DiffLineKind::Context => (
            " ",
            t.bg,
            t.bg,
            t.muted,
            line.new_line
                .and_then(|n| new_syntax.get(n.saturating_sub(1) as usize)),
        ),
        DiffLineKind::Added => (
            "+",
            t.add_bg,
            t.add_emph_bg,
            t.add_sign,
            line.new_line
                .and_then(|n| new_syntax.get(n.saturating_sub(1) as usize)),
        ),
        DiffLineKind::Deleted => (
            "-",
            t.del_bg,
            t.del_emph_bg,
            t.del_sign,
            line.old_line
                .and_then(|n| old_syntax.get(n.saturating_sub(1) as usize)),
        ),
    };

    let mut spans = vec![
        Span::styled(
            format!("{old_no} {new_no} "),
            Style::default().fg(t.muted).bg(t.bg),
        ),
        Span::styled(format!("{sign} "), Style::default().fg(sign_color).bg(bg)),
    ];
    spans.extend(build_highlighted_code_spans(
        &line.content,
        &line.inline_spans,
        syn_spans.map(Vec::as_slice).unwrap_or(&[]),
        bg,
        emph_bg,
        None,
        t,
    ));
    Line::from(spans)
}

fn render_split_row(
    row: &glintdiff_core::diff::SideBySideRow,
    total_width: usize,
    old_syntax: &[Vec<SyntaxSpan>],
    new_syntax: &[Vec<SyntaxSpan>],
    t: &TuiTheme,
) -> Line<'static> {
    let half = total_width.saturating_sub(3) / 2;
    let code_width = half.saturating_sub(7);

    let mut spans = Vec::new();
    render_half_cell(
        row.left.as_ref(),
        true,
        code_width,
        old_syntax,
        t,
        &mut spans,
    );
    spans.push(Span::styled(" │ ", Style::default().fg(t.border).bg(t.bg)));
    render_half_cell(
        row.right.as_ref(),
        false,
        code_width,
        new_syntax,
        t,
        &mut spans,
    );

    Line::from(spans)
}

fn render_half_cell(
    cell: Option<&DiffLine>,
    is_left: bool,
    code_width: usize,
    syntax: &[Vec<SyntaxSpan>],
    t: &TuiTheme,
    out: &mut Vec<Span<'static>>,
) {
    let Some(line) = cell else {
        out.push(Span::styled(
            " ".repeat(code_width + 7),
            Style::default().bg(t.panel),
        ));
        return;
    };

    let line_no = if is_left {
        line.old_line
    } else {
        line.new_line
    };
    let no_str = line_no
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".to_string());

    let (sign, bg, emph_bg, sign_color) = match line.kind {
        DiffLineKind::Context => (" ", t.bg, t.bg, t.muted),
        DiffLineKind::Added => ("+", t.add_bg, t.add_emph_bg, t.add_sign),
        DiffLineKind::Deleted => ("-", t.del_bg, t.del_emph_bg, t.del_sign),
    };

    out.push(Span::styled(
        format!("{no_str} "),
        Style::default().fg(t.muted).bg(t.bg),
    ));
    out.push(Span::styled(
        format!("{sign} "),
        Style::default().fg(sign_color).bg(bg),
    ));

    let syn = line_no
        .and_then(|n| syntax.get(n.saturating_sub(1) as usize))
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let truncated = truncate_to_chars(&line.content, code_width);
    let pad = code_width.saturating_sub(truncated.chars().count());
    out.extend(build_highlighted_code_spans(
        truncated,
        &line.inline_spans,
        syn,
        bg,
        emph_bg,
        Some(truncated.len()),
        t,
    ));
    if pad > 0 {
        out.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }
}

/// Finds the span that covers each piece of a line, for pieces taken from left to right.
///
/// Spans that are in order and do not overlap, which is what the tokenizers and the word diff
/// produce, are followed with a cursor, so a line costs its length however many spans it has.
/// Any other set of spans is searched for every piece, as the first match in the order given.
struct Covering<'a, T> {
    spans: &'a [T],
    bounds: fn(&T) -> (usize, usize),
    in_order: bool,
    next: usize,
}

impl<'a, T> Covering<'a, T> {
    fn new(spans: &'a [T], bounds: fn(&T) -> (usize, usize)) -> Self {
        let in_order = spans.iter().all(|s| bounds(s).0 <= bounds(s).1)
            && spans.windows(2).all(|w| bounds(&w[0]).1 <= bounds(&w[1]).0);
        Self {
            spans,
            bounds,
            in_order,
            next: 0,
        }
    }

    /// The first span accepted by `keep` that covers `a..b`. `a` never goes down between
    /// calls.
    fn find(&mut self, a: usize, b: usize, keep: impl Fn(&T) -> bool) -> Option<&'a T> {
        let bounds = self.bounds;
        let covers = |s: &T| {
            let (start, end) = bounds(s);
            start <= a && end >= b
        };
        if !self.in_order {
            return self.spans.iter().find(|s| keep(s) && covers(s));
        }
        // Spans that end at or before `a` cover nothing from here on; of the rest only the
        // first can start at or before `a`.
        while self.spans.get(self.next).is_some_and(|s| bounds(s).1 <= a) {
            self.next += 1;
        }
        self.spans.get(self.next).filter(|s| keep(s) && covers(s))
    }
}

pub(crate) fn build_highlighted_code_spans(
    text: &str,
    inline_spans: &[glintdiff_core::diff::InlineSpan],
    syntax_spans: &[SyntaxSpan],
    base_bg: Color,
    emph_bg: Color,
    byte_limit: Option<usize>,
    t: &TuiTheme,
) -> Vec<Span<'static>> {
    let limit = byte_limit.unwrap_or(text.len()).min(text.len());
    if limit == 0 {
        return vec![Span::styled(String::new(), Style::default().bg(base_bg))];
    }

    // Collect boundary offsets from both syntax spans and intra-line emphasis spans.
    let mut cuts = vec![0usize, limit];
    for s in inline_spans {
        if s.start < limit && text.is_char_boundary(s.start) {
            cuts.push(s.start);
        }
        let e = s.end.min(limit);
        if e <= limit && text.is_char_boundary(e) {
            cuts.push(e);
        }
    }
    for s in syntax_spans {
        if s.start < limit && text.is_char_boundary(s.start) {
            cuts.push(s.start);
        }
        let e = s.end.min(limit);
        if e <= limit && text.is_char_boundary(e) {
            cuts.push(e);
        }
    }
    cuts.sort_unstable();
    cuts.dedup();

    let emph_mod = t.diff_emph_modifier();
    let mut out = Vec::with_capacity(cuts.len());
    let mut emphasis = Covering::new(inline_spans, |s| (s.start, s.end));
    let mut syntax = Covering::new(syntax_spans, |s| (s.start, s.end));
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        let emph = emphasis.find(a, b, |s| s.emphasized).is_some();
        let syn_kind = syntax
            .find(a, b, |_| true)
            .map(|s| s.kind)
            .unwrap_or(SyntaxTokenKind::Plain);

        let mut style =
            Style::default()
                .fg(t.syntax_color(syn_kind))
                .bg(if emph { emph_bg } else { base_bg });
        if emph {
            style = style.add_modifier(emph_mod);
        }
        out.push(Span::styled(text[a..b].to_string(), style));
    }
    out
}

/// The composer's labels on one line, in the order `Tab` cycles them: the selected one bold in
/// its colour, the others in the muted colour (dim without colours), and ` · blocking` after
/// them when the comment blocks. Bold tells them apart without colour.
fn composer_tag_line(pick: &LabelPick, labels: &LabelSet, t: &TuiTheme) -> Line<'static> {
    let selected = pick.label();
    let mut spans = Vec::new();
    for choice in labels.choices() {
        let tag = choice.name;
        spans.push(Span::raw(" "));
        let style = if tag == selected {
            Style::default()
                .fg(t.tag_color(tag))
                .add_modifier(Modifier::BOLD)
        } else {
            // `muted` is the dim colour; without colours, DIM says it.
            let style = Style::default().fg(t.muted);
            if t.no_color {
                style.add_modifier(Modifier::DIM)
            } else {
                style
            }
        };
        spans.push(Span::styled(display_name(tag), style));
        spans.push(Span::raw(" "));
    }
    // A comment that blocks says so in words, after the row.
    spans.push(blocking_chip(pick.blocks(labels), t));
    Line::from(spans)
}

/// ` · blocking` after a comment's label when it blocks, in the colour of a problem: a
/// blocking comment says so in words, not only by its label's colour. Empty otherwise.
pub(crate) fn blocking_chip(blocking: bool, t: &TuiTheme) -> Span<'static> {
    if blocking {
        Span::styled(
            " · blocking",
            Style::default().fg(t.crit).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::raw("")
    }
}

/// What follows a card's state on its heading: "published to GitHub" for a comment that can
/// no longer be edited here, then when it was written and last edited, all in the muted
/// colour. Part of the heading line, so a card is as tall with them as without.
fn card_times(comment: &ReviewComment, clock: &Clock, t: &TuiTheme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if comment.github_comment_id.is_some() {
        spans.push(Span::styled(
            " · published to GitHub",
            Style::default().fg(t.info),
        ));
    }
    spans.push(Span::styled(
        format!(
            " · {}",
            clock.card_line(comment.created_at, comment.edited_at)
        ),
        Style::default().fg(t.muted),
    ));
    spans
}

/// The heading of a comment card: its tag and state. The body and the replies are rows of
/// their own under it. [`card_outline`] sets it in the top edge of the card.
fn render_inline_comment(comment: &ReviewComment, clock: &Clock, t: &TuiTheme) -> Line<'static> {
    let tag_color = t.tag_color(&comment.label);
    let state_color = match comment.state {
        CommentState::Open => t.warn,
        CommentState::Addressed => t.info,
        CommentState::Resolved => t.good,
    };
    let folded = glintdiff_core::comment_fold::is_folded(comment);
    // A folded card is marked as one, and its heading says what is folded away.
    let marker = if folded { " ▸ " } else { " ● " };
    let line = Line::from(vec![
        Span::styled(marker, Style::default().fg(tag_color).bg(t.comment_bg)),
        Span::styled(
            display_name(&comment.label),
            Style::default()
                .fg(tag_color)
                .bg(t.comment_bg)
                .add_modifier(Modifier::BOLD),
        ),
        blocking_chip(comment.blocking, t).patch_style(Style::default().bg(t.comment_bg)),
        Span::styled(
            format!(" ({})", comment.state.as_str()),
            Style::default().fg(state_color).bg(t.comment_bg),
        ),
    ]);
    let mut line = line;
    line.spans.extend(
        card_times(comment, clock, t)
            .into_iter()
            .map(|span| span.patch_style(Style::default().bg(t.comment_bg))),
    );
    if folded {
        line.spans.extend(folded_summary(comment, t));
    }
    line.spans
        .push(Span::styled(" ", Style::default().bg(t.comment_bg)));
    line
}

/// The heading of the card of thread `index` of the pull request: `GitHub`, who started it
/// (or, for the replies to a comment of the reviewer's, who replied first) and when, whether
/// it is resolved or outdated, and for a folded card what is folded away.
fn render_thread_heading(
    model: &AppModel,
    index: usize,
    copy_of: Option<i64>,
    t: &TuiTheme,
) -> Line<'static> {
    let bg = t.comment_bg;
    let Some(thread) = model.pr_threads().get(index) else {
        return Line::default();
    };
    let shown = glintdiff_core::review_threads::ShownThread { thread, copy_of };
    let folded = model.thread_folds.is_folded(thread);
    let mut spans = thread_heading_spans(&shown, folded, &model.clock, t);
    for span in &mut spans {
        span.style = span.style.bg(bg);
    }
    if folded {
        spans.push(Span::styled(
            format!(" · {}", shown.folded_line()),
            Style::default().fg(t.ink_secondary).bg(bg),
        ));
    }
    spans.push(Span::styled(" ", Style::default().bg(bg)));
    Line::from(spans)
}

/// The words a thread's heading starts with, in the diff and in the Comments tab: a folded
/// or open marker, the `GitHub` chip, the author of the first comment it shows and when it
/// was written, and the `resolved` and `outdated` chips.
pub(crate) fn thread_heading_spans(
    shown: &glintdiff_core::review_threads::ShownThread<'_>,
    folded: bool,
    clock: &Clock,
    t: &TuiTheme,
) -> Vec<Span<'static>> {
    let thread = shown.thread;
    let mut spans = vec![
        Span::styled(
            if folded { " ▸ " } else { " ● " },
            Style::default().fg(t.github_border),
        ),
        Span::styled(
            "GitHub",
            Style::default()
                .fg(t.github_border)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(first) = shown.comments().first() {
        let lead = if shown.copy_of.is_some() {
            " reply by @"
        } else {
            " @"
        };
        spans.push(Span::styled(
            format!("{lead}{}", first.author),
            Style::default()
                .fg(t.ink_secondary)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" · {}", clock.short(first.created_at)),
            Style::default().fg(t.muted),
        ));
    }
    if thread.is_resolved {
        spans.push(Span::styled(" resolved", Style::default().fg(t.good)));
    }
    if thread.is_outdated {
        spans.push(Span::styled(" outdated", Style::default().fg(t.warn)));
    }
    spans
}

/// Which part of a comment card's outline a row of the card draws.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CardEdge {
    /// The heading, set in the top edge: `┌─ ● Question (open) · 2h ago ─────┐`.
    Top,
    /// A row of text: its first and last cell, both blank, become `│`.
    Side,
    /// The row under the card: `└──────┘`.
    Bottom,
}

/// Makes the `GitHub` word of a thread's heading, drawn as `line` from cell `x` of row `y`, a
/// link to the thread on its pull request's page, when GitHub gave an http(s) link to it.
fn place_thread_link(
    model: &AppModel,
    shown: glintdiff_core::review_threads::ShownThread<'_>,
    line: &mut Line<'static>,
    x: u16,
    y: u16,
) {
    // The thread's first comment, or, for the replies to a published comment, the first reply.
    let Some(url) = shown
        .thread
        .comments
        .first()
        .and_then(|c| c.url.as_deref())
        .or_else(|| shown.comments().first().and_then(|c| c.url.as_deref()))
        .filter(|url| glintdiff_core::references::is_http_url(url))
    else {
        return;
    };
    let mut at = x;
    for span in &mut line.spans {
        if span.content == "GitHub" {
            span.style = span.style.add_modifier(Modifier::UNDERLINED);
            model.links.place(at, y, "GitHub", url);
            return;
        }
        at = at.saturating_add(unicode_width::UnicodeWidthStr::width(span.content.as_ref()) as u16);
    }
}

/// Draws `line` as a row of a comment card's outline, `width` cells wide, in the theme's
/// colour for it, so a card stands apart from the code around it in every theme. Text that
/// does not fit is cut. A side row keeps every cell where it was but its first and its last,
/// so the links laid out on it stay on their cells.
fn card_outline(
    line: Line<'static>,
    edge: CardEdge,
    color: Color,
    bg: Color,
    width: u16,
) -> Line<'static> {
    let width = usize::from(width);
    if width < 4 {
        return line;
    }
    let border = Style::default().fg(color).bg(bg);
    let blank = Style::default().bg(bg);
    let mut spans = Vec::with_capacity(line.spans.len() + 3);
    match edge {
        CardEdge::Top => {
            spans.push(Span::styled("┌─", border));
            let (text, used) = cut_spans(line.spans, 0, width - 3);
            spans.extend(text);
            spans.push(Span::styled(
                "─".repeat((width - 3).saturating_sub(used)),
                border,
            ));
            spans.push(Span::styled("┐", border));
        }
        CardEdge::Side => {
            spans.push(Span::styled("│", border));
            let (text, used) = cut_spans(line.spans, 1, width - 2);
            spans.extend(text);
            spans.push(Span::styled(
                " ".repeat((width - 2).saturating_sub(used)),
                blank,
            ));
            spans.push(Span::styled("│", border));
        }
        CardEdge::Bottom => {
            spans.push(Span::styled("└", border));
            spans.push(Span::styled("─".repeat(width - 2), border));
            spans.push(Span::styled("┘", border));
        }
    }
    Line::from(spans)
}

/// The cells of `spans` from cell `skip` on, at most `max` of them, and how many cells they
/// take; a wide character that would straddle either end is left out. A character is as wide
/// as it makes the text before it grow, so `⚠` with the variation selector after it is two
/// cells, as the terminal draws it.
fn cut_spans(spans: Vec<Span<'static>>, skip: usize, max: usize) -> (Vec<Span<'static>>, usize) {
    use unicode_width::UnicodeWidthStr;
    let mut out = Vec::with_capacity(spans.len());
    let (mut at, mut used) = (0usize, 0usize);
    let mut before: Option<char> = None;
    let mut pair = String::with_capacity(8);
    'spans: for span in spans {
        let mut text = String::new();
        for ch in span.content.chars() {
            pair.clear();
            let w = match before {
                Some(prev) => {
                    pair.push(prev);
                    let alone = pair.width();
                    pair.push(ch);
                    pair.width().saturating_sub(alone)
                }
                None => {
                    pair.push(ch);
                    pair.width()
                }
            };
            before = Some(ch);
            let start = at;
            at += w;
            if start < skip {
                continue;
            }
            if used + w > max {
                if !text.is_empty() {
                    out.push(Span::styled(text, span.style));
                }
                break 'spans;
            }
            used += w;
            text.push(ch);
        }
        if !text.is_empty() {
            out.push(Span::styled(text, span.style));
        }
    }
    (out, used)
}

/// What the heading of a folded card adds: how many replies it has, whether one came after
/// its state last changed, and the first line of its text. The pane cuts what does not fit.
fn folded_summary(comment: &ReviewComment, t: &TuiTheme) -> Vec<Span<'static>> {
    use glintdiff_core::comment_fold;
    let bg = t.comment_bg;
    let mut spans = Vec::new();
    if let Some(count) = comment_fold::replies_count(comment) {
        spans.push(Span::styled(
            format!(" · {count}"),
            Style::default().fg(t.muted).bg(bg),
        ));
        if comment_fold::has_new_reply(comment) {
            spans.push(Span::styled(" · ", Style::default().fg(t.muted).bg(bg)));
            spans.push(Span::styled(
                comment_fold::NEW_REPLY,
                Style::default()
                    .fg(t.warn)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }
    let first = comment_fold::first_line(&comment.body);
    if !first.is_empty() {
        spans.push(Span::styled(
            format!(" — {first}"),
            Style::default().fg(t.ink_secondary).bg(bg),
        ));
    }
    spans
}

fn render_inspector(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = &model.tui_theme;
    let active = model.focus == FocusPane::Inspector;
    // Code Mode sets its tab apart: an amber border and its badge in the title.
    let code = model.code_mode() && model.inspector_tab == InspectorTab::Assistant;
    let tab_title = if code {
        // The badge first, so a narrow panel cuts the tab's name and not the mode.
        format!(
            " {} · Side panel: [{}] ",
            glintdiff_core::assistant::code_mode::CODE_MODE_BADGE,
            model.inspector_tab.title()
        )
    } else {
        format!(" Side panel: [{}] ", model.inspector_tab.title())
    };
    let border_style = if code {
        Style::default().fg(t.warn)
    } else {
        t.border_style(active)
    };
    let block = Block::default()
        .title(tab_title)
        .borders(Borders::ALL)
        .style(t.panel_style())
        .border_style(border_style);

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let tab_style = |tab: InspectorTab| {
        if model.inspector_tab == tab {
            t.badge_style()
        } else {
            Style::default().fg(t.muted)
        }
    };
    let labels: Vec<(String, InspectorTab)> = InspectorTab::tabs_for(model.view())
        .iter()
        .map(|tab| (format!(" {} ", tab.label()), *tab))
        .collect();
    // The tab row stays pinned; only the list below it scrolls.
    let tabs_area = Rect {
        height: inner.height.min(1),
        ..inner
    };
    let mut spans = Vec::with_capacity(labels.len() * 2);
    let mut x = tabs_area.x;
    for (label, tab) in &labels {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(label.clone(), tab_style(*tab)));
        let width = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
        let at = x.saturating_add(1);
        let right = tabs_area.right().min(at.saturating_add(width));
        if at < right {
            model.hits.add(
                Rect {
                    x: at,
                    width: right - at,
                    ..tabs_area
                },
                Hit::Tab(*tab),
            );
        }
        x = at.saturating_add(width);
    }
    let tabs = Line::from(spans);
    let body = Rect {
        y: inner.y.saturating_add(1),
        height: inner.height.saturating_sub(1),
        ..inner
    };
    frame.render_widget(Paragraph::new(tabs).style(t.panel_style()), tabs_area);
    if model.inspector_tab == InspectorTab::Assistant {
        // The assistant tab manages its own wrapping and scrolling below the tab bar.
        if body.height > 0 {
            render_assistant_tab(model, frame, body);
        }
        return;
    }
    if model.inspector_tab == InspectorTab::FileInfo {
        if body.height > 0 {
            crate::history_view::render_file_info(model, frame, body);
        }
        return;
    }
    if model.inspector_tab == InspectorTab::AstSymbols {
        // The symbols tab pins its filter row and builds only the rows in view.
        if body.height > 0 {
            render_symbols_tab(model, frame, area, body);
        }
        return;
    }
    if model.inspector_tab == InspectorTab::PrAndIssues {
        // The PR tab lays its rows out itself and scrolls by rows.
        render_pr_tab(model, frame, area, body);
        return;
    }
    if model.inspector_tab == InspectorTab::Comments {
        // Each comment is a card of rows; only the rows in view are built.
        render_comments_tab(model, frame, area, body);
    }
}

/// Cells the body of a comment is indented by in the Comments tab, and the body of a reply.
const TAB_BODY_INDENT: usize = 3;
const TAB_REPLY_INDENT: usize = 5;

/// One row of a card in the Comments tab.
enum CardRow<'a> {
    Heading(&'a ReviewComment),
    /// Where the comment is, under its heading.
    Location(&'a ReviewComment),
    Text {
        body: &'a str,
        line: usize,
        indent: usize,
    },
    Reply(&'a glintdiff_core::store::CommentReply),
    /// The heading of a thread from GitHub.
    ThreadHeading(ShownThread<'a>),
    /// Where the thread is, under its heading.
    ThreadLocation(&'a glintdiff_core::providers::PrReviewThread),
    /// Who wrote a later comment of a thread, and when.
    ThreadAuthor(&'a glintdiff_core::providers::PrThreadComment),
}

/// The rows of the card of `item` in the Comments tab, each body laid out by `count`.
fn tab_card_rows<'a>(
    model: &'a AppModel,
    item: &CommentItem<'a>,
    count: &dyn Fn(&str, usize) -> usize,
) -> Vec<CardRow<'a>> {
    let mut card = Vec::new();
    let text = |card: &mut Vec<CardRow<'a>>, body: &'a str, indent: usize| {
        card.extend((0..count(body, indent)).map(|line| CardRow::Text { body, line, indent }));
    };
    match item {
        CommentItem::Local(index) => {
            let Some(c) = model.all_comments.get(*index) else {
                return card;
            };
            card.push(CardRow::Heading(c));
            card.push(CardRow::Location(c));
            text(&mut card, &c.body, TAB_BODY_INDENT);
            for reply in &c.replies {
                card.push(CardRow::Reply(reply));
                text(&mut card, &reply.body, TAB_REPLY_INDENT);
            }
        }
        CommentItem::GitHub(shown) => {
            card.push(CardRow::ThreadHeading(*shown));
            card.push(CardRow::ThreadLocation(shown.thread));
            for (index, comment) in shown.comments().iter().enumerate() {
                if index > 0 {
                    card.push(CardRow::ThreadAuthor(comment));
                }
                text(
                    &mut card,
                    &comment.body,
                    if index > 0 {
                        TAB_REPLY_INDENT
                    } else {
                        TAB_BODY_INDENT
                    },
                );
            }
        }
    }
    card
}

/// The filter row of the Comments tab, shown while the review has threads from GitHub: the
/// three filters, the one in use highlighted and each one clickable, then how many comments
/// there are of each kind.
fn render_comment_filters(
    model: &AppModel,
    list: &review_threads::CommentList<'_>,
    frame: &mut Frame<'_>,
    area: Rect,
    t: &TuiTheme,
) {
    let mut spans = vec![Span::raw(" ")];
    let mut x = area.x.saturating_add(1);
    for filter in CommentFilter::ALL {
        let label = format!(" {} ", filter.label());
        let width = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
        let right = area.right().min(x.saturating_add(width));
        if x < right {
            model.hits.add(
                Rect {
                    x,
                    width: right - x,
                    ..area
                },
                Hit::CommentFilter(filter),
            );
        }
        spans.push(Span::styled(
            label,
            if filter == list.filter {
                t.badge_style()
            } else {
                Style::default().fg(t.muted)
            },
        ));
        spans.push(Span::raw(" "));
        x = x.saturating_add(width + 1);
    }
    if let Some(count) = review_threads::count_label(model.all_comments.len(), list.github_threads)
    {
        // Said only where the whole of it fits: a cut count reads as another number.
        let count = format!(" {count}");
        let width = unicode_width::UnicodeWidthStr::width(count.as_str()) as u16;
        if x.saturating_add(width) <= area.right() {
            spans.push(Span::styled(count, Style::default().fg(t.muted)));
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(t.panel_style()),
        area,
    );
}

/// The Comments tab: a card per comment of the reviewer's and per thread from GitHub, its
/// heading (tag or `GitHub`, state, where it is) the row the cursor rests on, then its body
/// and its replies as Markdown. Each body was laid out once for the panel's width; only the
/// rows in view are built.
fn render_comments_tab(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect, body: Rect) {
    let t = model.tui_theme.clone();
    let active = model.focus == FocusPane::Inspector;
    // The list is worked out once for the frame, from the fields it reads, so the tab's own
    // scroll state can still change below.
    let list = review_threads::comment_list(
        &model.all_comments,
        model
            .external
            .pull_request
            .as_ref()
            .map_or(&[][..], |pr| pr.threads.as_slice()),
        &model.comment_labels,
        model.comment_filter,
    );
    // The filters take the first row while there is something to filter.
    let body = if list.github_threads > 0 && body.height > 1 {
        render_comment_filters(model, &list, frame, Rect { height: 1, ..body }, &t);
        Rect {
            y: body.y + 1,
            height: body.height - 1,
            ..body
        }
    } else {
        body
    };
    let viewport = usize::from(body.height);
    if viewport == 0 {
        return;
    }
    let layout = |indent: usize| comment_view::BodyLayout {
        width: body.width.saturating_sub(indent as u16 + 1).max(1),
        links: comment_view::link_display(model.links.enabled),
        surface: crate::markdown_view::MdSurface::Panel,
        theme: &t,
        known: &model.external.links,
    };
    let count = |text: &str, indent: usize| {
        comment_view::body_lines(&model.comment_bodies, text, layout(indent)).len()
    };
    // How many rows each card takes, and where the card under the cursor starts and ends.
    let heights: Vec<usize> = list
        .items
        .iter()
        .map(|item| tab_card_rows(model, item, &count).len())
        .collect();
    if heights.is_empty() {
        let text = if model.all_comments.is_empty() && list.github_threads == 0 {
            " No comments yet (press c on a changed file)".to_string()
        } else {
            format!(" {}", list.filter.empty_sentence())
        };
        frame.render_widget(
            Paragraph::new(Line::styled(text, Style::default().fg(t.muted)))
                .wrap(Wrap { trim: false })
                .style(t.panel_style()),
            body,
        );
        return;
    }
    let total: usize = heights.iter().sum();
    let cursor = model.inspector_cursor.min(heights.len() - 1);
    let card_start: usize = heights[..cursor].iter().sum();
    let card_end = card_start + heights[cursor];
    let scroll = model
        .comments_tab
        .scroll_for(cursor, card_start..card_end, viewport);

    let model = &*model;
    // Whether a comment's file has left the review's changes.
    let comment_outdated = |c: &ReviewComment| {
        use glintdiff_core::comment_location::{AnchorState, anchor_state};
        anchor_state(c, |p: &str| model.entries.iter().any(|e| e.stat.path == p))
            == AnchorState::NotInChanges
    };
    let items = &list.items;
    let mut visible: Vec<Line<'static>> = Vec::with_capacity(viewport);
    let mut row = 0;
    'cards: for (idx, item) in items.iter().enumerate() {
        if row + heights[idx] <= scroll {
            row += heights[idx];
            continue;
        }
        for card_row in tab_card_rows(model, item, &count) {
            if row >= scroll + viewport {
                break 'cards;
            }
            if row >= scroll {
                let y = body.y + (row - scroll) as u16;
                model.hits.add_row(body, y, 1, Hit::SideRow(idx));
                let on_cursor = active && idx == cursor;
                let line = match card_row {
                    CardRow::Heading(c) => {
                        // A comment whose file is not among the changes says so here, where
                        // there is room; its place has the row under it.
                        let marker = if comment_outdated(c) {
                            " · not in this diff"
                        } else {
                            ""
                        };
                        let mut line = Line::from(vec![
                            Span::styled(" ● ", Style::default().fg(t.tag_color(&c.label))),
                            Span::styled(
                                display_name(&c.label),
                                Style::default()
                                    .fg(t.tag_color(&c.label))
                                    .add_modifier(Modifier::BOLD),
                            ),
                            blocking_chip(c.blocking, &t),
                            Span::styled(
                                format!(" ({})", c.state.as_str()),
                                Style::default().fg(t.muted),
                            ),
                            Span::styled(marker, Style::default().fg(t.warn)),
                        ]);
                        line.spans.extend(card_times(c, &model.clock, &t));
                        if on_cursor {
                            fill_row(line, t.cursor_style(), body.width)
                        } else {
                            line
                        }
                    }
                    CardRow::ThreadHeading(shown) => {
                        let line =
                            Line::from(thread_heading_spans(&shown, false, &model.clock, &t));
                        let mut line = if on_cursor {
                            fill_row(line, t.cursor_style(), body.width)
                        } else {
                            line
                        };
                        place_thread_link(model, shown, &mut line, body.x, y);
                        line
                    }
                    CardRow::Text {
                        body: text,
                        line,
                        indent,
                    } => {
                        let lines =
                            comment_view::body_lines(&model.comment_bodies, text, layout(indent));
                        match lines.get(line) {
                            Some(laid_out) => {
                                for link in &laid_out.links {
                                    let x = body
                                        .x
                                        .saturating_add(indent as u16)
                                        .saturating_add(link.start);
                                    model.links.place(x, y, &link.text, &link.url);
                                }
                                model.links.mark_foreign(Rect {
                                    y,
                                    height: 1,
                                    ..body
                                });
                                let mut spans = vec![Span::raw(" ".repeat(indent))];
                                spans.extend(laid_out.line.spans.iter().cloned());
                                Line::from(spans)
                            }
                            None => Line::default(),
                        }
                    }
                    CardRow::Location(c) => {
                        let room = usize::from(body.width).saturating_sub(TAB_BODY_INDENT + 1);
                        Line::from(vec![
                            Span::raw(" ".repeat(TAB_BODY_INDENT)),
                            Span::styled(
                                glintdiff_core::comment_location::location_label_within(c, room),
                                Style::default().fg(if comment_outdated(c) {
                                    t.muted
                                } else {
                                    t.info
                                }),
                            ),
                        ])
                    }
                    CardRow::ThreadLocation(thread) => {
                        let in_changes = model.entries.iter().any(|e| e.stat.path == thread.path);
                        let marker = " · not in this diff";
                        let room = usize::from(body.width)
                            .saturating_sub(TAB_BODY_INDENT + 1)
                            .saturating_sub(if in_changes {
                                0
                            } else {
                                marker.chars().count()
                            });
                        let mut spans = vec![
                            Span::raw(" ".repeat(TAB_BODY_INDENT)),
                            Span::styled(
                                review_threads::location_label_within(thread, room),
                                Style::default().fg(if in_changes { t.info } else { t.muted }),
                            ),
                        ];
                        if !in_changes {
                            spans.push(Span::styled(marker, Style::default().fg(t.warn)));
                        }
                        Line::from(spans)
                    }
                    CardRow::Reply(reply) => Line::from(vec![
                        Span::styled("   ↳ ", Style::default().fg(t.muted)),
                        Span::styled(
                            reply.author_name.clone(),
                            Style::default()
                                .fg(t.ink_secondary)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(
                                " ({}) · {}",
                                reply.author_kind.as_str(),
                                model.clock.short(reply.created_at)
                            ),
                            Style::default().fg(t.muted),
                        ),
                    ]),
                    CardRow::ThreadAuthor(comment) => Line::from(vec![
                        Span::styled("   ↳ ", Style::default().fg(t.muted)),
                        Span::styled(
                            format!("@{}", comment.author),
                            Style::default()
                                .fg(t.ink_secondary)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" · {}", model.clock.short(comment.created_at)),
                            Style::default().fg(t.muted),
                        ),
                    ]),
                };
                visible.push(line);
            }
            row += 1;
        }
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

fn render_footer(model: &AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = &model.tui_theme;
    let text = if let Some(ref msg) = model.status_message {
        msg.clone()
    } else if model.view() == WorkspaceView::Repo {
        " j/k:move  Tab:pane  Enter:open  gd/K:definition  D:line in Review  \\:Review  /:jump  i:side panel  T:theme  ,:settings  ?:help  q:quit"
            .to_string()
    } else {
        format!(
            " j/k:move  Tab:pane  v:review  x:hunk  c:comment  m:mode  /:jump  i:side panel  s:split  T:theme({})  ,:settings  ?:help  q:quit",
            model.theme.short_label()
        )
    };
    // A request of the Code Mode agent whose card is not on screen comes before everything: it
    // waits for as long as nobody answers it.
    let waiting = crate::code_mode_view::waiting_line(model);
    if let Some(waiting) = &waiting {
        model.hits.add_segments(
            area.x,
            area.y,
            area.right(),
            &[(waiting, Some(Action::ShowPermissionRequest))],
        );
    }
    // External work on its way comes first, so it shows however long the message is; the
    // key hints give way to it.
    let activities = model.activities();
    let mut line = match activities.first() {
        Some(first) => {
            let mut spans = crate::activity_view::spans(first, activities.len() - 1, model.spin, t);
            if let Some(ref msg) = model.status_message {
                spans.push(Span::styled(" · ", Style::default().fg(t.muted)));
                spans.push(Span::raw(msg.clone()));
            }
            Line::from(spans).style(t.bar_style())
        }
        None => Line::styled(text, t.bar_style()),
    };
    if let Some(waiting) = waiting {
        line.spans
            .insert(0, Span::styled(waiting, t.banner_style()));
    }
    frame.render_widget(Paragraph::new(line).style(t.bar_style()), area);
}

/// The spans of a source line with in-file find's matches marked: the current one in the accent
/// colour, the others in the selected background.
fn source_find_spans(
    content: &str,
    matches: &[TextMatch],
    current: Option<TextMatch>,
    t: &TuiTheme,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    for found in matches {
        let start = found.column.min(content.len());
        let end = (start + found.length).min(content.len());
        if start < cursor || !content.is_char_boundary(start) || !content.is_char_boundary(end) {
            continue;
        }
        if start > cursor {
            spans.push(Span::styled(
                content[cursor..start].to_string(),
                Style::default().fg(t.ink),
            ));
        }
        let is_current = current.is_some_and(|cursor_match| {
            cursor_match.line == found.line
                && cursor_match.column == found.column
                && cursor_match.length == found.length
        });
        let style = if is_current {
            t.cursor_style().add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.ink).bg(t.selected_bg)
        };
        spans.push(Span::styled(content[start..end].to_string(), style));
        cursor = end.max(start);
    }
    if cursor < content.len() {
        spans.push(Span::styled(
            content[cursor..].to_string(),
            Style::default().fg(t.ink),
        ));
    }
    spans
}

/// The search results, the references list, in-file find and the tree filters: dialogs whose
/// state lives in the model.
fn render_search_overlay(model: &AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = &model.tui_theme;
    match model.overlay {
        Overlay::RepositorySearch | Overlay::References => {
            let Some(search) = &model.search else {
                return;
            };
            let is_text = search.is_text();
            let popup = centered_rect(88, 76, area);
            frame.render_widget(Clear, popup);
            let hint = if is_text {
                "Enter: search or open · Tab/Shift-Tab: select · Alt-r: regex · Alt-c: case · Esc: close"
            } else {
                "Enter: open · Tab/Shift-Tab: select · Esc: close"
            };
            let block = Block::default()
                .title(format!(" {} · {hint} ", search.heading()))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.border_focus));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let mut lines = Vec::new();
            if is_text && let Some(query) = search.query() {
                let flags = match (query.options.regex, query.options.case_sensitive) {
                    (true, true) => "regex · aa",
                    (true, false) => "regex · Aa",
                    (false, true) => "literal · aa",
                    (false, false) => "literal · Aa",
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        " > ",
                        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(query.text.clone(), Style::default().fg(t.ink)),
                    Span::styled("█", Style::default().fg(t.accent)),
                    Span::styled(format!("  [{flags}]"), Style::default().fg(t.muted)),
                ]));
            }
            if is_text
                && model.view() == WorkspaceView::Repo
                && let Some(note) = glintdiff_core::refs::browse_search_note(model.browse_ref())
            {
                lines.push(Line::styled(
                    format!(" {note}"),
                    Style::default().fg(t.warn),
                ));
            }
            lines.push(Line::styled(
                format!(" {}", search.status_line()),
                Style::default().fg(t.muted),
            ));
            lines.push(Line::styled(
                format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
                Style::default().fg(t.border),
            ));

            let visible = (inner.height as usize).saturating_sub(lines.len());
            let scroll = scroll_to_show(search.selected, visible);
            let end = (scroll + visible).min(search.results.len());
            for (offset, found) in search.results[scroll.min(end)..end].iter().enumerate() {
                let index = scroll + offset;
                let mut spans = vec![
                    Span::raw(if index == search.selected {
                        " ▸ "
                    } else {
                        "   "
                    }),
                    Span::styled(found.place(), Style::default().fg(t.info)),
                ];
                if found.is_definition {
                    spans.push(Span::styled(" · def", Style::default().fg(t.muted)));
                }
                spans.push(Span::raw("  "));
                match found.highlight() {
                    Some((start, length))
                        if found.line_text.is_char_boundary(start)
                            && found.line_text.is_char_boundary(start + length) =>
                    {
                        spans.push(Span::styled(
                            found.line_text[..start].to_string(),
                            Style::default().fg(t.muted),
                        ));
                        spans.push(Span::styled(
                            found.line_text[start..start + length].to_string(),
                            t.cursor_style().add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::styled(
                            found.line_text[start + length..].to_string(),
                            Style::default().fg(t.muted),
                        ));
                    }
                    _ => spans.push(Span::styled(
                        found.line_text.clone(),
                        Style::default().fg(t.muted),
                    )),
                }
                let mut line = Line::from(spans);
                if index == search.selected {
                    line = fill_row(line, t.cursor_style(), inner.width);
                }
                lines.push(line);
            }
            frame.render_widget(Paragraph::new(lines).style(t.surface_style()), inner);
        }
        Overlay::TreeFilters => {
            let popup = centered_rect(64, 34, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .title(" Repo View Filters · Tab: row · ←/→: change · Enter: done ")
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.border_focus));
            let row = model.tree_filter_row;
            let pointer = |current: crate::state::TreeFilterRow| {
                if current == row { " ▸ " } else { "   " }
            };
            let field_style = |current: crate::state::TreeFilterRow| {
                if current == row {
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(t.ink)
                }
            };
            let language = model
                .tree_filters
                .language
                .clone()
                .unwrap_or_else(|| "All languages".to_string());
            let summary = model
                .tree_filter_summary()
                .map(str::to_string)
                .unwrap_or_else(|| format!("{} files", model.repo_files_shown().len()));
            let lines = vec![
                Line::from(vec![
                    Span::styled(
                        pointer(crate::state::TreeFilterRow::Path),
                        Style::default().fg(t.accent),
                    ),
                    Span::styled("Path      ", Style::default().fg(t.muted)),
                    Span::styled(
                        model.tree_filters.path.clone(),
                        field_style(crate::state::TreeFilterRow::Path),
                    ),
                    Span::styled(
                        if row == crate::state::TreeFilterRow::Path {
                            "█"
                        } else {
                            ""
                        },
                        Style::default().fg(t.accent),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        pointer(crate::state::TreeFilterRow::Language),
                        Style::default().fg(t.accent),
                    ),
                    Span::styled("Language  ", Style::default().fg(t.muted)),
                    Span::styled(
                        format!("‹ {language} ›"),
                        field_style(crate::state::TreeFilterRow::Language),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        pointer(crate::state::TreeFilterRow::Generated),
                        Style::default().fg(t.accent),
                    ),
                    Span::styled("Generated ", Style::default().fg(t.muted)),
                    Span::styled(
                        format!(
                            "[{}] hide generated and vendored files",
                            if model.tree_filters.hide_generated {
                                "x"
                            } else {
                                " "
                            }
                        ),
                        field_style(crate::state::TreeFilterRow::Generated),
                    ),
                ]),
                Line::raw(""),
                Line::styled(format!(" {summary}"), Style::default().fg(t.muted)),
            ];
            frame.render_widget(
                Paragraph::new(lines)
                    .style(t.surface_style())
                    .block(block)
                    .wrap(Wrap { trim: false }),
                popup,
            );
        }
        _ => {}
    }
}

fn render_overlay(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect) {
    // Find is a bar in the main pane, drawn there: it takes no dialog area and no mouse.
    if model.overlay == Overlay::FindInFile {
        return;
    }
    // A dialog has the mouse: nothing under it can be clicked.
    model.hits.add(area, Hit::Dialog);
    if let Overlay::Settings(ref settings) = model.overlay {
        render_settings_overlay(model, settings, frame, area);
        return;
    }

    if model.overlay == Overlay::ReviewQueue {
        crate::queue_view::render(
            &model.queue,
            &model.config.review_queue,
            &model.tui_theme,
            &model.hits,
            model.links.enabled.then_some(&model.links),
            frame,
            centered_rect(92, 86, area),
            crate::queue_view::QueueFrame::Overlay,
        );
        return;
    }

    if matches!(model.overlay, Overlay::WorktreeSwitcher { .. }) {
        render_worktree_switcher(model, frame, area);
        return;
    }

    if let Overlay::CodeModeTrust { workdir, scroll } = &model.overlay {
        let workdir = workdir.clone();
        let drawn =
            crate::code_mode_view::render_trust_dialog(model, frame, area, &workdir, *scroll);
        // The frame is where the size is known: keep the offset that is on screen, and how far
        // the keys can move it.
        model.trust_scroll_max = drawn.max_scroll;
        model.trust_page = drawn.page;
        if let Overlay::CodeModeTrust { scroll, .. } = &mut model.overlay {
            *scroll = drawn.scroll;
        }
        return;
    }

    // The question has its own box: the generic dialog rectangle would leave a blank halo
    // around it.
    if let Overlay::SwitchReviewConfirm {
        drafts,
        discard_selected,
        ..
    } = &model.overlay
    {
        render_switch_review_confirm(model, frame, area, drafts, *discard_selected);
        return;
    }

    if let Overlay::OpenPullRequest {
        input,
        error,
        fetching,
        ..
    } = &model.overlay
    {
        render_open_pull_request(
            model,
            frame,
            area,
            input,
            error.as_deref(),
            fetching.as_deref(),
        );
        return;
    }

    if matches!(
        model.overlay,
        Overlay::RepositorySearch
            | Overlay::References
            | Overlay::FindInFile
            | Overlay::TreeFilters
    ) {
        render_search_overlay(model, frame, area);
        return;
    }

    let t = &model.tui_theme;
    let popup = centered_rect(72, 65, area);
    // A thread action's confirmation clears only the rows it takes, and the About dialog
    // clears exactly its own box.
    if !matches!(
        model.overlay,
        Overlay::ThreadActionConfirm { .. } | Overlay::About
    ) {
        frame.render_widget(Clear, popup);
    }

    // The help list is the one overlay whose offset can outgrow the box when the terminal
    // grows; its draw clamps what is kept (see below).
    let mut keep_help_scroll: Option<usize> = None;
    match &model.overlay {
        Overlay::About => crate::about_view::render(model, frame, area),
        Overlay::None
        | Overlay::Settings(_)
        | Overlay::OpenPullRequest { .. }
        | Overlay::WorktreeSwitcher { .. }
        | Overlay::SwitchReviewConfirm { .. }
        | Overlay::CodeModeTrust { .. }
        | Overlay::ReviewQueue
        | Overlay::RepositorySearch
        | Overlay::References
        | Overlay::FindInFile
        | Overlay::TreeFilters => {}
        Overlay::CrashReport { scroll } => {
            crate::crash_view::render(model, frame, centered_rect(84, 80, area), *scroll);
        }
        Overlay::AssistantPrompt { input, quick } => {
            render_assistant_prompt(model, frame, popup, input, *quick);
        }
        Overlay::Help { scroll } => {
            let block = Block::default()
                .title(" GlintDiff Keymap (? or Esc to close) ")
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.border_focus));
            let review_tabs = InspectorTab::tabs_for(WorkspaceView::Review)
                .iter()
                .map(|tab| tab.label())
                .collect::<Vec<_>>()
                .join(", ");
            let repo_tabs = InspectorTab::tabs_for(WorkspaceView::Repo)
                .iter()
                .map(|tab| tab.label())
                .collect::<Vec<_>>()
                .join(", ");
            let lines = vec![
                Line::raw(
                    " Navigation:   j/k Up/Down   gg/G Top/Bottom   Ctrl-d/u Half-page   n/p Next/Prev hunk",
                ),
                Line::raw(
                    "               h/l Collapse / expand a group or folder, go to the pane beside   Enter / Space Activate row",
                ),
                Line::raw(
                    " Panes:        Tab / Shift-Tab Cycle pane   b / [ Toggle files   i Toggle side panel   \\ / gv Review / Repo",
                ),
                Line::raw(
                    " Repo lists:   gc Files / Commits / Branches   Commits: a Scope  f Filter  m Merges  H History  Enter Open  Esc Back",
                ),
                Line::from(format!(
                    "               1-4 Side panel tab, Review View: {review_tabs}"
                )),
                Line::from(format!(
                    "                                             Repo View: {repo_tabs}   ] / gt next   gT previous"
                )),
                Line::raw(
                    " Mouse:        Click Pane, tab, file, line or row   Wheel Scroll under the pointer   Shift-drag Select text",
                ),
                Line::raw(
                    " Review:       v Toggle file Reviewed   V Cycle file status   x Toggle hunk Reviewed   X Flag hunk",
                ),
                Line::raw(
                    " Diff view:    s Layout (Auto/Split/Unified)   w Ignore whitespace   W Soft wrap   E +20 ctx   F Full",
                ),
                Line::raw(
                    " File view:    O Diff / Source   M Source / Preview (Markdown, images)   L Load large file   D Repo: line in Review",
                ),
                Line::raw(
                    " Blame (Repo): B Gutter   gb / Enter Open the commit   gp Blame the parent commit   Ctrl-o Back",
                ),
                Line::raw(
                    " Search:       g/ Repository search   gf Find in file   gr Textual references   gF Repo View file filters",
                ),
                Line::raw(
                    " Images:       I Compare a changed image (Side by side / Flip / Difference)   < / > Old / new in Flip",
                ),
                Line::raw(
                    " Worktrees:    gw Main and linked worktrees   Enter Switch   c Compare with base   y Copy path",
                ),
                Line::raw(
                    " Navigator:    t Cycle Triage/Tree/Flat   a Changed / All files   u Unreviewed only   f Flagged/Stale only",
                ),
                Line::raw(
                    " Actions:      c New inline comment   m Diff mode switcher   / Fuzzy jump (files & AST)   T Theme picker",
                ),
                Line::raw(
                    "               , Settings panel   e Open in $EDITOR   r Reload Git refs & working tree   g? About   q Quit",
                ),
                Line::raw(
                    " Providers:    S Sync GitHub PR & Atlassian Jira/Confluence   P Publish PR review (confirm modal)",
                ),
                Line::raw(
                    "               ! Crash report of the last run, when there is one (y Copy  o Report on GitHub  d Dismiss)",
                ),
                Line::raw(
                    " Comments tab: Enter Jump to the comment   R Resolve   o Reopen the selected comment",
                ),
                Line::raw(
                    "               GitHub thread or published comment: c Reply  R Resolve  o Reopen on GitHub, confirmed",
                ),
                Line::raw(
                    "               U Edit the selected comment (in the diff: the card under the cursor)",
                ),
                Line::raw(
                    "               H Show all comments, only yours, or only GitHub's threads (All / Mine / GitHub)",
                ),
                Line::raw(
                    "               z Fold or open the selected comment's card in the diff   y Copy its link if published",
                ),
                Line::raw(
                    " Fuzzy jump:   ↑/↓, Tab/Shift-Tab or Ctrl-n/p Move the selection   Enter Jump   Esc Close",
                ),
                Line::raw(
                    " Code nav:     gd / Ctrl-] Go to definition   K Peek definition   Ctrl-o/i Jump back/forward",
                ),
                Line::raw(
                    "               # Open a pull request by number or URL (reviewed without checking it out)",
                ),
                Line::raw(
                    " Review Queue: Q Open   j/k Move   Ctrl-d/u Page   [ ] View   f Filter   r Refresh   Enter Open review   Esc Close",
                ),
                Line::raw(
                    "               S Save the view with the filter as a view   E Edit the views in Settings",
                ),
                Line::raw(
                    "               While filtering: ? List the filters   Tab Complete or put right   ↑/↓ Choose   Enter Take or keep",
                ),
                Line::raw(
                    "               z Snooze (until it changes or tomorrow)   u Bring back   N Next in the queue (in a review)",
                ),
                Line::raw(
                    "               Tab Details (j/k scroll them, Tab or Esc back to the rows)   p Hide or show the details",
                ),
                Line::raw(
                    " Repo refs:    Enter Browse read-only   c Compare   v Commits   f Filter   Esc Working tree   gw Worktrees",
                ),
                Line::raw(
                    " AST Symbols:  Enter Jump to symbol   / Filter the list (fn: struct: by kind)   Esc Clear filter",
                ),
                Line::raw(
                    " PR & issues:  Enter Open link in browser   y Copy link   * Pin as primary issue   - No primary issue",
                ),
                Line::raw(
                    "               K Preview card of the row (a link under the mouse shows one too)   Esc Close the card",
                ),
                Line::raw(
                    " Assistant:  A Ask (Tab: quick actions)   Enter Accept draft / jump to citation   x Dismiss draft  Esc Stop  C Clear",
                ),
                Line::raw(
                    " Code Mode:    ga Ask / Code   y Allow once   Y Allow edits until you leave this worktree   n Reject",
                ),
                Line::raw(
                    "               gy Go to the agent's request   Ctrl-d/u Scroll one that is longer than its card",
                ),
                Line::raw(
                    "               Trust question: j/k PgUp/PgDn g/G Scroll its text   Enter / y Trust   Esc / n / q Cancel",
                ),
                Line::raw(
                    " In Settings:  d Reset setting to default   u Revert to saved   D Reset section   R Reset all   s Save",
                ),
                Line::raw(
                    "               Issue links: Enter Edit / add   ←/→ Numeric or alphanumeric   d Remove (asks first for the repository's)",
                ),
                Line::raw(
                    "               Comment labels: Enter Rename / add   ←/→ Icon   b Blocking   J/K Move   d Remove",
                ),
                Line::raw(
                    "               Review Queue views: Enter Edit / add / restore built-ins   J/K Move   d Remove",
                ),
            ];
            // The key list is longer than the other dialogs: it takes nearly all of the screen
            // and scrolls, so every group is reachable at a small terminal too.
            let help = centered_rect(80, 96, area);
            frame.render_widget(Clear, help);
            let inner = block.inner(help);
            let paragraph = Paragraph::new(lines)
                .style(t.surface_style())
                .wrap(Wrap { trim: false });
            let total = paragraph.line_count(inner.width);
            let max_scroll = total.saturating_sub(inner.height as usize);
            // The frame is where the size is known: clamp the offset that is kept, so a key
            // after a resize moves the list from where the reader sees it, not from a
            // larger terminal's bottom.
            let scroll = (*scroll).min(max_scroll);
            keep_help_scroll = Some(scroll);
            model.help_scroll_max = max_scroll;
            // The hint sits in the border, so a list that does not fit loses no row to it.
            let block = if max_scroll == 0 {
                block
            } else {
                let hint = if scroll < max_scroll {
                    " more below — j/k or the wheel to scroll "
                } else {
                    " more above — k or the wheel to scroll "
                };
                block.title_bottom(Line::styled(hint, Style::default().fg(t.muted)).centered())
            };
            frame.render_widget(block, help);
            frame.render_widget(paragraph.scroll((scroll as u16, 0)), inner);
        }
        Overlay::ModeSwitcher { selected, options } => {
            let block = Block::default()
                .title(" Diff Mode Switcher (Enter to select, Esc to cancel) ")
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.accent_secondary));
            let list_area = block.inner(popup);
            for i in 0..options.len() {
                let y = list_area.y.saturating_add(i as u16);
                model.hits.add_row(list_area, y, 1, Hit::DialogItem(i));
            }
            let lines: Vec<Line<'_>> = options
                .iter()
                .enumerate()
                .map(|(i, (label, _))| {
                    let prefix = if i == *selected { " ▸ " } else { "   " };
                    // A commit subject may name issues: they are links here too.
                    let mut spans = vec![Span::raw(prefix)];
                    spans.extend(linked_spans(model, label, Style::default()));
                    // A subject too long for the popup is clipped: its link is dropped.
                    let mut l = unlink_clipped(Line::from(spans), popup.width.saturating_sub(2));
                    if i == *selected {
                        l = fill_row(
                            l,
                            t.cursor_style().fg(t.ink).add_modifier(Modifier::BOLD),
                            popup.width.saturating_sub(2),
                        );
                    }
                    l
                })
                .collect();
            frame.render_widget(
                Paragraph::new(lines).style(t.surface_style()).block(block),
                popup,
            );
        }
        Overlay::ThemePicker {
            selected, options, ..
        } => {
            let block = Block::default()
                .title(format!(
                    " Theme Picker ({}/{}) — j/k: preview, Enter: apply, Esc: revert ",
                    selected.saturating_add(1).min(options.len()),
                    options.len()
                ))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.border_focus));
            let list_area = block.inner(popup);
            let visible_h = list_area.height as usize;
            let scroll = scroll_to_show(*selected, visible_h);
            let end = (scroll + visible_h).min(options.len());
            add_item_rows(model, list_area, scroll, end);
            let lines: Vec<Line<'_>> = options[scroll.min(end)..end]
                .iter()
                .enumerate()
                .map(|(offset, (id, label))| {
                    let i = scroll + offset;
                    let prefix = if i == *selected { " ▸ " } else { "   " };
                    let mut l = Line::from(vec![
                        Span::raw(prefix),
                        Span::styled(label.clone(), Style::default().fg(t.ink)),
                        Span::styled(format!("  ({id})"), Style::default().fg(t.muted)),
                    ]);
                    if i == *selected {
                        l = fill_row(
                            l,
                            t.cursor_style().add_modifier(Modifier::BOLD),
                            list_area.width,
                        );
                    }
                    l
                })
                .collect();
            frame.render_widget(
                Paragraph::new(lines).style(t.surface_style()).block(block),
                popup,
            );
            render_scrollbar(
                frame,
                t,
                border_track(popup, list_area),
                Style::default().fg(t.border_focus),
                options.len(),
                visible_h,
                scroll,
            );
        }
        Overlay::FuzzyJump {
            query,
            selected,
            items,
        } => {
            let block = Block::default()
                .title(" Fuzzy Jump — Files & Changed AST Symbols (↑↓/Tab move, Enter jump, Esc close) ")
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.border_focus));
            let mut lines = vec![Line::from(vec![
                Span::styled(
                    " > ",
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(query.clone(), Style::default().fg(t.ink)),
                Span::styled("_", Style::default().fg(t.accent)),
            ])];
            lines.push(Line::styled(
                " ────────────────────────────────────────────────",
                Style::default().fg(t.border),
            ));
            // The query and rule rows stay pinned above the scrolling result list.
            let inner = block.inner(popup);
            let list_area = Rect {
                y: inner.y.saturating_add(2),
                height: inner.height.saturating_sub(2),
                ..inner
            };
            let visible_h = list_area.height as usize;
            let scroll = scroll_to_show(*selected, visible_h);
            let end = (scroll + visible_h).min(items.len());
            add_item_rows(model, list_area, scroll, end);
            for (offset, item) in items[scroll.min(end)..end].iter().enumerate() {
                let i = scroll + offset;
                let mut l = Line::from(vec![
                    Span::raw(if i == *selected { " ▸ " } else { "   " }),
                    Span::styled(item.label.clone(), Style::default().fg(t.ink)),
                    Span::styled(format!("  {}", item.detail), Style::default().fg(t.muted)),
                ]);
                if i == *selected {
                    l = fill_row(l, t.cursor_style(), list_area.width);
                }
                lines.push(l);
            }
            frame.render_widget(
                Paragraph::new(lines).style(t.surface_style()).block(block),
                popup,
            );
            render_scrollbar(
                frame,
                t,
                border_track(popup, list_area),
                Style::default().fg(t.border_focus),
                items.len(),
                visible_h,
                scroll,
            );
        }
        Overlay::CommentComposer {
            path,
            start_line,
            label,
            body,
            editing,
            ..
        } => {
            let anchor = match (path, start_line) {
                (Some(p), Some(l)) => format!("{p}:{l}"),
                (Some(p), None) => p.clone(),
                _ => "branch".to_string(),
            };
            let tag_color = t.tag_color(label.label());
            let block = Block::default()
                .title(format!(
                    " {} @ {anchor} (Tab: label, Ctrl-B: blocking, Enter: save, Esc: cancel) ",
                    if editing.is_some() {
                        "Edit Review Comment"
                    } else {
                        "New Review Comment"
                    }
                ))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(tag_color));
            let lines = vec![
                composer_tag_line(label, &model.comment_labels, t),
                Line::raw(""),
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(body.clone(), Style::default().fg(t.ink)),
                    Span::styled("█", Style::default().fg(t.accent)),
                ]),
            ];
            frame.render_widget(
                Paragraph::new(lines)
                    .style(t.surface_style())
                    .block(block)
                    .wrap(Wrap { trim: false }),
                popup,
            );
        }
        Overlay::ThreadReply { thread_id, body } => {
            let place = model
                .pr_threads()
                .iter()
                .find(|thread| thread.id == *thread_id)
                .map(review_threads::location_label)
                .unwrap_or_default();
            let block = Block::default()
                .title(format!(
                    " Reply on GitHub @ {place} (Enter: review and send, Esc: put aside) "
                ))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.github_border));
            let lines = vec![
                Line::styled(
                    " Your reply, in Markdown. Nothing is sent before you confirm it.",
                    Style::default().fg(t.muted),
                ),
                Line::raw(""),
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(body.clone(), Style::default().fg(t.ink)),
                    Span::styled("█", Style::default().fg(t.accent)),
                ]),
            ];
            frame.render_widget(
                Paragraph::new(lines)
                    .style(t.surface_style())
                    .block(block)
                    .wrap(Wrap { trim: false }),
                popup,
            );
        }
        Overlay::ThreadActionConfirm { pending, sentence } => {
            let reply = match &pending.action {
                glintdiff_core::thread_actions::ThreadAction::Reply(body) => Some(body.as_str()),
                _ => None,
            };
            // `Esc` on a reply's confirmation goes back to its text.
            let esc = if reply.is_some() {
                "Esc: back"
            } else {
                "Esc: cancel"
            };
            let title_lead = format!(" {} on GitHub (", pending.action.label());
            model.hits.add_segments(
                popup.x.saturating_add(1),
                popup.y,
                popup.right().saturating_sub(1),
                &[
                    (&title_lead, None),
                    ("Enter: send", Some(Action::Confirm)),
                    (", ", None),
                    (esc, Some(Action::Cancel)),
                ],
            );
            let block = Block::default()
                .title(format!("{title_lead}Enter: send, {esc}) "))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.github_border));
            let inner = usize::from(popup.width.saturating_sub(2)).max(1);
            let rows_of = |lines: &[Line]| -> usize {
                lines
                    .iter()
                    .map(|line| line.width().div_ceil(inner).max(1))
                    .sum()
            };
            let head = vec![
                Line::styled(
                    format!(" {sentence}"),
                    Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
                ),
                Line::raw(""),
            ];
            let tail = vec![
                Line::raw(""),
                Line::styled(
                    if reply.is_some() {
                        " Press Enter or y to send it to GitHub, or Esc or n to go back to it."
                    } else {
                        " Press Enter or y to send it to GitHub, or Esc or n to send nothing."
                    },
                    Style::default().fg(t.muted),
                ),
            ];
            let mut lines = head;
            if let Some(body) = reply {
                // The reply as rows of the dialog's width, as many as fit between the
                // sentence and the keys; the keys are never pushed out of the dialog.
                let width = inner.saturating_sub(3).max(1);
                let rows: Vec<String> = body
                    .lines()
                    .flat_map(|line| {
                        let chars: Vec<char> = line.chars().collect();
                        if chars.is_empty() {
                            vec![String::new()]
                        } else {
                            chars
                                .chunks(width)
                                .map(|c| c.iter().collect::<String>())
                                .collect()
                        }
                    })
                    .collect();
                let room = usize::from(popup.height.saturating_sub(2))
                    .saturating_sub(rows_of(&lines) + rows_of(&tail));
                let shown = if rows.len() <= room {
                    rows.len()
                } else {
                    room.saturating_sub(1)
                };
                lines.extend(rows[..shown].iter().map(|row| {
                    Line::from(vec![
                        Span::styled(" │ ", Style::default().fg(t.github_border)),
                        Span::styled(row.clone(), Style::default().fg(t.ink)),
                    ])
                }));
                if shown < rows.len() && room > 0 {
                    lines.push(Line::styled(
                        format!(" │ … {} more lines, all of them sent", rows.len() - shown),
                        Style::default().fg(t.muted),
                    ));
                }
            }
            lines.extend(tail);
            // As tall as what it says, from the top of the popup's place.
            let rows = rows_of(&lines);
            let height = u16::try_from(rows + 2)
                .unwrap_or(u16::MAX)
                .min(popup.height);
            let area = Rect { height, ..popup };
            frame.render_widget(Clear, area);
            frame.render_widget(
                Paragraph::new(lines)
                    .style(t.surface_style())
                    .block(block)
                    .wrap(Wrap { trim: false }),
                area,
            );
        }
        Overlay::PublishReview {
            pr_number,
            pr_title,
            verdict,
            summary_body,
            shown,
            outside,
            defaults,
        } => {
            let verdict_color = match verdict {
                glintdiff_core::providers::ReviewVerdict::Approve => t.good,
                glintdiff_core::providers::ReviewVerdict::RequestChanges => t.crit,
                glintdiff_core::providers::ReviewVerdict::Comment => t.info,
            };
            let title_lead = format!(" Confirm Publish Review -> PR #{pr_number} (");
            model.hits.add_segments(
                popup.x.saturating_add(1),
                popup.y,
                popup.right().saturating_sub(1),
                &[
                    (&title_lead, None),
                    ("Tab: verdict", Some(Action::NextChoice)),
                    (", ", None),
                    ("Enter: publish", Some(Action::Confirm)),
                    (", ", None),
                    ("Esc: cancel", Some(Action::Cancel)),
                ],
            );
            let block = Block::default()
                .title(format!(
                    "{title_lead}Tab: verdict, Enter: publish, Esc: cancel) "
                ))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(verdict_color));
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(" Target PR: ", Style::default().fg(t.muted)),
                    Span::styled(
                        format!("#{pr_number} — {pr_title}"),
                        Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(" Verdict:   ", Style::default().fg(t.muted)),
                    Span::styled(
                        format!("[{}]", verdict.label().to_uppercase()),
                        Style::default()
                            .fg(verdict_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  (Tab to cycle)", Style::default().fg(t.muted)),
                ]),
                Line::from(vec![
                    Span::styled(" Comments:  ", Style::default().fg(t.muted)),
                    Span::styled(
                        defaults.sending_line(shown.comments.len()),
                        Style::default().fg(t.warn),
                    ),
                ]),
                Line::raw(""),
                Line::styled(
                    " Summary body (optional):",
                    Style::default().fg(t.ink_secondary),
                ),
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(summary_body.clone(), Style::default().fg(t.ink)),
                    Span::styled("█", Style::default().fg(t.accent)),
                ]),
                Line::raw(""),
                Line::styled(
                    " Press Enter to publish to GitHub, or Esc to keep everything local.",
                    Style::default().fg(t.muted),
                ),
            ];
            if let Some(sentence) = outside {
                lines.insert(
                    3,
                    Line::styled(format!(" {sentence}"), Style::default().fg(t.warn)),
                );
            }
            // Why the dialog opened on its verdict, and a warning while it approves anyway.
            let mut extra = Vec::new();
            if let Some(reason) = defaults.reason() {
                extra.push(Line::from(vec![
                    Span::styled(" Blocking:  ", Style::default().fg(t.muted)),
                    Span::styled(reason, Style::default().fg(t.crit)),
                ]));
            }
            if let Some(warning) = defaults.warning(*verdict) {
                extra.push(Line::styled(
                    format!(" {warning}"),
                    Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
                ));
            }
            lines.splice(2..2, extra);
            // The verdict, on the line under the target, is the choice `Tab` steps through.
            let inner = block.inner(popup);
            let target_rows = lines.first().map_or(1, |line| {
                Paragraph::new(line.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(inner.width)
                    .max(1)
            });
            model.hits.add_row(
                inner,
                inner.y.saturating_add(target_rows as u16),
                1,
                Hit::Action(Action::NextChoice),
            );
            frame.render_widget(
                Paragraph::new(lines)
                    .style(t.surface_style())
                    .block(block)
                    .wrap(Wrap { trim: false }),
                popup,
            );
        }
        Overlay::DefinitionPicker {
            query_name,
            matches,
            selected,
            peek_only,
        } => {
            let action = if *peek_only { "peek" } else { "jump" };
            let block = Block::default()
                .title(format!(
                    " Definitions for `{query_name}` ({}/{}) — Enter: {action}, e: $EDITOR, Esc: close ",
                    selected.saturating_add(1).min(matches.len()),
                    matches.len()
                ))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.border_focus));
            let list_area = block.inner(popup);
            let visible_h = list_area.height as usize;
            let scroll = scroll_to_show(*selected, visible_h);
            let end = (scroll + visible_h).min(matches.len());
            add_item_rows(model, list_area, scroll, end);
            let lines: Vec<Line<'_>> = matches[scroll.min(end)..end]
                .iter()
                .enumerate()
                .map(|(offset, m)| {
                    let i = scroll + offset;
                    let prefix = if i == *selected { " ▸ " } else { "   " };
                    let badge = if m.is_changed_file {
                        "[diff]"
                    } else {
                        "[repo]"
                    };
                    let mut spans = vec![
                        Span::raw(prefix),
                        Span::styled(
                            format!("{} ", m.kind.short_label()),
                            Style::default().fg(t.accent),
                        ),
                        Span::styled(
                            m.qualified_name(),
                            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("  {}:{} ", m.path, m.line),
                            Style::default().fg(t.ink_secondary),
                        ),
                        Span::styled(badge, Style::default().fg(t.muted)),
                    ];
                    if let Some(sig) = &m.signature {
                        spans.push(Span::styled(
                            format!("  {}", truncate_to_chars(sig, 42)),
                            Style::default().fg(t.muted),
                        ));
                    }
                    let mut line = Line::from(spans);
                    if i == *selected {
                        line = fill_row(line, t.cursor_style(), list_area.width);
                    }
                    line
                })
                .collect();
            frame.render_widget(
                Paragraph::new(lines).style(t.surface_style()).block(block),
                popup,
            );
            render_scrollbar(
                frame,
                t,
                border_track(popup, list_area),
                Style::default().fg(t.border_focus),
                matches.len(),
                visible_h,
                scroll,
            );
        }
        Overlay::DefinitionPeek { snippet, scroll } => {
            let sym = &snippet.symbol;
            let origin_tag = if sym.is_changed_file {
                "diff file — Enter: jump, e: $EDITOR, Esc: close"
            } else {
                "repo file (read-only) — e: $EDITOR, Esc: close"
            };
            let block = Block::default()
                .title(format!(
                    " Peek: {} ({}:{}) — {origin_tag} ",
                    sym.qualified_name(),
                    snippet.path,
                    snippet.target_line
                ))
                .borders(Borders::ALL)
                .style(t.surface_style())
                .border_style(Style::default().fg(t.border_focus));

            let mut out: Vec<Line<'static>> = Vec::new();
            out.push(Line::from(vec![
                Span::styled(
                    format!(" {} ", sym.kind.short_label()),
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    sym.qualified_name(),
                    Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "  ({}:{}, {})",
                        snippet.path,
                        snippet.target_line,
                        sym.origin.short_label()
                    ),
                    Style::default().fg(t.muted),
                ),
            ]));
            if let Some(doc) = &sym.doc_comment {
                for doc_line in doc.lines().take(3) {
                    out.push(Line::styled(
                        format!(" // {doc_line}"),
                        Style::default().fg(t.syn_comment),
                    ));
                }
            }
            out.push(Line::styled(
                " ────────────────────────────────────────────────────────────",
                Style::default().fg(t.border),
            ));

            if snippet.truncated {
                out.push(Line::styled(
                    " (File truncated or binary — press e to open in $EDITOR)",
                    Style::default().fg(t.warn),
                ));
            } else {
                let start_idx = (*scroll).min(snippet.lines.len());
                for (offset, text) in snippet.lines[start_idx..].iter().enumerate() {
                    let idx = start_idx + offset;
                    let line_no = snippet.start_line + idx as u32;
                    let is_target = line_no == snippet.target_line;
                    let gutter_style = if is_target {
                        Style::default()
                            .fg(t.accent)
                            .bg(t.hunk_bg)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(t.muted)
                    };
                    let mut spans = vec![Span::styled(
                        format!("{}{:>4} │ ", if is_target { "▸" } else { " " }, line_no),
                        gutter_style,
                    )];
                    let syn = snippet
                        .syntax_spans
                        .get(idx)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let bg = if is_target { t.hunk_bg } else { t.bg };
                    spans.extend(build_highlighted_code_spans(
                        text,
                        &[],
                        syn,
                        bg,
                        bg,
                        None,
                        t,
                    ));
                    out.push(Line::from(spans));
                }
            }

            frame.render_widget(
                Paragraph::new(out).style(t.surface_style()).block(block),
                popup,
            );
        }
    }
    if let (Some(scroll), Overlay::Help { scroll: kept }) = (keep_help_scroll, &mut model.overlay) {
        *kept = scroll;
    }
}

/// Records the items `scroll..end` of a dialog's list as drawn from the top of `list_area`.
fn add_item_rows(model: &AppModel, list_area: Rect, scroll: usize, end: usize) {
    for index in scroll..end {
        let y = list_area.y.saturating_add((index - scroll) as u16);
        model.hits.add_row(list_area, y, 1, Hit::DialogItem(index));
    }
}

/// Paints `style` across a whole row. Spans keep their own backgrounds over a line-level
/// style, so the style is patched into every span and the row is padded to `width`.
pub(crate) fn fill_row<'a>(mut line: Line<'a>, style: Style, width: u16) -> Line<'a> {
    for span in &mut line.spans {
        span.style = span.style.patch(style);
    }
    let used = line.width();
    let width = width as usize;
    if used < width {
        line.spans
            .push(Span::styled(" ".repeat(width - used), style));
    }
    line.style(style)
}

/// First visible row of a list whose scroll position follows its cursor.
pub(crate) fn scroll_to_show(cursor: usize, viewport: usize) -> usize {
    if viewport > 0 && cursor >= viewport {
        cursor + 1 - viewport
    } else {
        0
    }
}

/// The stretch of a block's right border that runs alongside `content`.
pub(crate) fn border_track(block_area: Rect, content: Rect) -> Rect {
    Rect {
        x: block_area.right().saturating_sub(1),
        y: content.y,
        width: 1,
        height: content.height,
    }
}

/// Draws a vertical scrollbar on `track` when `total` rows do not fit in `viewport`.
/// Costs one column of cells, independent of `total`.
///
/// The track runs on the right border of a block, so it is drawn in `border`, the style of
/// that border: the ring of a pane that has the keyboard stays whole, and only the thumb,
/// a block where the border has a line, stands out of it.
pub(crate) fn render_scrollbar(
    frame: &mut Frame<'_>,
    t: &TuiTheme,
    track: Rect,
    border: Style,
    total: usize,
    viewport: usize,
    scroll: usize,
) {
    if total <= viewport || track.is_empty() {
        return;
    }
    let max_scroll = total - viewport;
    // The thumb reaches the end of the track exactly when the last row is in view.
    let mut state = ScrollbarState::new(max_scroll + 1)
        .position(scroll.min(max_scroll))
        .viewport_content_length(viewport);
    let thumb_style = if t.no_color {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(t.border_focus)
    };
    let track_style = border;
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .thumb_symbol("█")
        .track_style(track_style)
        .thumb_style(thumb_style);
    frame.render_stateful_widget(scrollbar, track, &mut state);
}

/// Bottom border row inside a pane's outer box, where a horizontal scrollbar track runs.
pub(crate) fn bottom_border_track(area: Rect, inner: Rect) -> Rect {
    if area.height == 0 || inner.width == 0 {
        return Rect::default();
    }
    Rect {
        x: inner.x,
        y: area.y + area.height - 1,
        width: inner.width,
        height: 1,
    }
}

/// Renders a horizontal scrollbar along `track` whenever `total > viewport`.
pub(crate) fn render_horizontal_scrollbar(
    frame: &mut Frame<'_>,
    t: &TuiTheme,
    track: Rect,
    border: Style,
    total: usize,
    viewport: usize,
    scroll: usize,
) {
    if total <= viewport || track.is_empty() {
        return;
    }
    let max_scroll = total - viewport;
    let mut state = ScrollbarState::new(max_scroll + 1)
        .position(scroll.min(max_scroll))
        .viewport_content_length(viewport);
    let thumb_style = if t.no_color {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(t.border_focus)
    };
    // Keep the track length stable as the available directions change.
    let scrollbar = Scrollbar::new(ScrollbarOrientation::HorizontalBottom)
        .begin_symbol(Some(if scroll > 0 { "◀" } else { "─" }))
        .end_symbol(Some(if scroll < max_scroll { "▶" } else { "─" }))
        .begin_style(if scroll > 0 { thumb_style } else { border })
        .end_style(if scroll < max_scroll {
            thumb_style
        } else {
            border
        })
        .track_symbol(Some("─"))
        .thumb_symbol("▄")
        .track_style(border)
        .thumb_style(thumb_style);
    frame.render_stateful_widget(scrollbar, track, &mut state);
}

/// What changed in a navigator row, after its name: the line counts of a file, or what it is
/// where its lines are not counted (`Image`, `Binary`, the size of a very large one), the short
/// ids of a submodule pointer (`abc1234..def5678`), or both for a file that shares its path
/// with one. `room` is the width left for it: where both ids of a moved pointer do not fit,
/// the row names the new one only (`..def5678`).
fn change_spans(stat: &FileChangeStat, t: &TuiTheme, room: usize) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut used = 0;
    if !stat.has_counts() {
        // The line counts are on their way: one mark where they will be.
        return vec![Span::styled(" …", Style::default().fg(t.muted))];
    }
    if let Some(said) = glintdiff_core::preview::in_place_of_counts(stat) {
        let said = format!(" {said}");
        used = said.len();
        spans.push(Span::styled(said, Style::default().fg(t.muted)));
    } else if !stat.is_submodule() {
        let added = format!(" +{}", stat.additions);
        let deleted = format!(" -{}", stat.deletions);
        used = added.len() + deleted.len();
        spans.push(Span::styled(added, Style::default().fg(t.add_sign)));
        spans.push(Span::styled(deleted, Style::default().fg(t.del_sign)));
    }
    if let Some(pointer) = &stat.submodule {
        let ids = pointer.compact();
        let ids = if used + 1 + ids.len() <= room {
            ids
        } else {
            pointer.compact_short()
        };
        spans.push(Span::styled(format!(" {ids}"), Style::default().fg(t.info)));
    }
    spans
}

fn short_file_label(path: &str, max_chars: usize) -> String {
    if max_chars == 0 || path.chars().count() <= max_chars {
        return path.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = path
        .chars()
        .rev()
        .take(keep)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("…{tail}")
}

/// Cuts `spans` to `width` columns: a span that does not fit is cut, and what follows it is
/// dropped, so something drawn after them keeps its room.
fn cut_spans_to(spans: &mut Vec<Span<'_>>, width: usize) {
    let mut left = width;
    let mut kept = Vec::new();
    for span in std::mem::take(spans) {
        let w = span.width();
        if w <= left {
            left -= w;
            kept.push(span);
            continue;
        }
        let mut text = String::new();
        let mut used = 0;
        for ch in span.content.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + cw > left {
                break;
            }
            used += cw;
            text.push(ch);
        }
        if !text.is_empty() {
            kept.push(Span::styled(text, span.style));
        }
        break;
    }
    *spans = kept;
}

fn truncate_to_chars(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 {
        return "";
    }
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// The "Open pull request" prompt (`#`): the input, or the fetch in progress, and what went
/// wrong with the last attempt.
fn render_open_pull_request(
    model: &AppModel,
    frame: &mut Frame<'_>,
    area: Rect,
    input: &str,
    error: Option<&str>,
    fetching: Option<&str>,
) {
    let t = &model.tui_theme;
    let width = area.width.saturating_sub(4).min(78);
    let inner_width = usize::from(width.saturating_sub(4)).max(1);
    let muted = Style::default().fg(t.muted);

    let mut lines = vec![
        Line::styled(
            " Review a pull request without checking it out. Your working tree,",
            Style::default().fg(t.ink_secondary),
        ),
        Line::styled(
            " branches and HEAD stay exactly as they are.",
            Style::default().fg(t.ink_secondary),
        ),
        Line::raw(""),
    ];
    let title = match fetching {
        Some(reference) => {
            let said = model
                .opening_activity
                .clone()
                .unwrap_or_else(|| glintdiff_core::pull_request::fetch_activity(reference))
                .text();
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {} ", model.spin.glyph()),
                    Style::default().fg(t.info).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    said,
                    Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::raw(""));
            lines.push(Line::styled(" Esc stops.", muted));
            &[
                (" Open pull request (", None),
                ("Esc: stop", Some(Action::Cancel)),
                (") ", None),
            ][..]
        }
        None => {
            lines.push(Line::from(vec![
                Span::styled(
                    " > ",
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{input}▏"),
                    Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                " Its number (123), owner/repo#123, or its URL.",
                muted,
            ));
            &[
                (" Open pull request (", None),
                ("Enter: open", Some(Action::Confirm)),
                (" · ", None),
                ("Esc: cancel", Some(Action::Cancel)),
                (") ", None),
            ][..]
        }
    };
    let title_text: String = title.iter().map(|(text, _)| *text).collect();
    if let Some(error) = error {
        lines.push(Line::raw(""));
        // Wrapped here rather than by the widget, so the popup can be sized to fit it.
        for (i, chunk) in wrap_words(error, inner_width.saturating_sub(4))
            .into_iter()
            .enumerate()
        {
            let prefix = if i == 0 { " ✗ " } else { "   " };
            lines.push(Line::from(vec![
                Span::styled(prefix, Style::default().fg(t.crit)),
                Span::styled(chunk, Style::default().fg(t.crit)),
            ]));
        }
    }

    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    model.hits.add_segments(
        popup.x.saturating_add(1),
        popup.y,
        popup.right().saturating_sub(1),
        title,
    );
    let block = Block::default()
        .title(title_text)
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(Style::default().fg(if error.is_some() {
            t.crit
        } else {
            t.border_focus
        }));
    frame.render_widget(
        Paragraph::new(lines).style(t.surface_style()).block(block),
        popup,
    );
}

/// Breaks `text` into lines of at most `width` characters at spaces. A word longer than a line
/// is cut.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        loop {
            let used = current.chars().count();
            let needed = word.chars().count() + usize::from(used > 0);
            if used + needed <= width {
                if used > 0 {
                    current.push(' ');
                }
                current.push_str(&word);
                break;
            }
            if used > 0 {
                lines.push(std::mem::take(&mut current));
                continue;
            }
            // The word alone does not fit: cut it.
            let head: String = word.chars().take(width).collect();
            word = word.chars().skip(width).collect();
            lines.push(head);
            if word.is_empty() {
                break;
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub(crate) fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

/// The Worktree Switcher: the main and linked worktrees of the repository, one row each, with
/// the branch or detached commit, what the review database holds about it, and its issue keys.
fn render_worktree_switcher(model: &AppModel, frame: &mut Frame<'_>, area: Rect) {
    let t = &model.tui_theme;
    let popup = centered_rect(92, 76, area);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .title(" Worktree Switcher (gw) ")
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(Style::default().fg(t.border_focus));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let Overlay::WorktreeSwitcher { selected } = &model.overlay else {
        return;
    };
    let base = Style::default().fg(t.ink_secondary);
    // What the list leaves for the rows, under its three header lines.
    const HEADER_LINES: u16 = 3;
    let list_height = usize::from(inner.height.saturating_sub(HEADER_LINES));
    let offset = if list_height == 0 {
        0
    } else {
        (selected + 1).saturating_sub(list_height)
    };
    let end = model.worktrees.len().min(offset + list_height.max(1));
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![Span::styled(
        "j/k move · Enter switch · c compare with base · y copy path · Esc close",
        Style::default().fg(t.muted),
    )]));
    let range = if model.worktrees.is_empty() {
        String::new()
    } else {
        format!(" · {}-{} of {}", offset + 1, end, model.worktrees.len())
    };
    lines.push(Line::from(vec![Span::styled(
        format!("-> {}{range}", model.context.base_ref),
        Style::default().fg(t.warn),
    )]));
    lines.push(Line::raw(""));

    if model.worktrees.is_empty() {
        let text = if model.worktrees_loading {
            "Reading the worktrees…"
        } else if let Some(error) = &model.worktrees_error {
            error.as_str()
        } else {
            "No worktree is listed."
        };
        lines.push(Line::from(vec![Span::styled(
            text.to_string(),
            Style::default().fg(t.muted),
        )]));
        frame.render_widget(Paragraph::new(lines).style(t.surface_style()), inner);
        return;
    }

    let mut worktree_rows: Vec<(usize, u16)> = Vec::new();
    for index in offset..end {
        let worktree = &model.worktrees[index];
        let is_selected = index == *selected;
        let cursor = if is_selected { ">" } else { " " };
        let name_style = if is_selected {
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.ink)
        };
        let mut spans = vec![
            Span::styled(
                format!("{cursor} "),
                Style::default().fg(t.accent_secondary),
            ),
            Span::styled(fit_columns(&worktree.name, 20), name_style),
            Span::styled(
                format!(" {}", fit_columns(&worktree.head_label(), 28)),
                Style::default().fg(t.ink_secondary),
            ),
        ];
        let mut notes: Vec<&str> = Vec::new();
        if worktree.is_current {
            notes.push("current");
        }
        if worktree.is_locked {
            notes.push("locked");
        }
        if worktree.is_prunable {
            notes.push("prunable");
        }
        if !notes.is_empty() {
            spans.push(Span::styled(
                format!(" [{}]", notes.join(", ")),
                Style::default().fg(t.warn),
            ));
        }
        if let Some(reason) = &worktree.lock_reason
            && !reason.is_empty()
        {
            spans.push(Span::styled(
                format!(" {}", one_line(reason)),
                Style::default().fg(t.muted),
            ));
        }
        if let Some(glance) = &worktree.glance
            && let Some(line) = glance.line()
        {
            spans.push(Span::styled(
                format!("  {line}"),
                Style::default().fg(t.muted),
            ));
        }
        for key in &worktree.issue_keys {
            let url = model.external.links.resolve_key(key).url;
            spans.push(Span::raw(" "));
            spans.push(key_span(model, key, url.as_deref(), base));
        }
        let y = inner
            .y
            .saturating_add(HEADER_LINES)
            .saturating_add(u16::try_from(index - offset).unwrap_or(0));
        if y < inner.bottom() {
            worktree_rows.push((index, y));
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines).style(t.surface_style()), inner);
    for (index, y) in worktree_rows {
        model.hits.add(
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
            Hit::DialogItem(index),
        );
    }
}

/// `text` cut to `width` cells with an ellipsis and padded to it, so a column keeps its place
/// however long a worktree's name is.
fn fit_columns(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.width() <= width {
        return format!("{text:<width$}");
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    used += 1;
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}

/// A lock reason as one line: Git writes it into a file, so it may hold a newline.
fn one_line(text: &str) -> String {
    text.lines().map(str::trim).collect::<Vec<_>>().join(" ")
}

/// The question before a switch of review gives up text that is not saved: what would be lost,
/// and the two answers. `Enter` keeps the text; `y` gives it up.
fn render_switch_review_confirm(
    model: &AppModel,
    frame: &mut Frame<'_>,
    area: Rect,
    drafts: &[&'static str],
    discard_selected: bool,
) {
    let t = &model.tui_theme;
    let mut lines = vec![
        Line::from(vec![Span::styled(
            "Another review will replace this one. This would be lost:",
            Style::default().fg(t.ink),
        )]),
        Line::raw(""),
    ];
    for draft in drafts {
        lines.push(Line::from(vec![Span::styled(
            format!("  • {draft}"),
            Style::default().fg(t.warn),
        )]));
    }
    lines.push(Line::raw(""));
    let hint = |text: &'static str, selected: bool| {
        let style = if selected {
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.ink_secondary)
        };
        Span::styled(text, style)
    };
    lines.push(Line::from(vec![
        hint("y: discard and switch", discard_selected),
        Span::styled("    ", Style::default()),
        hint("Esc: keep editing", !discard_selected),
    ]));
    let line_count = lines.len();
    // The box is exactly as tall as what it says (two border rows around the lines), and
    // wide enough for the longest line, up to 64% of the window.
    let needed = u16::try_from(line_count)
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let height = needed.min(area.height);
    let longest = lines.iter().map(Line::width).max().unwrap_or(0);
    let width = u16::try_from(longest)
        .unwrap_or(u16::MAX)
        .saturating_add(4)
        .max(area.width.saturating_mul(64) / 100)
        .min(area.width);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .title(" Switch reviews? ")
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(Style::default().fg(t.border_focus));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    frame.render_widget(Paragraph::new(lines).style(t.surface_style()), inner);
    let y = inner
        .y
        .saturating_add(u16::try_from(line_count.saturating_sub(1)).unwrap_or(0));
    model.hits.add_segments(
        inner.x,
        y,
        inner.right(),
        &[
            ("y: discard and switch", Some(Action::DiscardSwitch)),
            ("    ", None),
            ("Esc: keep editing", Some(Action::Cancel)),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The span found for every piece is the one a search of all spans finds, whether the
    /// spans are in order (followed with a cursor) or not (searched).
    #[test]
    fn covering_spans_are_found_as_a_search_finds_them() {
        type Bounds = (usize, usize);
        let bounds: fn(&Bounds) -> Bounds = |s| *s;
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for round in 0..2_000 {
            let mut spans: Vec<Bounds> = Vec::new();
            let mut at = 0;
            for _ in 0..next(8) {
                let start = at + next(4);
                let end = start + next(5);
                spans.push((start, end));
                at = end;
            }
            if round % 3 == 0 && spans.len() > 1 {
                // Out of order, overlapping or inverted: the search path.
                let i = next(spans.len());
                spans[i] = (next(20), next(20));
            }
            let mut cuts: Vec<usize> = spans.iter().flat_map(|s| [s.0, s.1]).collect();
            cuts.extend([0, 40]);
            cuts.sort_unstable();
            cuts.dedup();
            let mut covering = Covering::new(&spans, bounds);
            for pair in cuts.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let keep = |s: &Bounds| s.0.is_multiple_of(2);
                let searched = spans.iter().find(|s| keep(s) && s.0 <= a && s.1 >= b);
                assert_eq!(covering.find(a, b, keep), searched, "{spans:?} {a}..{b}");
            }
        }
    }

    /// A line with a span for every other byte takes time in proportion to its length.
    #[test]
    fn a_line_of_many_spans_is_built_in_linear_time() {
        let t = TuiTheme::from_core(
            &glintdiff_core::theme::Theme::dark(),
            crate::theme::ColorSupport::TrueColor,
        );
        let line = "\"\"".repeat(300_000);
        let spans: Vec<SyntaxSpan> = (0..300_000)
            .map(|i| SyntaxSpan {
                start: i * 2,
                end: i * 2 + 2,
                kind: SyntaxTokenKind::String,
            })
            .collect();
        let started = std::time::Instant::now();
        let built = build_highlighted_code_spans(&line, &[], &spans, t.bg, t.bg, None, &t);
        assert_eq!(built.len(), 300_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }
}
