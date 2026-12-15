//! The About dialog of the terminal app: the app's icon drawn from bars, the name, the
//! version and commit, and the About, Credits and Diagnostics tabs. What it says comes from
//! `glintdiff_core::about`; this module draws it and adds the two facts only the terminal
//! knows, `$TERM` with the colour depth and the graphics protocol it detected.
//!
//! The opening motion is driven by the event loop's existing tick, the way the activity
//! spinner is: [`AboutState::tick`] reads the clock each turn and the frame draws the bars'
//! widths from [`glintdiff_core::about::motion`]. `[ui.animations] mode = "off"` shows the
//! last frame at once, and a model the event loop does not run (a test, a headless scene)
//! settles the motion itself, so every picture it draws is deterministic.
//!
//! At 80×24 the box is 60×22. A smaller terminal shows the name, the version and commit and
//! the sentence as plain lines instead, since the tabs and the icon do not fit.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use glintdiff_core::about::{self, AboutTab, DiagnosticRow, MotionFrame};
use glintdiff_core::config::AnimationConfig;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::activity_view::Spin;
use crate::mouse::{Action, Hit};
use crate::state::{AppModel, Msg};
use crate::theme::TuiTheme;

/// The smallest box the dialog draws in: 60×22, as an 80×24 terminal needs.
const BOX_MIN: (u16, u16) = (60, 22);

/// The largest box the dialog draws in on a wide terminal, so it does not stretch a whole
/// modern window while it does not need to.
const BOX_MAX: (u16, u16) = (88, 30);

/// The box this terminal has room for: 60×22 at 80×24, larger on a wider and taller one, and
/// the fallback when it is smaller than [`BOX_MIN`].
fn box_size(area: Rect) -> Option<(u16, u16)> {
    if area.width < BOX_MIN.0 || area.height < BOX_MIN.1 {
        return None;
    }
    // In `u32`, so a huge terminal cannot overflow the product.
    let grow = |side: u16, num: u32, den: u32, min: u16, max: u16| {
        let side = u32::from(side) * num / den;
        u16::try_from(side).unwrap_or(u16::MAX).clamp(min, max)
    };
    let width = grow(area.width, 3, 4, BOX_MIN.0, BOX_MAX.0);
    let height = grow(area.height, 5, 6, BOX_MIN.1, BOX_MAX.1);
    Some((width, height))
}

/// The opening motion's length in milliseconds.
pub const MOTION_MILLIS: u64 = (about::MOTION_SECONDS * 1000.0) as u64;

/// The row the content of a tab starts on, inside the box: one blank row above the tab strip
/// and one below it.
const CONTENT_ROW: usize = 8;

/// The left bars' full widths, in cells, top to bottom.
const LEFT_BARS: [usize; 4] = [9, 11, 8, 10];

/// The right bars' full widths, in cells, top to bottom: the top row has no bar.
const RIGHT_BARS: [usize; 3] = [10, 8, 6];

/// The About dialog's tab, its opening motion and its copy confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AboutState {
    pub tab: AboutTab,
    /// How far the motion has come, in milliseconds. A model the event loop does not run keeps
    /// it at the end, so a test or a headless scene draws the last frame.
    pub motion_millis: u64,
    /// When the dialog opened, while the event loop is moving it.
    started: Option<Instant>,
    /// The diagnostics were copied: the confirmation shows until the tab changes or the
    /// dialog opens again.
    pub copied: bool,
}

impl Default for AboutState {
    fn default() -> Self {
        Self {
            tab: AboutTab::About,
            motion_millis: MOTION_MILLIS,
            started: None,
            copied: false,
        }
    }
}

impl AboutState {
    /// Opens the dialog on About, with the motion at its start.
    pub fn open(&mut self) {
        self.tab = AboutTab::About;
        self.motion_millis = 0;
        self.copied = false;
        self.started = Some(Instant::now());
    }

    /// Closes the dialog: the next open starts on About again.
    pub fn close(&mut self) {
        self.tab = AboutTab::About;
        self.copied = false;
        self.started = None;
        self.motion_millis = MOTION_MILLIS;
    }

    /// Reads the clock, as the event loop does before each frame. With motion reduced, the
    /// motion lands at once.
    pub fn tick(&mut self, animations: &AnimationConfig) {
        let Some(started) = self.started else {
            return;
        };
        if !Spin::animates(animations) {
            self.motion_millis = MOTION_MILLIS;
            self.started = None;
            return;
        }
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.motion_millis = elapsed.min(MOTION_MILLIS);
        if self.motion_millis >= MOTION_MILLIS {
            self.started = None;
        }
    }

