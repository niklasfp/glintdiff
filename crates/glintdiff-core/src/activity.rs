//! External work in flight, as both frontends show it: running `gh`, calling GitHub or Jira,
//! fetching a pull request with `git fetch`, importing issue tracker patterns.
//!
//! An [`Activity`] is what one such piece of work says about itself: its [`ActivityKind`], a
//! sentence that stands on its own ("Fetching checks and threads on github.com"), and, when the
//! work is counted, how much of it is done ([`Progress`]). Nothing here starts or watches
//! work: each frontend builds the activities from the state it already keeps (a flag, a
//! pending request, the Review Queue's run) whenever it draws, so an indicator shows exactly as
//! long as that state says the work is on its way and is gone with the answer, a failure or a
//! cancellation.
//!
//! The words come from here and only from here. The terminal app draws an activity with
//! [`spinner_frame`] (or [`STATIC_INDICATOR`] when animations are off) and, for counted work,
//! [`progress_bar`]; the desktop app with Rune's loader and progress ring. Both say
//! [`Activity::text`].

use crate::thread_actions::ThreadAction;

/// What kind of external work an activity is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActivityKind {
    /// The Review Queue asking its hosts: finding the accounts (`gh`), the viewer, the
    /// listings and the facts of each row.
    ReviewQueue,
    /// Looking up a pull request at its host and fetching its commits (`git fetch`).
    OpenPullRequest,
    /// Syncing the review's pull request, its discussion and threads, and its issues.
    SyncContext,
    /// Publishing the review to the pull request.
    PublishReview,
    /// Replying to, resolving or reopening a review thread on GitHub.
    ThreadAction,
    /// Importing issue tracker patterns from GitHub.
    ImportPatterns,
    /// Reading the details of a pull request the Review Queue lists, from its host.
    PullRequestDetails,
    /// Checking GitHub Releases for a newer signed version of GlintDiff.
    UpdateCheck,
    /// Downloading and verifying a signed desktop update archive.
    UpdateDownload,
}

/// How much of counted work is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

impl Progress {
    /// `done` of `total`, with `done` never past `total`.
    pub fn new(done: usize, total: usize) -> Self {
        Self {
            done: done.min(total),
            total,
        }
    }

    /// The share done, in `0.0..=1.0`; nothing to do counts as done.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            self.done as f32 / self.total as f32
        }
    }

    /// `20/45`.
    pub fn count(&self) -> String {
        format!("{}/{}", self.done, self.total)
    }
}

/// One piece of external work on its way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub kind: ActivityKind,
    /// What is being done, as a sentence that needs nothing around it, without a trailing
    /// ellipsis: frontends add their own indicator.
    pub label: String,
    /// How much is done, when the work is counted.
    pub progress: Option<Progress>,
}

impl Activity {
    pub fn new(kind: ActivityKind, label: impl Into<String>) -> Self {
        Self {
            kind,
            label: label.into(),
            progress: None,
        }
    }

    /// The same activity, counted.
    pub fn with_progress(mut self, done: usize, total: usize) -> Self {
        self.progress = Some(Progress::new(done, total));
        self
    }

    /// What a status line says: the label, with the count when there is one
    /// ("Fetching checks and threads on github.com 20/45"), else an ellipsis.
    pub fn text(&self) -> String {
        match self.progress {
            Some(progress) => format!("{} {}", self.label, progress.count()),
            None => format!("{}…", self.label),
        }
    }

    /// Syncing the pull request and issues of the review.
    pub fn syncing_context() -> Self {
        Self::new(
            ActivityKind::SyncContext,
            "Syncing the pull request and its issues",
        )
    }

    /// Publishing the review; `pr_number` when it is known.
    pub fn publishing_review(pr_number: Option<u64>) -> Self {
        Self::new(
            ActivityKind::PublishReview,
            match pr_number {
                Some(number) => format!("Publishing the review to PR #{number}"),
                None => "Publishing the review".to_string(),
            },
        )
    }

    /// A reply, resolve or reopen on its way to GitHub.
    pub fn thread_action(action: &ThreadAction) -> Self {
        let label = action.sending_message().trim_end_matches('…');
        Self::new(ActivityKind::ThreadAction, label)
    }

    /// Fetching the pull request `reference`, while its step is not known.
    pub fn fetching_pull_request(reference: &str) -> Self {
        Self::new(
            ActivityKind::OpenPullRequest,
            format!("Fetching pull request {reference}"),
        )
    }

    /// Switching to the review of the fetched pull request `reference`.
    pub fn opening_review(reference: &str) -> Self {
        Self::new(
            ActivityKind::OpenPullRequest,
            format!("Opening the review of pull request {reference}"),
        )
    }

    /// Reading the details of the pull request `reference` (`acme/app#12`) from its host,
    /// for the row chosen in the Review Queue.
    pub fn reading_details(reference: &str) -> Self {
        Self::new(
            ActivityKind::PullRequestDetails,
            format!("Reading the details of {reference}"),
        )
    }

    /// Importing issue tracker patterns.
    pub fn importing_patterns() -> Self {
        Self::new(
            ActivityKind::ImportPatterns,
            "Importing issue tracker patterns from GitHub",
        )
    }

    /// Checking for a signed release update.
    pub fn checking_updates() -> Self {
        Self::new(ActivityKind::UpdateCheck, "Checking for updates")
    }

