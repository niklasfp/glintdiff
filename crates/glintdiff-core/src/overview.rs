//! What there is to say about a review as a whole, before any of its files is opened: what it
//! is, how far it is, what is in the way of it, and which file is next. The desktop app draws
//! a page from it.
//!
//! It is made from three sources, and never in a frame:
//!
//! - the change list, its summary and the review's [`ExternalReviewContext`], which a frontend
//!   already holds,
//! - [`OverviewFacts`], what only the repository and the review database know, read by the
//!   worker ([`crate::worker::WorkerReq::LoadOverview`]),
//! - [`HostState`], how the last question to the pull request's host ended.
//!
//! Text a host sent (names of people and checks) is made one plain line here
//! ([`card_line`]), and an address is kept only when it is `http(s)`.

pub mod files;
#[doc(hidden)]
pub mod sample;

use std::fmt::Write as _;

use chrono::{DateTime, Utc};

use crate::comment_time::Clock;
use crate::git::{DiffTarget, FileChangeStat, GitRepository, RepoContext};
use crate::link_preview::card_line;
use crate::providers::{
    ChecksRead, CiCheck, ExternalReviewContext, IssueRow, MergeState, ProviderErrorKind,
    PullRequestInfo, ReviewState,
};
use crate::pull_request::PullRequestKey;
use crate::references::is_http_url;
use crate::refs::{AheadBehind, AheadBehindTip, ahead_behind};
use crate::review_queue::detail::CheckOutcome;
use crate::review_scope::since_which_head;
use crate::store::DerivedStatus;
use crate::{ReviewProgressSummary, ReviewWorkspace, ReviewedFileEntry};

/// The most uncommitted files listed. More are counted.
pub const MAX_UNCOMMITTED_ROWS: usize = 50;
/// Characters of a name (a person, a check, a branch) a host sent.
const MAX_NAME_CHARS: usize = 80;
/// Characters of a line of a host's own words, such as a title.
const MAX_LINE_CHARS: usize = 300;
/// Characters of the sentence of a failure, which can hold a host's own words.
const MAX_MESSAGE_CHARS: usize = 400;

/// What a review is of, which is the first thing the page says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubjectKind {
    /// A pull request, fetched or of the checked-out branch.
    PullRequest,
    /// The checked-out branch with its working tree, without a pull request.
    Branch,
    /// Two revisions, one against the other, with nothing checked out.
    Comparison,
}

impl SubjectKind {
    pub fn of(target: &DiffTarget, pr: Option<&PullRequestInfo>) -> Self {
        if pr.is_some() || PullRequestKey::from_target(target).is_some() {
            Self::PullRequest
        } else if target.is_checked_out() {
            Self::Branch
        } else {
            Self::Comparison
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::PullRequest => "Pull request",
            Self::Branch => "Branch on this machine",
            Self::Comparison => "Comparison",
        }
    }
}

/// How something stands, for its icon and colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    /// Not done yet, or somebody has to act.
    Waiting,
    Bad,
    /// Neither: said for completeness.
    Neutral,
    /// Not known. It is said, never left out.
    Unknown,
}

/// One line about how something stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateLine {
    pub tone: Tone,
    pub text: String,
}

fn line(tone: Tone, text: impl Into<String>) -> StateLine {
    StateLine {
        tone,
        text: text.into(),
    }
}

/// `1 file`, `3 files`.
pub fn count(n: usize, one: &str, many: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    }
}

/// How many commits the review has that its base does not: `3 commits`, or `more than 200
/// commits` where the list of them was cut.
pub fn commits_text(context: &RepoContext) -> String {
    let listed = count(context.commits.len(), "commit", "commits");
    match context.commits_cut {
        true => format!("more than {listed}"),
        false => listed,
    }
}

/// The button that leads to all of these commits. It names their number only when that is
/// known.
pub fn all_commits_label(context: &RepoContext) -> String {
    match context.commits_cut {
        true => "Show all commits".to_string(),
        false => format!("Show all {}", commits_text(context)),
    }
}

// --- Which file is next -------------------------------------------------------------------

/// Why a file is the one to go on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextReason {
    /// It was reviewed, and has changed since.
    Changed,
    /// Some of it was reviewed, or it was flagged to come back to.
    Started,
    /// It is the next one of the list.
    Next,
}

/// The file a review goes on with, as its place in the order that was asked with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NextUp {
    pub at: usize,
    pub reason: NextReason,
}

/// The file to go on with out of `entries`, in the order the list shows them: one that changed
/// after it was reviewed, then one that was started, then the first that is not reviewed.
/// `None` when nothing is left in what is shown.
pub fn next_up<'a>(entries: impl IntoIterator<Item = &'a ReviewedFileEntry>) -> Option<NextUp> {
    let mut best: Option<NextUp> = None;
    for (at, entry) in entries.into_iter().enumerate() {
        if entry.is_read() {
            continue;
        }
        let reason = match entry.status {
            // Nothing can come before the first of these.
            DerivedStatus::Stale => {
                return Some(NextUp {
                    at,
                    reason: NextReason::Changed,
                });
            }
            DerivedStatus::Flagged | DerivedStatus::Question => NextReason::Started,
            _ if entry.marked_hunks > 0 => NextReason::Started,
            _ => NextReason::Next,
        };
        let better = match best {
            None => true,
            Some(held) => held.reason == NextReason::Next && reason == NextReason::Started,
        };
        if better {
            best = Some(NextUp { at, reason });
        }
    }
    best
}

/// What the button that goes on with the review says, for the file at `path`; without one
/// there is nothing left to review.
pub fn continue_label(next: Option<(&str, NextReason)>, summary: &ReviewProgressSummary) -> String {
    let Some((path, reason)) = next else {
        return "Look through the changes".to_string();
    };
    let name = path.rsplit('/').next().unwrap_or(path);
    let begun = summary.reviewed_files > 0 || reason != NextReason::Next;
    if begun {
        format!("Continue with {name}")
    } else {
        format!("Start with {name}")
    }
}

// --- What only the repository knows ---------------------------------------------------------

/// A base branch of this machine that lags behind the branch it follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BehindUpstream {
    /// The local branch the review is compared with.
    pub base: String,
    /// The branch it follows, as `origin/main`.
    pub upstream: String,
    /// How many commits it lacks.
    pub behind: AheadBehind,
    /// How many commits this review counts as its own that are in the upstream branch already:
    /// other people's work, shown as if it were this branch's.
    pub already_there: u32,
    /// Every commit of the review is there: it was merged, or never had one of its own.
    pub merged: bool,
}

impl BehindUpstream {
    /// What the page says. The commits that are not this branch's own come first, because
    /// they are what a reader would take for the change.
    pub fn sentence(&self) -> String {
        let Self { base, upstream, .. } = self;
        let behind = if self.behind.behind_capped || self.behind.behind_unknown {
            format!("many commits behind {upstream}")
        } else {
            format!(
                "{} behind {upstream}",
                count(self.behind.behind as usize, "commit", "commits")
            )
        };
        if self.merged {
            let commits = match self.already_there {
                1 => "The only commit here is".to_string(),
                n => format!("All {n} commits here are"),
            };
            return format!(
                "{commits} in {upstream} already: this is merged, or has no commit of its own \
                 yet. {base} on this machine is {behind}."
            );
        }
        match self.already_there {
            0 => format!("{base} on this machine is {behind}."),
            1 => format!(
                "1 of the commits here is in {upstream} already and is not this branch's own: \
                 {base} on this machine is {behind}."
            ),
            n => format!(
                "{n} of the commits here are in {upstream} already and are not this branch's \
                 own: {base} on this machine is {behind}."
            ),
        }
    }