    /// Shows the last frame at once, as a test or a headless scene does.
    pub fn settle(&mut self) {
        self.started = None;
        self.motion_millis = MOTION_MILLIS;
    }

    /// The frame of the motion the dialog draws now.
    pub fn frame(&self) -> MotionFrame {
        about::motion(self.motion_millis as f64 / 1000.0)
    }

    /// Whether the motion is still running, so the event loop keeps drawing.
    pub fn is_moving(&self) -> bool {
        self.started.is_some() && self.motion_millis < MOTION_MILLIS
    }
}

/// The keys of the About dialog: `1` / `2` / `3` and `Tab` switch tabs, `u` checks for updates,
/// `y` copies the diagnostics, `o` opens the repository (or available release), and `Esc` closes.
pub(crate) fn map_key(key: KeyEvent, tab: AboutTab) -> Option<Msg> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => Some(Msg::OverlayCancel),
        KeyCode::Char('1') => Some(Msg::AboutTab(AboutTab::About)),
        KeyCode::Char('2') => Some(Msg::AboutTab(AboutTab::Credits)),
        KeyCode::Char('3') => Some(Msg::AboutTab(AboutTab::Diagnostics)),
        KeyCode::Tab | KeyCode::Right => Some(Msg::AboutTab(tab.step(1))),
        KeyCode::BackTab | KeyCode::Left => Some(Msg::AboutTab(tab.step(-1))),
        KeyCode::Char('u') => Some(Msg::CheckForUpdates),
        KeyCode::Char('y') => Some(Msg::CopyAboutDiagnostics),
        KeyCode::Char('o') => Some(Msg::OpenAboutRepository),
        _ => None,
    }
}

impl AppModel {
    /// The rows of the Diagnostics tab: the build, the system, the terminal's capabilities,
    /// the theme and where the configuration lives.
    pub fn about_diagnostics(&self) -> Vec<DiagnosticRow> {
        let term = self.terminal_term.as_deref().unwrap_or("unknown");
        let graphics = self
            .preview
            .graphics
            .map(|protocol| protocol.label())
            .unwrap_or("none detected");
        let extra = [
            DiagnosticRow::new(
                "Terminal",
                format!("{term} · {}", self.color_support.label()),
            ),
            DiagnosticRow::new("Graphics", graphics),
            DiagnosticRow::new(
                "Updates",
                glintdiff_core::updates::diagnostics_value(
                    self.config.updates.check,
                    self.config.updates.channel,
                    glintdiff_core::updates::install_mode_label(false),
                ),
            ),
        ];
        about::diagnostics(
            &self.theme.label,
            self.config_paths.file(),
            self.config_paths.home(),
            &extra,
        )
    }

    /// The Diagnostics tab as Markdown, put on the clipboard by `y`.
    pub fn about_diagnostics_markdown(&self) -> String {
        about::diagnostics_markdown(&self.about_diagnostics())
    }
}

pub(crate) fn render(model: &AppModel, frame: &mut Frame, area: Rect) {
    let Some((box_width, box_height)) = box_size(area) else {
        render_small(model, frame, area);
        return;
    };
    let box_area = Rect::new(
        area.x + (area.width - box_width) / 2,
        area.y + (area.height - box_height) / 2,
        box_width,
        box_height,
    );
    frame.render_widget(Clear, box_area);
    let t = &model.tui_theme;
    let block = Block::default()
        .title(" About GlintDiff ")
        .title_style(
            Style::default()
                .fg(t.border_focus)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.border_focus))
        .style(t.panel_style());
    let inner = block.inner(box_area);
    frame.render_widget(block, box_area);

    let lines = dialog_lines(model, inner.width as usize, inner.height as usize);
    frame.render_widget(Paragraph::new(lines).style(t.panel_style()), inner);

    // Clicks and the wheel stay in the dialog, and the GitHub line of the About tab is a
    // pressable link where it is drawn, as well as `o`.
    model.hits.add(box_area, Hit::Dialog);
    if model.about.tab == AboutTab::About {
        let width = inner.width as usize;
        let wrapped = wrap(about::WHAT_IT_DOES, width.saturating_sub(6)).len();
        let link_row = CONTENT_ROW + wrapped + 2;
        let y = inner.y.saturating_add(link_row as u16);
        if y < inner.bottom() {
            let x = inner.x.saturating_add(3);
            model.hits.add(
                Rect {
                    x,
                    y,
                    width: REPO_LINK_TEXT.len() as u16,
                    height: 1,
                },
                Hit::Action(Action::OpenAboutRepository),
            );
            model
                .links
                .place(x, y, REPO_LINK_TEXT, glintdiff_core::APP_REPO_URL);
        }
    }
}