    /// Downloading and verifying a desktop update (`version`), optionally counted in KiB.
    pub fn downloading_update(version: &str, downloaded: u64, total: Option<u64>) -> Self {
        let activity = Self::new(
            ActivityKind::UpdateDownload,
            format!("Downloading GlintDiff {version}"),
        );
        match total.filter(|&t| t > 0) {
            Some(total) => {
                // Report in KiB so counts stay legible and within `usize` on 32-bit platforms.
                let done_kib = (downloaded / 1024).min(usize::MAX as u64) as usize;
                let total_kib = (total / 1024).max(1).min(usize::MAX as u64) as usize;
                activity.with_progress(done_kib, total_kib)
            }
            None => activity,
        }
    }
}

/// What one line says about everything on its way: the first activity's text, and how many
/// more there are. `None` when nothing is.
pub fn summary(activities: &[Activity]) -> Option<String> {
    let first = activities.first()?;
    Some(format!(
        "{}{}",
        first.text(),
        more_suffix(activities.len() - 1)
    ))
}

/// What follows the first activity when `more` others are on their way: ` (+2 more)`, or
/// nothing.
pub fn more_suffix(more: usize) -> String {
    match more {
        0 => String::new(),
        n => format!(" (+{n} more)"),
    }
}

/// The terminal's spinner, one frame every [`FRAME_MILLIS`].
pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// How long one frame of the spinner shows.
pub const FRAME_MILLIS: u64 = 100;

/// What stands in for the spinner while animations are off.
pub const STATIC_INDICATOR: &str = "⋯";

/// The spinner's glyph `elapsed_millis` after the app started; [`STATIC_INDICATOR`] when it
/// must not move.
pub fn spinner_frame(elapsed_millis: u64, animate: bool) -> &'static str {
    if !animate {
        return STATIC_INDICATOR;
    }
    let index = (elapsed_millis / FRAME_MILLIS) % SPINNER_FRAMES.len() as u64;
    SPINNER_FRAMES[index as usize]
}

/// A bar of `width` cells for the terminal, filled in proportion to `progress`: `███░░░`. A
/// cell is filled only once its share is done, so a bar is full only when everything is.
pub fn progress_bar(progress: Progress, width: usize) -> String {
    let filled = (progress.done * width)
        .checked_div(progress.total)
        .unwrap_or(width)
        .min(width);
    let mut bar = "█".repeat(filled);
    bar.push_str(&"░".repeat(width - filled));
    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_counted_activity_says_its_count_and_an_uncounted_one_an_ellipsis() {
        let counted =
            Activity::new(ActivityKind::ReviewQueue, "Fetching checks").with_progress(20, 45);
        assert_eq!(counted.text(), "Fetching checks 20/45");
        assert_eq!(
            Activity::syncing_context().text(),
            "Syncing the pull request and its issues…"
        );
    }

    #[test]
    fn progress_never_passes_its_total_and_nothing_to_do_is_done() {
        assert_eq!(
            Progress::new(50, 45),
            Progress {
                done: 45,
                total: 45
            }
        );
        assert_eq!(Progress::new(0, 0).fraction(), 1.0);
        assert!((Progress::new(1, 4).fraction() - 0.25).abs() < f32::EPSILON);
    }

    #[test]
    fn a_bar_fills_a_cell_only_once_its_share_is_done() {
        assert_eq!(progress_bar(Progress::new(0, 45), 6), "░░░░░░");
        assert_eq!(progress_bar(Progress::new(20, 45), 6), "██░░░░");
        assert_eq!(progress_bar(Progress::new(44, 45), 6), "█████░");
        assert_eq!(progress_bar(Progress::new(45, 45), 6), "██████");
        assert_eq!(progress_bar(Progress::new(0, 0), 3), "███");
    }

    #[test]
    fn the_spinner_turns_with_time_and_stands_still_without_animations() {
        assert_eq!(spinner_frame(0, true), SPINNER_FRAMES[0]);
        assert_eq!(spinner_frame(FRAME_MILLIS * 3 + 5, true), SPINNER_FRAMES[3]);
        assert_eq!(spinner_frame(FRAME_MILLIS * 10, true), SPINNER_FRAMES[0]);
        assert_eq!(spinner_frame(12_345, false), STATIC_INDICATOR);
    }

    #[test]
    fn a_summary_names_the_first_activity_and_counts_the_rest() {
        assert_eq!(summary(&[]), None);
        let both = [
            Activity::syncing_context(),
            Activity::thread_action(&ThreadAction::Resolve),
        ];
        assert_eq!(
            summary(&both).as_deref(),
            Some("Syncing the pull request and its issues… (+1 more)")
        );
        assert_eq!(
            Activity::thread_action(&ThreadAction::Resolve).label,
            "Resolving the thread on GitHub"
        );
        assert_eq!(
            Activity::publishing_review(Some(12)).text(),
            "Publishing the review to PR #12…"
        );
        assert_eq!(more_suffix(0), "");
        assert_eq!(more_suffix(2), " (+2 more)");
        assert_eq!(
            Activity::fetching_pull_request("acme/app#7").text(),
            "Fetching pull request acme/app#7…"
        );
        assert_eq!(
            Activity::opening_review("acme/app#7").text(),
            "Opening the review of pull request acme/app#7…"
        );
    }
}