    /// Whether the changes shown are not only this branch's own.
    pub fn counts_others(&self) -> bool {
        self.already_there > 0 && !self.merged
    }
}

/// The reviewer's last pass over a range at another version than the one there is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastPass {
    pub at: DateTime<Utc>,
    /// Commits there are now that were not there then. `None` when the commit of then is gone,
    /// or the branch was rewritten, and the number would say nothing.
    pub landed: Option<usize>,
    /// There are more of them than `landed` says: the count stopped there.
    pub landed_capped: bool,
}

/// What the repository and the review database say about the review as a whole.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverviewFacts {
    pub behind_upstream: Option<BehindUpstream>,
    /// The reviewer chose the base for this branch, so it can be given back.
    pub base_chosen: bool,
    /// The files that are not committed, the first [`MAX_UNCOMMITTED_ROWS`] of them with their
    /// line counts. Only for the checked-out branch.
    pub uncommitted: Vec<FileChangeStat>,
    pub uncommitted_total: usize,
    /// Which files are not committed could not be read: that none are listed says nothing.
    pub uncommitted_unknown: bool,
    pub last_pass: Option<LastPass>,
    /// There is a remote to ask for a pull request.
    pub has_host: bool,
}

/// What it takes to compare the review with another base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseChange {
    /// The checked-out branch keeps its base in the review database, for every window and for
    /// the next start ([`crate::store::ReviewStore::set_base_ref_override`]).
    Remember(String),
    /// A comparison names its base itself. It stays the same review.
    Review(DiffTarget),
}

/// How to compare what `target` reviews with `base`.
pub fn compare_with(target: &DiffTarget, base: &str) -> BaseChange {
    match target {
        DiffTarget::Range {
            head, name, part, ..
        } => BaseChange::Review(DiffTarget::Range {
            base: base.to_string(),
            head: head.clone(),
            name: name.clone(),
            part: part.clone(),
        }),
        _ => BaseChange::Remember(base.to_string()),
    }
}

/// Whether the base of `context` is a branch of this machine that lags behind the one it
/// follows. Read-only and bounded, like every ahead/behind count. Not for a fetched pull
/// request: its base was fetched with it, and has only its name in common with that branch.
pub fn behind_upstream(git: &GitRepository, context: &RepoContext) -> Option<BehindUpstream> {
    let (upstream, upstream_oid) = git.upstream_of(&context.base_ref)?;
    let base_oid = context.base_oid.clone()?;
    let distance = |from: &str, to: &str| {
        let tip = AheadBehindTip {
            key: String::new(),
            oid: to.to_string(),
        };
        let counts = ahead_behind(git, from, &[tip]).ok()?;
        counts.into_iter().next().map(|(_, counted)| counted)
    };
    let behind = distance(&upstream_oid, &base_oid)?;
    if behind.behind == 0 && !behind.behind_unknown {
        return None;
    }
    let ahead_of = |oid: &str| {
        let counted = distance(oid, context.head_oid.as_deref()?)?;
        (!counted.ahead_unknown && !counted.ahead_capped).then_some(counted.ahead)
    };
    let (already_there, merged) = match (ahead_of(&base_oid), ahead_of(&upstream_oid)) {
        (Some(of_base), Some(of_upstream)) => (
            of_base.saturating_sub(of_upstream),
            of_base > 0 && of_upstream == 0,
        ),
        _ => (0, false),
    };
    Some(BehindUpstream {
        base: context.base_ref.clone(),
        upstream,
        behind,
        already_there,
        merged,
    })
}

impl ReviewWorkspace {
    /// Reads what the page about the whole review needs besides the change list. A part that
    /// cannot be read is left out: nothing on the page depends on all of it being there.
    pub fn overview_facts(&self) -> OverviewFacts {
        let mut facts = OverviewFacts {
            behind_upstream: PullRequestKey::from_target(&self.target)
                .is_none()
                .then(|| behind_upstream(&self.git, &self.context))
                .flatten(),
            has_host: self.review_remote_url().is_some(),
            ..OverviewFacts::default()
        };
        if self.target.is_checked_out() {
            facts.base_chosen = self
                .store
                .get_session_by_branch(&self.context.branch_name)
                .ok()
                .flatten()
                .is_some_and(|session| session.base_ref_override.is_some());
            let uncommitted = DiffTarget::UncommittedOnly;
            match self.git.list_change_rows(&self.context, &uncommitted, None) {
                Ok(mut rows) => {
                    facts.uncommitted_total = rows.len();
                    rows.truncate(MAX_UNCOMMITTED_ROWS);
                    // A row whose file cannot be read keeps its place without counts.
                    let _ = self.complete_stats(&mut rows);
                    facts.uncommitted = rows;
                }
                Err(_) => facts.uncommitted_unknown = true,
            }
        } else {
            facts.last_pass = self.last_pass();
        }
        facts
    }

    fn last_pass(&self) -> Option<LastPass> {
        let heads = self.store.reviewed_heads(self.session.id).ok()?;
        let current = self.context.head_oid.as_deref()?;
        let head = since_which_head(&heads, current)?;
        let at = DateTime::from_timestamp_millis(head.finished_at.unwrap_or(head.started_at))?;
        let counted = if head.oid == current {
            Some((0, false))
        } else {
            let tip = AheadBehindTip {
                key: String::new(),
                oid: current.to_string(),
            };
            // A commit of then that is not in the branch any more: it was rewritten.
            ahead_behind(&self.git, &head.oid, &[tip])
                .ok()
                .and_then(|counts| counts.into_iter().next())
                .filter(|(_, c)| c.behind == 0 && !c.behind_unknown && !c.ahead_unknown)
                .map(|(_, c)| (c.ahead as usize, c.ahead_capped))
        };
        Some(LastPass {
            at,
            landed: counted.map(|(landed, _)| landed),
            landed_capped: counted.is_some_and(|(_, capped)| capped),
        })
    }
}

// --- How far the review is --------------------------------------------------------------------

/// The sentence about the reviewer's own review, in the pieces a frontend may set apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgressText {
    /// `3 of 9 files are reviewed.`
    pub counted: String,
    /// What has changed since the last pass, when something has. Worth setting apart.
    pub news: Option<String>,
}

impl ProgressText {
    pub fn text(&self) -> String {
        match &self.news {
            Some(news) => format!("{} {news}", self.counted),
            None => self.counted.clone(),
        }
    }
}

/// Said where the uncommitted files would be listed when they could not be read.
pub const UNCOMMITTED_UNKNOWN: &str =
    "Which files are uncommitted is not known: the working tree could not be read.";

