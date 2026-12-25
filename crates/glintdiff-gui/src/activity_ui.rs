//! External work in flight as the desktop app draws it: running `gh`, calling GitHub or Jira,
//! fetching a pull request, importing issue tracker patterns. What is on its way and what it
//! is called come from `glintdiff_core::activity`; this module draws it with Rune's loader
//! (uncounted work) or progress ring (counted work) beside the activity's sentence.
//!
//! Both follow `[ui.animations]`: the window hands the effective reduced-motion setting to
//! Rune every frame, and under it the loader stands still at twelve o'clock. Nothing here
//! keeps state: the activities are worked out from the state that says each piece of work is
//! on its way, so an indicator is gone in the frame its answer, failure or cancellation is
//! applied.

use glintdiff_core::activity::{self, Activity, ActivityKind};
use rune::{El, el, row, text};
use rune_kit::{Kit, Loader, ProgressCircle};

use crate::AppState;
use crate::frame_ui::WindowTab;
use crate::theme::GuiTheme;

/// Rune key of the indicator in the status bar.
pub const STATUS_ACTIVITY_KEY: &str = "status-activity";

/// Rune key of the indicator of the Review Queue's run above the rows on Home.
pub const QUEUE_ACTIVITY_KEY: &str = "home-queue-activity";

/// Rune key of the indicator in the "Open pull request" prompt.
pub const OPEN_PR_ACTIVITY_KEY: &str = "open-pr-activity";

impl AppState {
    /// The external work on its way, the one that started first first: the Review Queue's
    /// run, the details Home reads, a pull request being opened, a sync, a publish, a
    /// thread action and an import of issue tracker patterns.
    pub fn activities(&self) -> Vec<Activity> {
        let mut out = Vec::new();
        if let Some(activity) = self.queue.queue.activity() {
            out.push(activity);
        }
        if let Some(activity) = self.queue_detail_activity() {
            out.push(activity);
        }
        if let Some(activity) = self.opening_activity() {
            out.push(activity);
        }
        if self.is_syncing_external() {
            out.push(Activity::syncing_context());
        }
        if self.is_publishing() {
            out.push(Activity::publishing_review(
                self.external.pull_request.as_ref().map(|pr| pr.number),
            ));
        }
        if let Some(pending) = self.thread_actions.running() {
            out.push(Activity::thread_action(&pending.action));
        }
        if self.importing_patterns() {
            out.push(Activity::importing_patterns());
        }
        match &self.updates.status {
            glintdiff_core::updates::UpdateStatus::Checking => {
                out.push(Activity::checking_updates());
            }
            glintdiff_core::updates::UpdateStatus::Downloading {
                version,
                downloaded,
                total,
            } => {
                out.push(Activity::downloading_update(version, *downloaded, *total));
            }
            _ => {}
        }
        out
    }
}

/// The mark of `activity`: a loader for uncounted work, a ring filled to the share done for
/// counted work.
pub(crate) fn mark(activity: &Activity, theme: &GuiTheme, kit: &Kit) -> El {
    let size = (theme.fonts.ui.line_height * 0.8).round().max(10.0);
    match activity.progress {
        Some(progress) => ProgressCircle::new(progress.fraction())
            .size(size)
            .label(activity.label.clone())
            .build(kit),
        None => Loader::new().size(size).color(theme.accent).build(kit),
    }
}

/// `◌ Fetching checks and threads on github.com 20/45`, with ` (+N more)` when `more` other
/// activities are on their way, under `key`.
pub fn indicator(
    key: &'static str,
    activity: &Activity,
    more: usize,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let said = format!("{}{}", activity.text(), activity::more_suffix(more));
    row()
        .key(key)
        .role("status")
        .label(said.clone())
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .child(mark(activity, theme, kit))
        .child(
            text(said)
                .truncate()
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.accent),
        )
}

/// The status bar's indicator: the first activity and how many more there are. `None` when
/// nothing is on its way.
pub fn status_indicator(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let mut activities = s.activities();
    // The head of the Overview says it itself.
    if s.tab() == WindowTab::Overview && !s.covers_review() {
        activities.retain(|activity| activity.kind != ActivityKind::SyncContext);
    }
    let first = activities.first()?;
    Some(indicator(
        STATUS_ACTIVITY_KEY,
        first,
        activities.len() - 1,
        theme,
        kit,
    ))
}

/// A thin separator between the indicator and the status message.
pub fn separator(theme: &GuiTheme) -> El {
    el().w(1.0).h(12.0).fill(theme.border)
}

/// What one line says about everything on its way, for tests and the accessibility tree.
pub fn summary(s: &AppState) -> Option<String> {
    activity::summary(&s.activities())
}