fn dialog_lines(model: &AppModel, width: usize, height: usize) -> Vec<Line<'static>> {
    let t = &model.tui_theme;
    let mut rows: Vec<Line<'static>> = Vec::with_capacity(20);
    let frame = model.about.frame();

    // The icon's stars, above the bars.
    let mut stars = RowBuilder::default();
    // Left to right: the row builder only pads forward.
    // The small stars come in once the big one has mostly lit, on core's timeline.
    let settled = frame.glint >= 0.6;
    if settled {
        stars.put(17, "·".to_string(), Style::default().fg(t.muted));
    }
    if frame.glint > 0.0 {
        let mark = if frame.glint < 0.45 {
            "·"
        } else if frame.glint < 0.8 {
            "✧"
        } else {
            "✦"
        };
        stars.put(
            21,
            mark.to_string(),
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        );
    }
    if settled {
        stars.put(25, "✧".to_string(), Style::default().fg(t.muted));
    }
    rows.push(stars.line());

    let tagline = wrap(about::TAGLINE, width.saturating_sub(31));
    for (index, full) in LEFT_BARS.iter().enumerate() {
        let mut row = RowBuilder::default();
        let shown = (*full as f32 * frame.left[index]).round() as usize;
        if shown > 0 {
            row.put(
                3,
                "▀".repeat(shown),
                Style::default().fg(bar_color(t, about::LEFT_BAR_COLORS[index])),
            );
        }
        row.put(14, "▏".to_string(), Style::default().fg(t.border));
        if index > 0 {
            let right = RIGHT_BARS[index - 1];
            let shown = (right as f32 * frame.right[index - 1]).round() as usize;
            if shown > 0 {
                row.put(
                    16,
                    "▀".repeat(shown),
                    Style::default().fg(bar_color(t, about::RIGHT_BAR_COLORS[index - 1])),
                );
            }
        }
        match index {
            0 => put_name(&mut row, 30, &frame, t),
            1 => {
                row.put(30, about::version_line(), Style::default().fg(t.muted));
            }
            2 => {
                if let Some(line) = tagline.first() {
                    row.put(30, line.clone(), Style::default().fg(t.ink_secondary));
                }
            }
            3 => {
                if let Some(line) = tagline.get(1) {
                    row.put(30, line.clone(), Style::default().fg(t.ink_secondary));
                }
            }
            _ => {}
        }
        rows.push(row.line());
    }
    // One blank row above the tab strip, and one below it.
    while rows.len() < CONTENT_ROW - 2 {
        rows.push(Line::raw(""));
    }

    // The tabs, with the selected one on the accent colour.
    let mut tabs = RowBuilder::default();
    let mut at = 2;
    for tab in AboutTab::ALL {
        let selected = tab == model.about.tab;
        let label = format!(" {} {} ", tab.index() + 1, tab.label());
        at = tabs.put(
            at,
            label,
            if selected {
                Style::default()
                    .fg(t.on_accent)
                    .bg(t.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.ink_secondary).bg(t.panel)
            },
        );
    }
    rows.push(tabs.line());
    while rows.len() < CONTENT_ROW {
        rows.push(Line::raw(""));
    }

    // The tab's content. It never takes the keys line's place: a tab that would grow past
    // the room it has is cut here, at the size this box is drawn at.
    let content = match model.about.tab {
        AboutTab::About => about_content(model, t, width),
        AboutTab::Credits => credits_content(t, width),
        AboutTab::Diagnostics => diagnostics_content(model, t, width),
    };
    let room = height.saturating_sub(CONTENT_ROW + 1);
    rows.extend(content.into_iter().take(room));

    // The keys, on the last inner row, whatever the tab holds.
    while rows.len() + 1 < height {
        rows.push(Line::raw(""));
    }
    if height > 0 {
        rows.push(keys_line(model, t));
    }
    rows
}

fn bar_color(t: &TuiTheme, color: about::BarColor) -> Color {
    match color {
        about::BarColor::Neutral => t.muted,
        about::BarColor::Removed => t.crit,
        about::BarColor::Added => t.good,
    }
}

fn put_name(row: &mut RowBuilder, at: usize, frame: &MotionFrame, t: &TuiTheme) {
    let lit = frame.shine.map(|shine| {
        let across = (shine * about::NAME.chars().count() as f32).floor() as usize;
        [across.saturating_sub(1), across]
    });
    let mut column = at;
    for (index, ch) in about::NAME.chars().enumerate() {
        let on = lit.is_some_and(|lit| lit.contains(&index));
        column = row.put(
            column,
            ch.to_string(),
            Style::default()
                .fg(if on { t.accent } else { t.ink })
                .add_modifier(Modifier::BOLD),
        );
    }
}