/// How far the review is, counted by the summary of the change list and by nothing else.
pub fn progress_text(
    summary: &ReviewProgressSummary,
    context: &RepoContext,
    facts: Option<&OverviewFacts>,
    clock: &Clock,
) -> ProgressText {
    let (all, done) = (summary.total_files, summary.reviewed_files);
    let unknown = facts.is_some_and(|facts| facts.uncommitted_unknown);
    let counted = match (all, done) {
        (0, _) if context.on_base_branch && unknown => {
            format!("This is {} itself. {UNCOMMITTED_UNKNOWN}", context.branch())
        }
        (0, _) if context.on_base_branch => format!(
            "This is {} itself, and nothing in it is uncommitted: there is nothing to review.",
            context.branch()
        ),
        (0, _) => format!(
            "There are no changes against {}: nothing to review.",
            context.base_ref
        ),
        (1, 0) => "The only file is not reviewed yet.".to_string(),
        (1, _) => "The only file is reviewed.".to_string(),
        (all, 0) => format!("None of the {all} files is reviewed yet."),
        (all, done) if all == done => format!("All {all} files are reviewed."),
        (all, 1) => format!("1 of {all} files is reviewed."),
        (all, done) => format!("{done} of {all} files are reviewed."),
    };
    let stale = summary.stale_files;
    let pass = facts.and_then(|facts| facts.last_pass.as_ref());
    let news = match pass {
        Some(LastPass {
            at,
            landed,
            landed_capped,
        }) if *landed != Some(0) => {
            let what = match landed {
                Some(n) if *landed_capped => format!("At least {n} commits have landed"),
                Some(1) => "1 commit has landed".to_string(),
                Some(n) => format!("{n} commits have landed"),
                None => "The branch was rewritten".to_string(),
            };
            let changed = match stale {
                0 => String::new(),
                1 => ", and 1 file you had finished has changed".to_string(),
                n => format!(", and {n} files you had finished have changed"),
            };
            Some(format!(
                "{what} since your last pass on {}{changed}.",
                clock.day(*at)
            ))
        }
        _ if stale == 1 => Some("1 file has changed since you reviewed it.".to_string()),
        _ if stale > 1 => Some(format!(
            "{stale} files have changed since you reviewed them."
        )),
        _ => None,
    };
    ProgressText { counted, news }
}

// --- What the host said -------------------------------------------------------------------------

/// Why the pull request's host, or an issue tracker, did not answer.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncFailure {
    /// What was asked for: `None` the pull request, else the key of an issue.
    pub issue: Option<String>,
    pub kind: ProviderErrorKind,
    pub retry_at: Option<DateTime<Utc>>,
    /// The whole sentence of the provider.
    pub message: String,
}

impl SyncFailure {
    pub fn of(issue: Option<&str>, error: &crate::CoreError) -> Self {
        let typed = error.provider_error();
        Self {
            issue: issue.map(str::to_string),
            kind: typed.map_or(ProviderErrorKind::Other, |e| e.kind),
            retry_at: typed.and_then(|e| e.retry_at),
            message: card_line(&error.to_string(), MAX_MESSAGE_CHARS),
        }
    }
}

/// How the last question to the pull request's host ended, in this window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HostState {
    /// Not asked since the review was opened.
    #[default]
    NotAsked,
    /// It answered. `moved` says that it has a newer version than the one shown.
    Answered {
        at: DateTime<Utc>,
        moved: Option<String>,
    },
    Failed(SyncFailure),
}

/// What the page says about the host above everything else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostNote {
    pub tone: Tone,
    pub text: String,
    /// What asking the host once more is called; `None` where that would not help.
    pub ask: Option<&'static str>,
}

/// What is missing or old about the pull request, in words for whoever reads the page; `None`
/// when there is nothing to say. `asking` is while a request is on its way.
pub fn host_note(
    kind: SubjectKind,
    pr: Option<&PullRequestInfo>,
    host: &HostState,
    facts: Option<&OverviewFacts>,
    clock: &Clock,
) -> Option<HostNote> {
    let name = pr.map_or_else(|| "GitHub".to_string(), PullRequestInfo::host_name);
    let stored = |text: String| match pr {
        Some(pr) => format!(
            "{text} What is shown was read {}.",
            clock.ago(pr.fetched_at)
        ),
        None if kind == SubjectKind::PullRequest => format!(
            "{text} Its title, description, checks and conversation are missing; the files are \
             all here."
        ),
        None => format!("{text} Whether there is a pull request for this branch is not known."),
    };
    match host {
        HostState::Failed(failure) => Some(HostNote {
            tone: Tone::Waiting,
            text: stored(failure_words(failure, &name, clock)),
            ask: Some("Try again"),
        }),
        HostState::Answered {
            moved: Some(moved), ..
        } => Some(HostNote {
            tone: Tone::Waiting,
            text: format!("{moved}."),
            ask: None,
        }),
        _ if pr.is_some() || kind == SubjectKind::Comparison => None,
        HostState::Answered { .. } => Some(HostNote {
            tone: Tone::Neutral,
            text: "There is no pull request for this branch. Comments stay on this machine until \
                   you hand them to a coding agent or export them."
                .to_string(),
            ask: Some("Check again"),
        }),
        HostState::NotAsked if kind == SubjectKind::PullRequest => Some(HostNote {
            tone: Tone::Waiting,
            text: format!(
                "Only the commits of this pull request are here. Its title, description, checks \
                 and conversation have not been read from {name} yet."
            ),
            ask: Some("Read the pull request"),
        }),
        HostState::NotAsked if facts.is_some_and(|facts| !facts.has_host) => Some(HostNote {
            tone: Tone::Neutral,
            text: "This repository has no remote, so there is no pull request to look for. \
                   Comments stay on this machine until you hand them to a coding agent or export \
                   them."
                .to_string(),
            ask: None,
        }),
        HostState::NotAsked => Some(HostNote {
            tone: Tone::Neutral,
            text: "Whether this branch has a pull request has not been looked up yet. Comments \
                   stay on this machine until you send them."
                .to_string(),
            ask: Some("Look for a pull request"),
        }),
    }
}

/// Why a request failed.
fn failure_words(failure: &SyncFailure, name: &str, clock: &Clock) -> String {
    match failure.kind {
        ProviderErrorKind::Unreachable => {
            format!("{name} could not be reached, so you may be offline.")
        }
        ProviderErrorKind::Unauthenticated | ProviderErrorKind::NotConfigured => format!(
            "You are not signed in to {name}, or the login does not work any more. Run `gh auth \
             login`, or set GITHUB_TOKEN."
        ),
        ProviderErrorKind::RateLimited => match failure.retry_at {
            Some(at) => format!(
                "{name} takes no more requests until {}.",
                clock.time_of_day(at)
            ),
            None => format!("{name} takes no more requests for now."),
        },
        _ => end_with_stop(&failure.message),
    }
}

