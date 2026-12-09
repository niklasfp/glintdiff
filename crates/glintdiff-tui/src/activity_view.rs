//! External work in flight as the terminal draws it: a spinner (or a still mark when
//! animations are off), the activity's sentence from `glintdiff-core::activity`, and a bar
//! for counted work. Used by the footer of a review, the Review Queue's header and the "Open
//! pull request" prompt.

use std::sync::OnceLock;
use std::time::Instant;

use glintdiff_core::activity::{self, Activity};
use glintdiff_core::config::AnimationConfig;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::theme::TuiTheme;

/// Cells of the bar of counted work.
pub const BAR_WIDTH: usize = 10;

/// Which frame of the spinner a frame draws, and whether it may move at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spin {
    /// Time since the app started, in milliseconds. A model that is not run by the event
    /// loop (a test, a headless scene) keeps 0, so it draws the same frame every time.
    pub millis: u64,
    /// `[ui.animations] mode` is not `off`. The terminal cannot ask the system whether to
    /// reduce motion, so `auto` moves.
    pub animate: bool,
}

impl Default for Spin {
    fn default() -> Self {
        Self {
            millis: 0,
            animate: true,
        }
    }
}

impl Spin {
    /// The spin of a frame drawn now, for an app that started at `started`.
    pub fn at(started: Instant, animations: &AnimationConfig) -> Self {
        Self {
            millis: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            animate: Self::animates(animations),
        }
    }

    /// The spin of a frame drawn now: the spinner turns with the time since the first frame
    /// of this process, so switching reviews does not restart it.
    pub fn now(animations: &AnimationConfig) -> Self {
        static STARTED: OnceLock<Instant> = OnceLock::new();
        Self::at(*STARTED.get_or_init(Instant::now), animations)
    }

    /// Whether `[ui.animations]` lets the spinner move.
    pub fn animates(animations: &AnimationConfig) -> bool {
        !animations.is_reduced_motion(false)
    }

    /// The glyph this frame draws.
    pub fn glyph(self) -> &'static str {
        activity::spinner_frame(self.millis, self.animate)
    }
}

/// `⠋ Fetching checks and threads on github.com 20/45 ████░░░░░░`, and ` (+N more)` when
/// `more` other activities are on their way.
pub fn spans(activity: &Activity, more: usize, spin: Spin, t: &TuiTheme) -> Vec<Span<'static>> {
    let mut spans = vec![
        Span::styled(
            format!(" {} ", spin.glyph()),
            Style::default().fg(t.info).add_modifier(Modifier::BOLD),
        ),
        Span::styled(activity.text(), Style::default().fg(t.info)),
    ];
    if let Some(progress) = activity.progress {
        spans.push(Span::styled(
            format!(" {}", activity::progress_bar(progress, BAR_WIDTH)),
            Style::default().fg(t.accent),
        ));
    }
    if more > 0 {
        spans.push(Span::styled(
            activity::more_suffix(more),
            Style::default().fg(t.muted),
        ));
    }
    spans
}