/// The GitHub line of the About tab, as drawn.
const REPO_LINK_TEXT: &str = "github.com/niklasfp/glintdiff";

fn about_content(model: &AppModel, t: &TuiTheme, width: usize) -> Vec<Line<'static>> {
    use glintdiff_core::updates::UpdateStatus;

    let width = width.saturating_sub(6);
    let mut lines = Vec::new();
    for line in wrap(about::WHAT_IT_DOES, width) {
        lines.push(content_line(line, Style::default().fg(t.ink_secondary)));
    }
    lines.push(Line::raw(""));
    lines.push(content_line(
        about::LICENSE.to_string(),
        Style::default().fg(t.muted),
    ));
    // The indent is a span of its own, so only the link's text is underlined.
    lines.push(Line::from(vec![
        Span::raw("   "),
        Span::styled(
            REPO_LINK_TEXT,
            crate::links::link_style(t, Style::default()),
        ),
    ]));
    lines.push(Line::raw(""));
    let status_style = match &model.update_status {
        UpdateStatus::Available(_) | UpdateStatus::ReadyToRestart { .. } => {
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
        }
        UpdateStatus::UpToDate { .. } => Style::default().fg(t.good),
        UpdateStatus::Error { .. } => Style::default().fg(t.crit),
        UpdateStatus::Checking
        | UpdateStatus::Downloading { .. }
        | UpdateStatus::Verifying { .. }
        | UpdateStatus::Restarting { .. } => Style::default().fg(t.accent),
        UpdateStatus::Idle => Style::default().fg(t.muted),
        // An answer, not a failure: there is nothing on the stable channel yet.
        UpdateStatus::NoStableRelease { .. } => Style::default().fg(t.ink_secondary),
    };
    let status_text = match &model.update_status {
        UpdateStatus::Idle => format!(
            "Updates: {} · press u to check",
            model.config.updates.check.label().to_ascii_lowercase()
        ),
        other => other.status_line(),
    };
    for line in wrap(&status_text, width) {
        lines.push(content_line(line, status_style));
    }
    if let UpdateStatus::Available(up) = &model.update_status {
        for line in wrap(&up.upgrade_hint, width) {
            lines.push(content_line(line, Style::default().fg(t.ink_secondary)));
        }
        // The indent is a span of its own, so only the link's text is underlined.
        lines.push(Line::from(vec![
            Span::styled("   Release: ", Style::default().fg(t.muted)),
            crate::links::link_span(
                model,
                up.release_url.clone(),
                &up.release_url,
                Style::default(),
            ),
        ]));
    }
    lines
}

fn credits_content(t: &TuiTheme, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for line in wrap(about::CREDITS_INTRO, width.saturating_sub(4)) {
        lines.push(content_line(line, Style::default().fg(t.muted)));
    }
    // The rows start where every other line of the box does, and a licence that does not fit
    // after what the project does goes on the line below it.
    const NAME: usize = 3;
    const WHAT: usize = 18;
    for credit in about::CREDITS {
        let mut row = RowBuilder::default();
        let at = row.put(
            NAME,
            credit.name.to_string(),
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        );
        let at = row.put(
            at.max(WHAT),
            credit.what.to_string(),
            Style::default().fg(t.ink_secondary),
        );
        let license = format!("· {}", credit.license);
        let license_style = Style::default().fg(t.muted);
        if at + 1 + license.chars().count() <= width {
            row.put(at + 1, license, license_style);
            lines.push(row.line());
        } else {
            lines.push(row.line());
            let mut below = RowBuilder::default();
            below.put(WHAT, license, license_style);
            lines.push(below.line());
        }
    }
    lines
}

fn diagnostics_content(model: &AppModel, t: &TuiTheme, width: usize) -> Vec<Line<'static>> {
    const VALUE: usize = 16;
    let mut lines = Vec::new();
    // A value too long for the box (a config path outside the home folder) ends in `…` on
    // screen; the copy keeps it whole.
    let room = width.saturating_sub(VALUE + 1).max(1);
    for fact in model.about_diagnostics() {
        let mut row = RowBuilder::default();
        row.put(3, fact.label.to_string(), Style::default().fg(t.muted));
        let value = if fact.value.chars().count() > room {
            let kept: String = fact.value.chars().take(room - 1).collect();
            format!("{kept}…")
        } else {
            fact.value
        };
        row.put(VALUE, value, Style::default().fg(t.ink));
        lines.push(row.line());
    }
    lines.push(Line::raw(""));
    if model.about.copied {
        lines.push(content_line(
            about::COPIED.to_string(),
            Style::default().fg(t.good).add_modifier(Modifier::BOLD),
        ));
    } else {
        for line in wrap(about::DIAGNOSTICS_NOTE, 52) {
            lines.push(content_line(line, Style::default().fg(t.muted)));
        }
    }
    lines
}