fn end_with_stop(text: &str) -> String {
    let text = text.trim();
    if text.ends_with(['.', '!', '?']) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

// --- What stands in the way of merging --------------------------------------------------------

/// What stands in the way of merging `pr`, most pressing first within what a reader looks for:
/// its state, conflicts, reviews, checks, threads. What is not known is said to be.
pub fn merge_lines(pr: &PullRequestInfo) -> Vec<StateLine> {
    match pr.state.as_str() {
        "merged" => return vec![line(Tone::Good, "It is merged")],
        "closed" => return vec![line(Tone::Neutral, "It was closed without being merged")],
        _ => {}
    }
    let (facts, discussion) = (pr.facts(), &pr.discussion);
    let base = card_line(&pr.base_ref, MAX_NAME_CHARS);
    let mut lines = Vec::new();
    if pr.state == "draft" {
        lines.push(line(Tone::Waiting, "Still a draft"));
    }
    lines.push(match facts.merge {
        MergeState::Clean => line(Tone::Good, format!("No conflicts with {base}")),
        MergeState::Conflicts => line(Tone::Bad, format!("Conflicts with {base}")),
        MergeState::Unknown => line(
            Tone::Unknown,
            format!("Not known whether it conflicts with {base}"),
        ),
    });

    let said = |state: ReviewState| -> Vec<String> {
        facts
            .verdicts
            .iter()
            .flatten()
            .filter(|v| v.state == state)
            .map(|v| card_line(&v.author, MAX_NAME_CHARS))
            .collect()
    };
    let (against, for_it) = (
        said(ReviewState::ChangesRequested),
        said(ReviewState::Approved),
    );
    match against.as_slice() {
        [] => {}
        [one] => lines.push(line(Tone::Bad, format!("{one} requested changes"))),
        all => lines.push(line(
            Tone::Bad,
            format!("{} reviewers requested changes", all.len()),
        )),
    }
    // Reviews are read oldest first, so a list that was cut can lack the last word.
    let newer_reviews =
        facts.verdicts.is_some() && (discussion.cut.reviews || discussion.unread.reviews);
    match for_it.as_slice() {
        [] if facts.verdicts.is_none() => {
            lines.push(line(Tone::Unknown, "What reviewers said was not read"));
        }
        [] if against.is_empty() && !newer_reviews => {
            lines.push(line(Tone::Waiting, "Nobody has approved it yet"));
        }
        [] => {}
        [one] => lines.push(line(Tone::Good, format!("{one} approved it"))),
        all => lines.push(line(Tone::Good, format!("{} approvals", all.len()))),
    }
    if newer_reviews {
        lines.push(line(
            Tone::Unknown,
            "Not every review was read, so a newer one may say otherwise",
        ));
    }

    let checks = |outcome| {
        let of = |check: &&CiCheck| check_outcome(check) == outcome;
        pr.checks.iter().filter(of).count()
    };
    let (failed, pending) = (checks(CheckOutcome::Failed), checks(CheckOutcome::Pending));
    let stopped =
        |check: &&CiCheck| matches!(check.conclusion.as_deref(), Some("cancelled" | "stale"));
    let stopped = pr.checks.iter().filter(stopped).count();
    if failed > 0 {
        lines.push(line(
            Tone::Bad,
            format!("{} failed", count(failed, "check", "checks")),
        ));
    }
    if pending > 0 {
        lines.push(line(
            Tone::Waiting,
            format!("{} still running", count(pending, "check", "checks")),
        ));
    }
    if stopped > 0 {
        lines.push(line(
            Tone::Waiting,
            format!("{} cancelled", count(stopped, "check", "checks")),
        ));
    }
    match (facts.checks_read, facts.checks_kept_from) {
        (_, Some(_)) => lines.push(line(
            Tone::Unknown,
            "The checks are from an earlier read and may have changed",
        )),
        (ChecksRead::Cut, None) => {
            lines.push(line(Tone::Unknown, "There are more checks than were read"));
        }
        (ChecksRead::Unknown, None) => lines.push(line(
            Tone::Unknown,
            match pr.checks.is_empty() {
                true => "How the checks stand is not known",
                false => "Not known whether these are all the checks",
            },
        )),
        (ChecksRead::All, None) => {
            if failed + pending + stopped == 0 && !pr.checks.is_empty() {
                lines.push(line(Tone::Good, "Every check has passed"));
            }
        }
    }
    lines.extend(threads_line(pr));
    lines
}

/// How the review threads of `pr` stand; `None` when it has none.
pub fn threads_line(pr: &PullRequestInfo) -> Option<StateLine> {
    let (cut, unread) = (&pr.discussion.cut, pr.discussion.unread.threads);
    let more = cut.threads || cut.mcp_threads || cut.review_comments;
    let all = pr.threads.len();
    let open = pr.threads.iter().filter(|t| !t.is_resolved).count();
    if all == 0 {
        return unread.then(|| line(Tone::Unknown, "The threads were not read"));
    }
    let of = |n| {
        let least = if more { "At least " } else { "" };
        format!("{least}{}", count(n, "thread", "threads"))
    };
    Some(if pr.discussion.resolved_unknown {
        let which = if all == 1 {
            "whether it is"
        } else {
            "which are"
        };
        line(
            Tone::Unknown,
            format!("{}, not known {which} resolved", of(all)),
        )
    } else if open > 0 {
        line(Tone::Waiting, format!("{} open", of(open)))
    } else if unread {
        line(
            Tone::Unknown,
            "Every thread was resolved when they were last read",
        )
    } else if more {
        line(
            Tone::Unknown,
            "Every thread that was read is resolved, but there are more",
        )
    } else {
        line(Tone::Good, "Every thread is resolved")
    })
}

/// A text from a host that is shown on one line: a title, a name, a branch.
pub fn host_line(text: &str) -> String {
    card_line(text, MAX_LINE_CHARS)
}

/// A longer text from a host with its lines and their indentation, each made plain as
/// [`host_line`] does and never cut.
pub fn host_lines(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let indent = line.chars().take_while(|c| *c == ' ').count().min(12);
        lines.push(" ".repeat(indent) + &card_line(line, line.chars().count().max(1)));
    }
    lines.join("\n")
}

/// What has to be said of the checks of `pr` besides the list of them; `None` when that is all
/// there is to it.
pub fn checks_note(pr: &PullRequestInfo, clock: &Clock) -> Option<String> {
    let facts = pr.facts();
    let (host, listed) = (pr.host_name(), pr.checks.len());
    match (facts.checks_read, facts.checks_kept_from) {
        (_, Some(from)) => Some(format!(
            "{host} did not say how the checks stand now. What is shown was read {}.",
            clock.ago(from)
        )),
        (ChecksRead::All, None) if listed == 0 => {
            Some("None ran for this pull request.".to_string())
        }
        (ChecksRead::All, None) => None,
        (ChecksRead::Cut, None) => Some(format!(
            "These are the first {listed}. The rest are on {host}."
        )),
        (ChecksRead::Unknown, None) if listed == 0 => {
            Some(format!("{host} did not say how the checks stand."))
        }
        (ChecksRead::Unknown, None) => Some("There may be more of them.".to_string()),
    }
}

/// How one check ended, or that it has not.
pub fn check_outcome(check: &CiCheck) -> CheckOutcome {
    match check.conclusion.as_deref() {
        Some("success") => CheckOutcome::Passed,
        Some("failure" | "timed_out" | "action_required" | "error" | "startup_failure") => {
            CheckOutcome::Failed
        }
        Some(_) => CheckOutcome::Neutral,
        None if check.status == "completed" => CheckOutcome::Neutral,
        None => CheckOutcome::Pending,
    }
}

/// One check as the page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRow {
    pub outcome: CheckOutcome,
    pub name: String,
    /// `2m 14s` when the host says how long it took, else what became of it: `running`,
    /// `skipped`. A failure says so whether or not its length is known.
    pub detail: String,
    /// An `http(s)` address, or none.
    pub url: Option<String>,
}

