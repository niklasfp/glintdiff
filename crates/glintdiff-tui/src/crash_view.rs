//! The notice about a crash of an earlier run, and the overlay that shows its report.
//!
//! What the notice says and what each action does comes from `glintdiff_core::crash::CrashNotice`,
//! which the desktop app draws as well; this module lays it out for the terminal and maps its
//! keys.
//!
//! - **Banner:** a line under the header while the notice stands, naming the key that shows the
//!   report (`!`). Nothing else changes: no key is taken from the review while it shows.
//! - **Overlay** (`!`): the report, scrolled with the usual keys, with `y` (copy, through OSC 52),
//!   `o` (a new GitHub issue in the browser, which the user still has to submit), `d` (dismiss)
//!   and `Esc` (close). Opening it is handling the report: it is marked read, so the next start
//!   does not offer it again. The banner stays until `d`.
//!
//! Only the lines in view are built.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use glintdiff_core::crash;

use crate::state::{AppModel, Effect, Msg, Overlay};

/// The key that opens the report.
pub const OPEN_KEY: char = '!';

/// The banner line, while the notice stands.
pub fn banner(model: &AppModel) -> Option<Line<'static>> {
    let notice = model.crash.as_ref()?;
    Some(Line::from(vec![Span::styled(
        format!(" {OPEN_KEY} Crash report  ·  {} ", notice.sentence()),
        model.tui_theme.banner_style(),
    )]))
}

/// The effect that marks the notice's reports read, the first time an action asks.
fn mark_read(model: &mut AppModel) -> Option<Effect> {
    let paths = model.crash.as_mut()?.take_paths_to_mark();
    (!paths.is_empty()).then_some(Effect::MarkCrashReportsRead(paths))
}

/// `!`: shows the report, when there is one.
pub fn open(model: &mut AppModel) -> Vec<Effect> {
    if model.crash.is_none() {
        return Vec::new();
    }
    model.overlay = Overlay::CrashReport { scroll: 0 };
    mark_read(model).into_iter().collect()
}

/// The number of lines the report has.
fn report_lines(model: &AppModel) -> usize {
    model
        .crash
        .as_ref()
        .map_or(0, |n| n.report().text.lines().count())
}

/// A message while the overlay is open.
pub fn handle(model: &mut AppModel, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();
    let last = report_lines(model).saturating_sub(1);
    let Overlay::CrashReport { scroll } = &mut model.overlay else {
        return effects;
    };
    match msg {
        Msg::OverlayCancel | Msg::Quit | Msg::OpenCrashReport => model.overlay = Overlay::None,
        Msg::MoveDown => *scroll = (*scroll + 1).min(last),
        Msg::MoveUp => *scroll = scroll.saturating_sub(1),
        Msg::HalfPageDown(step) => *scroll = (*scroll + step).min(last),
        Msg::HalfPageUp(step) => *scroll = scroll.saturating_sub(step),
        Msg::JumpTop => *scroll = 0,
        Msg::JumpBottom => *scroll = last,
        Msg::CopyCrashReport => {
            if let Some(notice) = &model.crash {
                effects.push(Effect::CopyCrashReport(notice.report().text.clone()));
            }
        }
        Msg::ReportCrashOnGitHub => {
            if let Some(notice) = &model.crash {
                effects.push(Effect::OpenCrashIssue(notice.issue_url()));
            }
        }
        Msg::DismissCrashNotice => {
            effects.extend(mark_read(model));
            model.crash = None;
            model.overlay = Overlay::None;
        }
        _ => {}
    }
    effects
}

/// The keys of the overlay.
pub fn map_key(key: KeyEvent, half_page: usize) -> Option<Msg> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char(OPEN_KEY) => Some(Msg::OverlayCancel),
        KeyCode::Down | KeyCode::Char('j') => Some(Msg::MoveDown),
        KeyCode::Up | KeyCode::Char('k') => Some(Msg::MoveUp),
        KeyCode::PageDown => Some(Msg::HalfPageDown(half_page * 2)),
        KeyCode::PageUp => Some(Msg::HalfPageUp(half_page * 2)),
        KeyCode::Home | KeyCode::Char('g') => Some(Msg::JumpTop),
        KeyCode::End | KeyCode::Char('G') => Some(Msg::JumpBottom),
        KeyCode::Char('y') => Some(Msg::CopyCrashReport),
        KeyCode::Char('o') => Some(Msg::ReportCrashOnGitHub),
        KeyCode::Char('d') => Some(Msg::DismissCrashNotice),
        _ => None,
    }
}

/// The overlay, in `popup`.
pub fn render(model: &AppModel, frame: &mut Frame<'_>, popup: Rect, scroll: usize) {
    let Some(notice) = &model.crash else {
        return;
    };
    let t = &model.tui_theme;
    // Each action in the title is clicked for what its key does.
    use crate::mouse::Action;
    let title: [(&str, Option<Action>); 9] = [
        (" Crash report — ", None),
        ("y Copy", Some(Action::CopyCrashReport)),
        (" · ", None),
        ("o Report on GitHub", Some(Action::ReportCrash)),
        (" · ", None),
        ("d Dismiss", Some(Action::DismissCrash)),
        (" · ", None),
        ("Esc Close", Some(Action::Cancel)),
        (" ", None),
    ];
    model.hits.add_segments(
        popup.x.saturating_add(1),
        popup.y,
        popup.right().saturating_sub(1),
        &title,
    );
    let block = Block::default()
        .title(title.iter().map(|(text, _)| *text).collect::<String>())
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(Style::default().fg(t.border_focus));
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);

    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Line::styled(
            format!(" {}", model.config_paths.display(&notice.report().path)),
            Style::default().fg(t.muted),
        )),
        parts[0],
    );

    let height = usize::from(parts[1].height);
    let lines: Vec<Line<'static>> = notice
        .report()
        .text
        .lines()
        .skip(scroll)
        .take(height)
        .map(|line| Line::styled(format!(" {line}"), Style::default().fg(t.ink)))
        .collect();
    frame.render_widget(Paragraph::new(lines), parts[1]);

    frame.render_widget(
        Paragraph::new(Line::styled(
            format!(" {}", crash::REDACTION_NOTE),
            Style::default().fg(t.muted).add_modifier(Modifier::ITALIC),
        ))
        .wrap(Wrap { trim: false }),
        parts[2],
    );
}