fn keys_line(model: &AppModel, t: &TuiTheme) -> Line<'static> {
    let key = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let label = Style::default().fg(t.ink_secondary);
    let mut spans = vec![Span::raw("  ")];
    let mut first = true;
    let opens = if model.update_status.release_url().is_some() {
        "release"
    } else {
        "GitHub"
    };
    for (keys, what) in [
        ("1-3", "tabs"),
        ("u", "updates"),
        ("y", "copy"),
        ("o", opens),
        ("Esc", "close"),
    ] {
        if !first {
            spans.push(Span::styled("   ", label));
        }
        first = false;
        spans.push(Span::styled(keys, key));
        spans.push(Span::styled(format!(" {what}"), label));
    }
    Line::from(spans)
}

fn content_line(text: String, style: Style) -> Line<'static> {
    Line::from(Span::styled(format!("   {text}"), style))
}

/// The dialog in a terminal too small for the box: the name, version and commit and the one
/// sentence, as plain lines. The tabs and the icon do not fit, so they are left out.
fn render_small(model: &AppModel, frame: &mut Frame, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let t = &model.tui_theme;
    frame.render_widget(Clear, area);
    let width = area.width.saturating_sub(2) as usize;
    let mut lines = vec![
        Line::from(Span::styled(
            format!("{} {}", about::NAME, glintdiff_core::APP_VERSION),
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!("Commit {}", glintdiff_core::APP_GIT_SHA),
            Style::default().fg(t.muted),
        )),
    ];
    for line in wrap(about::TAGLINE, width) {
        lines.push(Line::from(Span::styled(
            line,
            Style::default().fg(t.ink_secondary),
        )));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Esc closes",
        Style::default().fg(t.muted),
    )));
    frame.render_widget(
        Paragraph::new(lines)
            .style(t.panel_style())
            .block(
                Block::default()
                    .title(" About GlintDiff ")
                    .title_style(Style::default().fg(t.border_focus))
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(t.border_focus))
                    .style(t.panel_style()),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Builds one line of spans at fixed columns.
#[derive(Default)]
struct RowBuilder {
    spans: Vec<Span<'static>>,
    column: usize,
}

impl RowBuilder {
    /// Puts `text` at `at`, padding with spaces when it is to the right of what is there.
    fn put(&mut self, at: usize, text: String, style: Style) -> usize {
        if at > self.column {
            self.spans.push(Span::raw(" ".repeat(at - self.column)));
            self.column = at;
        }
        let width = text.chars().count();
        self.spans.push(Span::styled(text, style));
        self.column += width;
        self.column
    }

    fn line(&mut self) -> Line<'static> {
        Line::from(std::mem::take(&mut self.spans))
    }
}

/// Wraps `text` at `width` characters, on word boundaries. A word longer than the width is
/// cut at the width.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word = word;
        while word.chars().count() > width {
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            let cut: String = word.chars().take(width).collect();
            let cut_bytes = cut.len();
            lines.push(cut);
            word = &word[cut_bytes..];
        }
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + 1 + word.chars().count() <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(std::mem::take(&mut line));
            line.push_str(word);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_wraps_on_words_and_cuts_a_word_that_is_too_long() {
        assert_eq!(wrap("a b c", 3), vec!["a b", "c"]);
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap("", 10), vec![""]);
    }

    #[test]
    fn the_box_is_sixty_by_twenty_two_at_eighty_by_twenty_four_and_grows() {
        assert_eq!(
            box_size(Rect::new(0, 0, 80, 24)),
            Some((60, 22)),
            "the reference size"
        );
        assert_eq!(
            box_size(Rect::new(0, 0, 120, 40)),
            Some((88, 30)),
            "a large terminal does not get a small box"
        );
        assert_eq!(box_size(Rect::new(0, 0, 59, 24)), None);
        assert_eq!(box_size(Rect::new(0, 0, 80, 21)), None);
    }

    #[test]
    fn the_motion_lands_when_animations_are_off() {
        let mut about = AboutState::default();
        about.open();
        let mut config = AnimationConfig::default();
        config.mode = glintdiff_core::config::AnimationMode::Off;
        about.tick(&config);
        assert_eq!(about.motion_millis, MOTION_MILLIS);
        assert!(!about.is_moving());
    }
}