/// The checks of `pr`: the failed ones, those still running, then the rest as the host lists
/// them.
pub fn check_rows(pr: &PullRequestInfo) -> Vec<CheckRow> {
    let mut rows: Vec<CheckRow> = pr
        .checks
        .iter()
        .map(|check| {
            let outcome = check_outcome(check);
            let took = check.seconds.map(duration_text);
            let detail = match (outcome, took) {
                (CheckOutcome::Failed, Some(took)) => format!("failed after {took}"),
                (CheckOutcome::Failed, None) => "failed".to_string(),
                (CheckOutcome::Pending, _) if check.status == "queued" => "waiting".to_string(),
                (CheckOutcome::Pending, _) => "running".to_string(),
                (CheckOutcome::Passed, took) => took.unwrap_or_else(|| "passed".to_string()),
                (CheckOutcome::Neutral, _) => match check.conclusion.as_deref() {
                    Some("cancelled") => "cancelled",
                    Some("skipped") => "skipped",
                    Some("stale") => "out of date",
                    _ => "no verdict",
                }
                .to_string(),
            };
            CheckRow {
                outcome,
                name: card_line(&check.name, MAX_NAME_CHARS),
                detail,
                url: check.details_url.clone().filter(|url| is_http_url(url)),
            }
        })
        .collect();
    rows.sort_by_key(|row| match row.outcome {
        CheckOutcome::Failed => 0,
        CheckOutcome::Pending => 1,
        CheckOutcome::Passed => 2,
        CheckOutcome::Neutral => 3,
    });
    rows
}

/// `58s`, `2m 14s`, `1h 3m`.
pub fn duration_text(seconds: u32) -> String {
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut text = String::new();
    let _ = match (hours, minutes, rest) {
        (0, 0, s) => write!(text, "{s}s"),
        (0, m, 0) => write!(text, "{m}m"),
        (0, m, s) => write!(text, "{m}m {s}s"),
        (h, 0, _) => write!(text, "{h}h"),
        (h, m, _) => write!(text, "{h}h {m}m"),
    };
    text
}

/// One reviewer and what they said last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerRow {
    pub tone: Tone,
    pub name: String,
    pub said: &'static str,
}

/// The reviewers of `pr`: who requested changes, who approved, who only commented, then who
/// was asked and has said nothing. Its author is not one of them.
pub fn reviewer_rows(pr: &PullRequestInfo) -> Vec<ReviewerRow> {
    let facts = pr.facts();
    let author = facts.author.as_deref();
    let asked_again = |name: &str| facts.requested.iter().any(|r| r == name);
    let mut rows: Vec<ReviewerRow> = facts
        .verdicts
        .iter()
        .flatten()
        .filter(|v| Some(v.author.as_str()) != author)
        .map(|v| {
            let again = asked_again(&v.author);
            let (tone, said) = match (v.state, again) {
                (ReviewState::ChangesRequested, false) => (Tone::Bad, "requested changes"),
                (ReviewState::ChangesRequested, true) => {
                    (Tone::Waiting, "requested changes, asked again")
                }
                (ReviewState::Approved, false) => (Tone::Good, "approved"),
                (ReviewState::Approved, true) => (Tone::Waiting, "approved, asked again"),
                (ReviewState::Commented, false) => (Tone::Neutral, "commented"),
                (ReviewState::Commented, true) => (Tone::Waiting, "commented, asked again"),
                (ReviewState::Dismissed, false) => (Tone::Neutral, "review dismissed"),
                (ReviewState::Dismissed, true) => (Tone::Waiting, "review dismissed, asked again"),
            };
            ReviewerRow {
                tone,
                name: card_line(&v.author, MAX_NAME_CHARS),
                said,
            }
        })
        .collect();
    rows.sort_by_key(|row| match row.said {
        said if said.starts_with("requested changes") => 0,
        said if said.starts_with("approved") => 1,
        _ => 2,
    });
    let spoke = |name: &str| facts.verdicts.iter().flatten().any(|v| v.author == name);
    rows.extend(
        facts
            .requested
            .iter()
            .filter(|name| !spoke(name))
            .map(|name| ReviewerRow {
                tone: Tone::Waiting,
                name: card_line(name, MAX_NAME_CHARS),
                said: "review requested",
            }),
    );
    rows
}

/// Who opened `pr`, as one plain line, when the host said so.
pub fn author_name(pr: &PullRequestInfo) -> Option<String> {
    let author = card_line(pr.facts().author.as_deref()?, MAX_NAME_CHARS);
    (!author.is_empty()).then_some(author)
}

/// `opened 4 days ago, updated 16 hours ago`, as far as it is known.
pub fn times_text(pr: &PullRequestInfo, clock: &Clock) -> Option<String> {
    let facts = pr.facts();
    match (facts.created_at, facts.updated_at) {
        (Some(created), Some(updated)) if clock.ago(created) != clock.ago(updated) => {
            Some(format!(
                "opened {}, updated {}",
                clock.ago(created),
                clock.ago(updated)
            ))
        }
        (Some(created), _) => Some(format!("opened {}", clock.ago(created))),
        (None, Some(updated)) => Some(format!("updated {}", clock.ago(updated))),
        (None, None) => None,
    }
}

/// The state of `pr` as its chip says it.
pub fn state_word(pr: &PullRequestInfo) -> String {
    let mut word = card_line(&pr.state, MAX_NAME_CHARS);
    if let Some(first) = word.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    word
}

/// The line over the references that were only found in commit messages, which stays folded.
pub fn commit_references_text(n: usize) -> String {
    format!("{} in commit messages", count(n, "reference", "references"))
}

/// Where an issue was found, as a sentence.
pub fn issue_origin_text(issue: &IssueRow<'_>) -> String {
    let mut text = if issue.pinned {
        "Pinned by you.".to_string()
    } else {
        let origin = issue.origin.as_str();
        let origin = origin.strip_prefix("from the ").unwrap_or(origin);
        match origin.rsplit_once(", ") {
            Some((first, last)) => format!("Found in the {first} and {last}."),
            None => format!("Found in the {origin}."),
        }
    };
    if issue.url.is_none() {
        text.push_str(" No link is known for it.");
    }
    text
}

/// Why the page shows no issue.
pub fn no_issue_text(external: &ExternalReviewContext) -> &'static str {
    if external.issue_pin == crate::references::IssuePin::Cleared {
        "You chose that this review has no issue."
    } else {
        "No issue is named by the branch, the pull request or a commit that belongs to one."
    }
}

// --- Questions for the assistant ----------------------------------------------------------------

/// A question about the review as a whole that is one press away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// Stable name for element keys.
    pub key: &'static str,
    pub label: String,
    /// What the assistant is asked.
    pub prompt: String,
}

/// The questions the page offers. `news` is whether something has changed since the reviewer
/// was last here.
pub fn questions(kind: SubjectKind, external: &ExternalReviewContext, news: bool) -> Vec<Question> {
    let noun = match kind {
        SubjectKind::PullRequest => "pull request",
        SubjectKind::Branch => "branch",
        SubjectKind::Comparison => "comparison",
    };
    let mut questions = vec![Question {
        key: "summary",
        label: format!("Summarize this {noun}"),
        prompt: format!(
            "Summarize what this {noun} changes, grouped by area, and point out the files that \
             deserve the closest review."
        ),
    }];
    if let Some(issue) = &external.primary_issue {
        questions.push(Question {
            key: "issue",
            label: format!("Check against {}", issue.key),
            prompt: format!(
                "Check this {noun} against the acceptance criteria of {}. Say which criteria the \
                 changes satisfy, which they miss, and what you could not verify.",
                issue.key
            ),
        });
    }
    if news {
        questions.push(Question {
            key: "news",
            label: "What is new since my last pass".to_string(),
            prompt: "Which files have changed since I reviewed them, and what changed in them? \
                     Say what I should look at again, and why."
                .to_string(),
        });
    }
    questions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::TriageBucket;
    use crate::comment_time::sample_clock;
    use crate::providers::{PrFacts, PrReviewThread, ReviewerVerdict};
    use crate::review_scope::ResolvedPart;
    use chrono::Duration;

    fn entry(path: &str, status: DerivedStatus) -> ReviewedFileEntry {
        ReviewedFileEntry {
            stat: FileChangeStat {
                path: path.into(),
                ..FileChangeStat::default()
            },
            base_bucket: TriageBucket::Source,
            effective_bucket: TriageBucket::Source,
            status,
            open_comments: 0,
            addressed_comments: 0,
            has_snapshot: false,
            shown_reviewed: false,
            marked_hunks: 0,
        }
    }

    fn context() -> RepoContext {
        RepoContext {
            workdir: "/work".into(),
            git_dir: "/work/.git".into(),
            git_common_dir: "/work/.git".into(),
            branch_name: "feat/x".into(),
            head_branch: None,
            head_oid: None,
            base_ref: "main".into(),
            base_oid: None,
            merge_base_oid: None,
            on_base_branch: false,
            commits: Vec::new(),
            commits_cut: false,
            part: ResolvedPart::All,
        }
    }

    fn summary(all: usize, reviewed: usize, stale: usize) -> ReviewProgressSummary {
        ReviewProgressSummary {
            total_files: all,
            reviewed_files: reviewed,
            stale_files: stale,
            ..ReviewProgressSummary::default()
        }
    }

    fn pull_request() -> PullRequestInfo {
        PullRequestInfo {
            provider: "github".into(),
            number: 412,
            base_ref: "main".into(),
            state: "open".into(),
            fetched_at: sample_clock().now() - Duration::hours(3),
            ..PullRequestInfo::default()
        }
    }

    fn verdict(author: &str, state: ReviewState) -> ReviewerVerdict {
        ReviewerVerdict {
            author: author.into(),
            state,
            at: sample_clock().now(),
        }
    }

    fn texts(lines: &[StateLine]) -> Vec<(Tone, &str)> {
        lines.iter().map(|l| (l.tone, l.text.as_str())).collect()
    }

    #[test]
    fn an_issue_says_where_it_was_found() {
        let row = |origin: &str, url: Option<&'static str>, pinned: bool| {
            issue_origin_text(&IssueRow {
                key: "PROJ-1",
                url,
                origin: origin.into(),
                primary: pinned,
                pinned,
                in_commits: false,
                details: None,
            })
        };
        let link = Some("https://example.com/PROJ-1");
        assert_eq!(
            row("from the branch name", link, false),
            "Found in the branch name."
        );
        assert_eq!(
            row("branch, PR title, commit message", link, false),
            "Found in the branch, PR title and commit message."
        );
        assert_eq!(
            row("pinned by you", None, true),
            "Pinned by you. No link is known for it."
        );
    }

    #[test]
    fn the_review_goes_on_with_what_changed_then_what_was_started_then_the_next() {
        use DerivedStatus::*;
        let mut entries = vec![
            entry("a.rs", Reviewed),
            entry("b.rs", Unreviewed),
            entry("c.rs", Unreviewed),
            entry("d.rs", Stale),
        ];
        entries[2].marked_hunks = 1;
        let next = |entries: &[ReviewedFileEntry]| {
            next_up(entries).map(|n| (entries[n.at].stat.path.clone(), n.reason))
        };
        assert_eq!(
            next(&entries),
            Some(("d.rs".to_string(), NextReason::Changed))
        );
        entries[3].status = Reviewed;
        assert_eq!(
            next(&entries),
            Some(("c.rs".to_string(), NextReason::Started))
        );
        entries[2].marked_hunks = 0;
        assert_eq!(next(&entries), Some(("b.rs".to_string(), NextReason::Next)));
        // A file that was flagged is one to come back to.
        entries[2].status = Flagged;
        assert_eq!(
            next(&entries),
            Some(("c.rs".to_string(), NextReason::Started))
        );
        // What is marked as far as it is shown is not stopped at again.
        entries[3].status = Stale;
        entries[3].shown_reviewed = true;
        entries[2].status = Reviewed;
        assert_eq!(next(&entries), Some(("b.rs".to_string(), NextReason::Next)));
        entries[1].status = Reviewed;
        assert_eq!(next(&entries), None);
        assert_eq!(next(&[]), None);
    }

    #[test]
    fn the_button_names_the_file() {
        let label = |next, done| continue_label(next, &summary(9, done, 0));
        assert_eq!(
            label(Some(("src/a.rs", NextReason::Next)), 0),
            "Start with a.rs"
        );
        assert_eq!(
            label(Some(("src/a.rs", NextReason::Started)), 0),
            "Continue with a.rs"
        );
        assert_eq!(
            label(Some(("a.rs", NextReason::Next)), 3),
            "Continue with a.rs"
        );
        assert_eq!(label(None, 9), "Look through the changes");
    }

    #[test]
    fn progress_is_said_in_a_sentence() {
        let clock = sample_clock();
        let text = |all, done, stale, pass: Option<LastPass>| {
            let facts = OverviewFacts {
                last_pass: pass,
                ..OverviewFacts::default()
            };
            progress_text(&summary(all, done, stale), &context(), Some(&facts), &clock).text()
        };
        assert_eq!(text(9, 0, 0, None), "None of the 9 files is reviewed yet.");
        assert_eq!(text(9, 1, 0, None), "1 of 9 files is reviewed.");
        assert_eq!(text(1, 0, 0, None), "The only file is not reviewed yet.");
        assert_eq!(text(9, 9, 0, None), "All 9 files are reviewed.");
        assert_eq!(
            text(9, 3, 1, None),
            "3 of 9 files are reviewed. 1 file has changed since you reviewed it."
        );
        assert_eq!(
            text(0, 0, 0, None),
            "There are no changes against main: nothing to review."
        );
        let pass = |landed| {
            Some(LastPass {
                at: clock.now() - Duration::days(2),
                landed,
                landed_capped: false,
            })
        };
        let day = clock.day(clock.now() - Duration::days(2));
        assert_eq!(
            text(9, 3, 1, pass(Some(2))),
            format!(
                "3 of 9 files are reviewed. 2 commits have landed since your last pass on {day}, \
                 and 1 file you had finished has changed."
            )
        );
        assert_eq!(
            text(9, 3, 0, pass(None)),
            format!(
                "3 of 9 files are reviewed. The branch was rewritten since your last pass on \
                 {day}."
            )
        );
        let many = pass(Some(999)).map(|pass| LastPass {
            landed_capped: true,
            ..pass
        });
        assert_eq!(
            text(9, 3, 0, many),
            format!(
                "3 of 9 files are reviewed. At least 999 commits have landed since your last \
                 pass on {day}."
            )
        );
        // Nothing has landed: there is no news.
        assert_eq!(text(9, 9, 0, pass(Some(0))), "All 9 files are reviewed.");

        let on_base = RepoContext {
            branch_name: "main".into(),
            on_base_branch: true,
            ..context()
        };
        let text = progress_text(&summary(0, 0, 0), &on_base, None, &clock).text();
        assert!(text.starts_with("This is main itself"), "{text}");
        let unread = OverviewFacts {
            uncommitted_unknown: true,
            ..OverviewFacts::default()
        };
        let text = progress_text(&summary(0, 0, 0), &on_base, Some(&unread), &clock).text();
        assert_eq!(text, format!("This is main itself. {UNCOMMITTED_UNKNOWN}"));
    }

    #[test]
    fn the_subject_is_one_of_three() {
        let checked_out = DiffTarget::BranchAndWorkingTree;
        let range = |head: &str| DiffTarget::Range {
            base: "main".into(),
            head: head.into(),
            name: None,
            part: Default::default(),
        };
        let pr = pull_request();
        let of = SubjectKind::of;
        assert_eq!(of(&checked_out, None), SubjectKind::Branch);
        assert_eq!(of(&checked_out, Some(&pr)), SubjectKind::PullRequest);
        assert_eq!(of(&range("feat/x"), None), SubjectKind::Comparison);
        // Opened by its number: it is a pull request before the host was asked about it.
        assert_eq!(
            of(&range("refs/glintdiff/pr/origin/412/head"), None),
            SubjectKind::PullRequest
        );
    }

    #[test]
    fn what_the_host_did_not_say_is_said() {
        let clock = sample_clock();
        let pr = pull_request();
        let failed = |kind, retry_at| {
            HostState::Failed(SyncFailure {
                issue: None,
                kind,
                retry_at,
                message: "the server said no".into(),
            })
        };
        let note = |kind, pr, host: &HostState, has_host| {
            let facts = OverviewFacts {
                has_host,
                ..OverviewFacts::default()
            };
            host_note(kind, pr, host, Some(&facts), &clock)
        };
        let (pull, branch) = (SubjectKind::PullRequest, SubjectKind::Branch);

        // Offline, signed out and rate-limited each say so, and that what is stored is shown.
        let offline = note(
            pull,
            Some(&pr),
            &failed(ProviderErrorKind::Unreachable, None),
            true,
        )
        .unwrap();
        assert_eq!(
            offline.text,
            "GitHub could not be reached, so you may be offline. What is shown was read 3 hours ago."
        );
        assert_eq!(offline.ask, Some("Try again"));
        let signed_out = failed(ProviderErrorKind::Unauthenticated, None);
        let signed_out = note(pull, Some(&pr), &signed_out, true).unwrap();
        assert!(signed_out.text.contains("You are not signed in to GitHub"));
        assert!(signed_out.text.contains("gh auth login"));
        let until = clock.now() + Duration::minutes(20);
        let limited = failed(ProviderErrorKind::RateLimited, Some(until));
        let limited = note(pull, Some(&pr), &limited, true).unwrap();
        assert!(
            limited.text.starts_with(&format!(
                "GitHub takes no more requests until {}.",
                clock.time_of_day(until)
            )),
            "{}",
            limited.text
        );
        // Without anything stored, the page says what is missing.
        let nothing = note(pull, None, &failed(ProviderErrorKind::Other, None), true).unwrap();
        assert_eq!(
            nothing.text,
            "the server said no. Its title, description, checks and conversation are missing; \
             the files are all here."
        );

        // A pull request that was never read offers to read it, a branch to look for one.
        let unread = note(pull, None, &HostState::NotAsked, true).unwrap();
        assert_eq!(unread.ask, Some("Read the pull request"));
        let unknown = note(branch, None, &HostState::NotAsked, true).unwrap();
        assert!(unknown.text.contains("not been looked up yet"));
        assert_eq!(unknown.ask, Some("Look for a pull request"));
        let answered = |moved: Option<&str>| HostState::Answered {
            at: clock.now(),
            moved: moved.map(str::to_string),
        };
        let none = note(branch, None, &answered(None), true).unwrap();
        assert!(none.text.starts_with("There is no pull request"));
        let nowhere = note(branch, None, &HostState::NotAsked, false).unwrap();
        assert_eq!(nowhere.ask, None);

        // With the pull request here and nothing wrong there is nothing to say.
        assert_eq!(note(pull, Some(&pr), &HostState::NotAsked, true), None);
        assert_eq!(note(pull, Some(&pr), &answered(None), true), None);
        let moved = note(pull, Some(&pr), &answered(Some("It has new commits")), true).unwrap();
        assert_eq!(moved.text, "It has new commits.");
        let comparison = SubjectKind::Comparison;
        assert_eq!(note(comparison, None, &HostState::NotAsked, true), None);
    }

    #[test]
    fn what_stands_in_the_way_is_listed_and_what_is_not_known_too() {
        let mut pr = pull_request();
        assert_eq!(
            texts(&merge_lines(&pr)),
            [
                (Tone::Unknown, "Not known whether it conflicts with main"),
                (Tone::Unknown, "What reviewers said was not read"),
                (Tone::Unknown, "How the checks stand is not known"),
            ]
        );
        let check = |conclusion: Option<&str>| CiCheck {
            status: if conclusion.is_some() {
                "completed"
            } else {
                "in_progress"
            }
            .into(),
            conclusion: conclusion.map(str::to_string),
            ..CiCheck::default()
        };
        pr.discussion.facts = PrFacts {
            merge: MergeState::Conflicts,
            verdicts: Some(vec![
                verdict("priya", ReviewState::ChangesRequested),
                verdict("jon", ReviewState::Approved),
            ]),
            checks_read: ChecksRead::All,
            ..PrFacts::default()
        };
        pr.checks = vec![check(Some("success")), check(Some("failure")), check(None)];
        pr.threads = vec![PrReviewThread::default(), PrReviewThread::default()];
        assert_eq!(
            texts(&merge_lines(&pr)),
            [
                (Tone::Bad, "Conflicts with main"),
                (Tone::Bad, "priya requested changes"),
                (Tone::Good, "jon approved it"),
                (Tone::Bad, "1 check failed"),
                (Tone::Waiting, "1 check still running"),
                (Tone::Waiting, "2 threads open"),
            ]
        );
        pr.checks = vec![check(Some("success")), check(Some("cancelled"))];
        assert!(texts(&merge_lines(&pr)).contains(&(Tone::Waiting, "1 check cancelled")));
        pr.discussion.facts.merge = MergeState::Clean;
        pr.discussion.facts.verdicts = Some(Vec::new());
        pr.checks.truncate(1);
        pr.threads.truncate(1);
        pr.threads[0].is_resolved = true;
        pr.state = "draft".into();
        assert_eq!(
            texts(&merge_lines(&pr)),
            [
                (Tone::Waiting, "Still a draft"),
                (Tone::Good, "No conflicts with main"),
                (Tone::Waiting, "Nobody has approved it yet"),
                (Tone::Good, "Every check has passed"),
                (Tone::Good, "Every thread is resolved"),
            ]
        );
        pr.state = "merged".into();
        assert_eq!(texts(&merge_lines(&pr)), [(Tone::Good, "It is merged")]);
    }

    #[test]
    fn what_was_not_read_whole_is_never_said_to_be_fine() {
        let clock = sample_clock();
        let mut pr = pull_request();
        pr.provider = "github".into();
        pr.checks = vec![CiCheck {
            status: "completed".into(),
            conclusion: Some("success".into()),
            ..CiCheck::default()
        }];
        pr.threads = vec![PrReviewThread {
            is_resolved: true,
            ..PrReviewThread::default()
        }];
        pr.discussion.facts.verdicts = Some(Vec::new());
        pr.discussion.facts.checks_read = ChecksRead::All;
        let fine = [
            "Every check has passed",
            "Every thread is resolved",
            "Nobody has approved it yet",
        ];
        let says = |pr: &PullRequestInfo| -> Vec<String> {
            merge_lines(pr).into_iter().map(|line| line.text).collect()
        };
        assert!(fine.iter().all(|line| says(&pr).iter().any(|l| l == line)));
        assert_eq!(checks_note(&pr, &clock), None);

        let not = |change: &dyn Fn(&mut PullRequestInfo), gone: &str, instead: &str| {
            let mut pr = pr.clone();
            change(&mut pr);
            let lines = says(&pr);
            assert!(!lines.iter().any(|line| line == gone), "{gone}: {lines:?}");
            assert!(lines.iter().any(|line| line == instead), "{lines:?}");
            pr
        };
        let read = |read| move |pr: &mut PullRequestInfo| pr.discussion.facts.checks_read = read;
        let cut = not(
            &read(ChecksRead::Cut),
            fine[0],
            "There are more checks than were read",
        );
        let note = checks_note(&cut, &clock).unwrap();
        assert_eq!(note, "These are the first 1. The rest are on GitHub.");
        not(
            &read(ChecksRead::Unknown),
            fine[0],
            "Not known whether these are all the checks",
        );
        let kept = not(
            &|pr| pr.discussion.facts.checks_kept_from = Some(clock.now() - Duration::hours(3)),
            fine[0],
            "The checks are from an earlier read and may have changed",
        );
        assert_eq!(
            checks_note(&kept, &clock).unwrap(),
            "GitHub did not say how the checks stand now. What is shown was read 3 hours ago."
        );

        let more = "Every thread that was read is resolved, but there are more";
        not(&|pr| pr.discussion.cut.threads = true, fine[1], more);
        not(&|pr| pr.discussion.cut.mcp_threads = true, fine[1], more);
        not(
            &|pr| pr.discussion.cut.review_comments = true,
            fine[1],
            more,
        );
        not(
            &|pr| pr.discussion.unread.threads = true,
            fine[1],
            "Every thread was resolved when they were last read",
        );
        let rest = not(
            &|pr| {
                pr.discussion.resolved_unknown = true;
                pr.threads[0].is_resolved = false;
            },
            "1 thread open",
            "1 thread, not known whether it is resolved",
        );
        assert!(rest.discussion.notes()[0].contains("only to a sync with a login"));

        let newer = "Not every review was read, so a newer one may say otherwise";
        not(&|pr| pr.discussion.cut.reviews = true, fine[2], newer);
        not(&|pr| pr.discussion.unread.reviews = true, fine[2], newer);

        // None is said to have run only when that was read.
        pr.checks.clear();
        let none = checks_note(&pr, &clock);
        assert_eq!(none.as_deref(), Some("None ran for this pull request."));
        pr.discussion.facts.checks_read = ChecksRead::Unknown;
        assert_eq!(
            checks_note(&pr, &clock).as_deref(),
            Some("GitHub did not say how the checks stand.")
        );
    }

    #[test]
    fn a_check_says_how_long_it_took_only_when_that_is_known() {
        let mut pr = pull_request();
        let check = |name: &str, status: &str, conclusion: Option<&str>, seconds| CiCheck {
            name: name.into(),
            status: status.into(),
            conclusion: conclusion.map(str::to_string),
            details_url: Some(format!("https://ci.example/{name}")),
            seconds,
        };
        pr.checks = vec![
            check("docs", "completed", Some("success"), None),
            check("test", "completed", Some("success"), Some(134)),
            check("load", "in_progress", None, None),
            check("deploy", "completed", Some("skipped"), None),
            check("lint", "completed", Some("failure"), Some(58)),
        ];
        pr.checks[0].details_url = Some("javascript:alert(1)".into());
        let rows = check_rows(&pr);
        let listed: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.detail.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("lint", "failed after 58s"),
                ("load", "running"),
                ("docs", "passed"),
                ("test", "2m 14s"),
                ("deploy", "skipped"),
            ]
        );
        assert_eq!(rows[2].url, None, "only web addresses are links");
        assert_eq!(rows[0].url.as_deref(), Some("https://ci.example/lint"));
        assert_eq!(duration_text(3780), "1h 3m");
        assert_eq!(duration_text(120), "2m");
    }

    #[test]
    fn reviewers_are_listed_with_what_they_said_last() {
        let mut pr = pull_request();
        pr.discussion.facts = PrFacts {
            author: Some("maria".into()),
            requested: vec!["sam".into(), "jon".into()],
            verdicts: Some(vec![
                verdict("maria", ReviewState::Commented),
                verdict("jon", ReviewState::Approved),
                verdict("lee", ReviewState::Commented),
                verdict("priya\u{202e}", ReviewState::ChangesRequested),
            ]),
            ..PrFacts::default()
        };
        let rows = reviewer_rows(&pr);
        let listed: Vec<(&str, &str)> = rows.iter().map(|r| (r.name.as_str(), r.said)).collect();
        assert_eq!(
            listed,
            [
                ("priya", "requested changes"),
                ("jon", "approved, asked again"),
                ("lee", "commented"),
                ("sam", "review requested"),
            ]
        );
    }

    #[test]
    fn the_questions_are_about_what_there_is() {
        let mut external = ExternalReviewContext::default();
        let labels = |kind, external: &ExternalReviewContext, news| -> Vec<String> {
            let asked = questions(kind, external, news).into_iter();
            asked.map(|question| question.label).collect()
        };
        assert_eq!(
            labels(SubjectKind::Branch, &external, false),
            ["Summarize this branch"]
        );
        external.primary_issue = Some(crate::references::PrimaryIssue {
            key: "PROJ-1234".into(),
            url: None,
            pinned: false,
            sources: Vec::new(),
        });
        assert_eq!(
            labels(SubjectKind::PullRequest, &external, true),
            [
                "Summarize this pull request",
                "Check against PROJ-1234",
                "What is new since my last pass"
            ]
        );
    }

    #[test]
    fn a_comparison_takes_another_base_and_stays_the_same_review() {
        let target = DiffTarget::Range {
            base: "main".into(),
            head: "feat/x".into(),
            name: Some("feat/x (worktree wt)".into()),
            part: Default::default(),
        };
        let BaseChange::Review(changed) = compare_with(&target, "origin/main") else {
            panic!("a comparison names its base itself");
        };
        assert!(changed.same_review(&target));
        assert_ne!(changed, target);
        assert_eq!(
            compare_with(&DiffTarget::UncommittedOnly, "origin/main"),
            BaseChange::Remember("origin/main".into())
        );
    }
}
