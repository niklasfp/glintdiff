//! The details of one listed pull request, read from its host alone: no clone, no fetch, no
//! checkout. Both apps show them next to the queue's rows.
//!
//! - [`PullRequestDetail`] is what one request to the host adds to a [`QueueRow`]: the
//!   description, the head branch, the state, the issues it closes, the latest review of each
//!   reviewer and the checks of its head commit.
//! - [`DetailCache`] keeps them in memory, per pull request, with the request on its way and a
//!   failure (kept until a retry is due, so a row that failed is not asked about at every
//!   selection), and says when a row must be asked about again: its `updated_at` moved past
//!   the one the details were read at.
//! - [`DetailFetch`] asks on a thread of its own, one pull request at a time, always the one
//!   selected last: moving between rows never queues up requests.
//! - [`DetailView`] is what both apps draw, prepared once when the details arrive, never in a
//!   frame: the description through [`Description::prepare`], the linked issues through the
//!   [`LinkResolver`] of the pull request's repository, and the words of each line.
//!
//! The fetcher and the cache are the one seam for a shared issue and pull request detail
//! fetcher: they hold no frontend type, and the view is built from a [`PullRequestDetail`]
//! whatever filled it.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::provider::ReviewQueueProvider;
use super::run::ProviderSlots;
use super::text;
use super::{Known, QueueItemKey, QueueRow, ReviewDecision, Reviewer};
use crate::description::Description;
use crate::issues::{IssueLink, IssueState, TrackerDescriptor, TrackerKind};
use crate::providers::ReviewState;
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::providers::github::GitHubRepoRef;
use crate::references::{LinkResolver, collect_references};
use crate::worker::WorkerNotify;

/// Pull requests whose details are kept in memory; the oldest asked about goes first.
pub const DETAIL_CACHE_CAP: usize = 64;

/// How long a failure is kept before the row may be asked about again, unless the host named
/// a later time.
pub const DETAIL_RETRY_AFTER: Duration = Duration::seconds(60);

/// Checks of the head commit listed in the details at most.
pub const MAX_DETAIL_CHECKS: usize = 30;

/// Issues a pull request closes, listed at most.
pub const MAX_CLOSING_ISSUES: usize = 10;

/// How one check of the head commit ended, or that it has not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckOutcome {
    Passed,
    Failed,
    Pending,
    /// Skipped, neutral or cancelled: neither a pass nor a failure.
    Neutral,
}

/// One check of the head commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckLine {
    pub name: String,
    pub outcome: CheckOutcome,
}

/// The latest review one reviewer left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestReview {
    pub login: String,
    pub state: ReviewState,
}

/// What one request to the host adds to a listed pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestDetail {
    pub key: QueueItemKey,
    pub state: IssueState,
    pub head_ref: String,
    pub base_ref: String,
    /// The description as the host has it: untrusted Markdown, prepared before it is shown.
    pub body: String,
    /// The issues the pull request closes when it is merged, as the host links them.
    pub closing_issues: Vec<IssueLink>,
    pub reviews: Vec<LatestReview>,
    /// The checks of the head commit, at most [`MAX_DETAIL_CHECKS`]; `Unknown` when the host
    /// did not say.
    pub checks: Known<Vec<CheckLine>>,
    /// How many checks there are in all, more than `checks` holds when it was cut.
    pub checks_total: u32,
    /// The pull request's `updated_at` when it was read: a row updated later is read again.
    pub updated_at: DateTime<Utc>,
    pub fetched_at: DateTime<Utc>,
}

/// Where the details of one pull request stand.
#[derive(Clone, Debug, PartialEq)]
pub enum DetailEntry {
    /// Asked for, not answered yet.
    Loading,
    Loaded(Arc<PullRequestDetail>),
    /// The host refused or could not be reached. Not asked again before `retry_at`.
    Failed {
        error: ProviderError,
        retry_at: DateTime<Utc>,
    },
}

/// The details read so far, per pull request, in memory only.
#[derive(Debug, Default)]
pub struct DetailCache {
    entries: HashMap<QueueItemKey, DetailEntry>,
    /// Keys in the order they were last asked about, oldest first.
    order: VecDeque<QueueItemKey>,
}

impl DetailCache {
    pub fn get(&self, key: &QueueItemKey) -> Option<&DetailEntry> {
        self.entries.get(key)
    }

    /// The details of `key`, when they were read.
    pub fn detail(&self, key: &QueueItemKey) -> Option<&Arc<PullRequestDetail>> {
        match self.entries.get(key) {
            Some(DetailEntry::Loaded(detail)) => Some(detail),
            _ => None,
        }
    }

    /// Whether `row` must be asked about at `now`: nothing is kept for it, what is kept was
    /// read before the row last changed, or a failure is due for a retry. Never while a
    /// request is on its way.
    pub fn wants(&self, row: &QueueRow, now: DateTime<Utc>) -> bool {
        match self.entries.get(&row.item.key) {
            None => true,
            Some(DetailEntry::Loading) => false,
            Some(DetailEntry::Loaded(detail)) => row.item.updated_at > detail.updated_at,
            Some(DetailEntry::Failed { retry_at, .. }) => now >= *retry_at,
        }
    }

    /// Notes that `key` was asked about. A kept answer stays shown while the new one is on
    /// its way, so moving back to a row never blanks it.
    pub fn mark_loading(&mut self, key: &QueueItemKey) {
        self.touch(key);
        if !matches!(self.entries.get(key), Some(DetailEntry::Loaded(_))) {
            self.entries.insert(key.clone(), DetailEntry::Loading);
        }
    }

    /// Takes an answer in. A failure keeps details read before, which are still worth showing,
    /// and is kept until the host's own retry time or [`DETAIL_RETRY_AFTER`].
    pub fn apply(
        &mut self,
        key: &QueueItemKey,
        result: Result<PullRequestDetail, ProviderError>,
        now: DateTime<Utc>,
    ) {
        self.touch(key);
        match result {
            Ok(detail) => {
                self.entries
                    .insert(key.clone(), DetailEntry::Loaded(Arc::new(detail)));
            }
            Err(error) => {
                if matches!(self.entries.get(key), Some(DetailEntry::Loaded(_))) {
                    return;
                }
                let retry_at = error
                    .retry_at
                    .filter(|at| *at > now)
                    .unwrap_or(now + DETAIL_RETRY_AFTER);
                self.entries
                    .insert(key.clone(), DetailEntry::Failed { error, retry_at });
            }
        }
    }

    /// Forgets a request that will not be answered (its fetch was dropped).
    pub fn cancel_loading(&mut self) {
        self.entries
            .retain(|_, entry| !matches!(entry, DetailEntry::Loading));
    }

    fn touch(&mut self, key: &QueueItemKey) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.clone());
        while self.order.len() > DETAIL_CACHE_CAP {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
    }
}

/// One pull request to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailRequest {
    pub key: QueueItemKey,
    /// The host's opaque id of the pull request.
    pub node_id: String,
}

/// The answer to one [`DetailRequest`].
#[derive(Clone, Debug, PartialEq)]
pub struct DetailAnswer {
    pub key: QueueItemKey,
    pub result: Result<PullRequestDetail, ProviderError>,
}

/// Reads details on a thread of its own (`glintdiff-pr-detail`). The providers are built on
/// that thread, since building one can run `gh`. Requests that arrive while one is read
/// replace each other: the next one read is the one asked for last. Dropping it stops the
/// thread once the request it is reading returns.
pub struct DetailFetch {
    requests: mpsc::Sender<DetailRequest>,
    answers: mpsc::Receiver<DetailAnswer>,
    stop: Arc<AtomicBool>,
}

impl DetailFetch {
    pub fn start(
        providers: impl FnOnce() -> ProviderSlots + Send + 'static,
        notify: Option<WorkerNotify>,
    ) -> Self {
        let (requests, inbox) = mpsc::channel::<DetailRequest>();
        let (outbox, answers) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let notify = Arc::new(Mutex::new(notify));
        let _ = thread::Builder::new()
            .name("glintdiff-pr-detail".to_string())
            .spawn(move || {
                let mut slots: Option<ProviderSlots> = None;
                let mut providers = Some(providers);
                while let Ok(first) = inbox.recv() {
                    // The latest request wins over every one that waited behind it.
                    let request = inbox.try_iter().last().unwrap_or(first);
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    let slots = slots.get_or_insert_with(|| {
                        providers.take().map(|make| make()).unwrap_or_default()
                    });
                    let result = fetch_from(slots, &request);
                    if stopped.load(Ordering::Relaxed)
                        || outbox
                            .send(DetailAnswer {
                                key: request.key,
                                result,
                            })
                            .is_err()
                    {
                        break;
                    }
                    if let Ok(notify) = notify.lock()
                        && let Some(notify) = notify.as_ref()
                    {
                        notify();
                    }
                }
            });
        Self {
            requests,
            answers,
            stop,
        }
    }

    /// Asks for `request`; it replaces any request not yet started.
    pub fn request(&self, request: DetailRequest) {
        let _ = self.requests.send(request);
    }

    /// The answers that arrived since the last call. Never waits.
    pub fn poll(&self) -> Vec<DetailAnswer> {
        self.answers.try_iter().collect()
    }
}

impl Drop for DetailFetch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Reads `request` from the provider of its host.
fn fetch_from(
    slots: &ProviderSlots,
    request: &DetailRequest,
) -> Result<PullRequestDetail, ProviderError> {
    let host = &request.key.host;
    let Some((_, slot)) = slots.iter().find(|(h, _)| h.eq_ignore_ascii_case(host)) else {
        return Err(ProviderError {
            provider: "review-queue".to_string(),
            host: Some(host.clone()),
            kind: ProviderErrorKind::NotConfigured,
            retry_at: None,
            message: format!(
                "No account is set up for {host}, so the details of this pull request cannot \
                 be read."
            ),
        });
    };
    let provider: &dyn ReviewQueueProvider = match slot {
        Ok(provider) => provider.as_ref(),
        Err(error) => return Err(provider_error(error, host)),
    };
    provider
        .detail(&request.key, &request.node_id)
        .map_err(|error| provider_error(&error, host))
}

fn provider_error(error: &crate::error::CoreError, host: &str) -> ProviderError {
    error
        .provider_error()
        .cloned()
        .unwrap_or_else(|| ProviderError {
            provider: "review-queue".to_string(),
            host: Some(host.to_string()),
            kind: ProviderErrorKind::Other,
            retry_at: None,
            message: error.to_string(),
        })
}

/// Where the details shown stand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailStatus {
    /// Read; nothing more is on its way.
    Loaded,
    /// On their way; what the row knows is shown meanwhile.
    Loading,
    /// They could not be read: the sentence says why, and what the row knows is shown.
    Unavailable(String),
}

/// One issue the pull request links to, whatever tracker holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedIssue {
    pub display_key: String,
    pub url: Option<String>,
    pub title: Option<String>,
    pub state: Option<IssueState>,
    /// The tracker's short tag, `GH`, `JIRA`.
    pub badge: String,
    /// "closes", or where the reference was found ("PR title, branch name").
    pub origin: String,
}

/// A reviewer and what they did or were asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerLine {
    pub name: String,
    /// "approved", "changes requested", "commented", "requested", "requested · code owner".
    pub status: String,
}

/// The details of one pull request as both apps show them, prepared once.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailView {
    pub key: QueueItemKey,
    pub url: String,
    pub title: String,
    /// `acme/app #412`.
    pub label: String,
    pub state: IssueState,
    pub author: String,
    /// `main ← feature/x`, or just the base while the head is not known.
    pub branches: String,
    pub labels: Vec<String>,
    /// `Approved`, `Changes requested`, `Review required`, or none.
    pub decision: Option<&'static str>,
    pub reviewers: Vec<ReviewerLine>,
    /// Why the viewer is on it: `you · code owner`.
    pub why: String,
    pub updated_at: DateTime<Utc>,
    /// `+182 −40 · 6 files`.
    pub size: String,
    /// `checks passing`, `2 of 9 checks failing`, …
    pub checks: String,
    pub check_lines: Vec<CheckLine>,
    pub threads: String,
    /// What the local clone knows, when there is one.
    pub local: Option<String>,
    pub description: Description,
    pub linked_issues: Vec<LinkedIssue>,
    pub status: DetailStatus,
    /// When the details were read, if they were.
    pub fetched_at: Option<DateTime<Utc>>,
}

impl DetailView {
    /// The view of `row` with what `entry` holds; `viewer` is the account's login.
    pub fn build(row: &QueueRow, entry: Option<&DetailEntry>, viewer: &str) -> Self {
        let item = &row.item;
        let (detail, status) = match entry {
            Some(DetailEntry::Loaded(detail)) => (Some(detail.as_ref()), DetailStatus::Loaded),
            Some(DetailEntry::Failed { error, .. }) => {
                (None, DetailStatus::Unavailable(error.message.clone()))
            }
            Some(DetailEntry::Loading) | None => (None, DetailStatus::Loading),
        };
        let state = detail.map_or_else(
            || crate::issues::state::github_pull_state("open", item.is_draft, false),
            |d| d.state.clone(),
        );
        let branches = match detail {
            Some(d) if !d.head_ref.is_empty() => format!("{} ← {}", d.base_ref, d.head_ref),
            _ => item.base_ref.clone(),
        };
        let resolver = repository_resolver(&item.key);
        let description = detail.map_or(Description::Empty, |d| {
            Description::prepare(&d.body, &resolver)
        });
        let linked_issues = linked_issues(row, detail, &resolver);
        let (checks, check_lines) = match detail {
            Some(d) => (
                checks_text(&d.checks, d.checks_total),
                match &d.checks {
                    Known::Known(lines) => lines.clone(),
                    Known::Unknown => Vec::new(),
                },
            ),
            None => (ci_text(&item.ci), Vec::new()),
        };
        Self {
            key: item.key.clone(),
            url: item.url.clone(),
            title: text::one_line(&item.title),
            label: item.key.label(),
            state,
            author: item.author.login.clone(),
            branches,
            labels: item.labels.clone(),
            decision: item.review_decision.map(|d| match d {
                ReviewDecision::Approved => "Approved",
                ReviewDecision::ChangesRequested => "Changes requested",
                ReviewDecision::ReviewRequired => "Review required",
            }),
            reviewers: reviewer_lines(row, detail),
            why: text::why_text(item, viewer),
            updated_at: item.updated_at,
            size: text::size_text(item.size.as_ref()),
            checks,
            check_lines,
            threads: text::threads_text(&item.threads),
            local: text::local_line(row),
            description,
            linked_issues,
            status,
            fetched_at: detail.map(|d| d.fetched_at),
        }
    }

    /// The sentence the pane says under its header while the details are not shown: `None`
    /// once they are.
    pub fn status_sentence(&self) -> Option<String> {
        match &self.status {
            DetailStatus::Loaded => None,
            DetailStatus::Loading => Some("Reading the pull request from the host…".to_string()),
            DetailStatus::Unavailable(why) => {
                Some(format!("{why} What the queue already knows is shown."))
            }
        }
    }
}

/// The resolver of the pull request's own repository: `#123` links to it. No autolink
/// patterns: they belong to a clone's review database, and none is read here.
fn repository_resolver(key: &QueueItemKey) -> LinkResolver {
    let (owner, repo) = key
        .repo_path
        .split_once('/')
        .unwrap_or((&key.repo_path, ""));
    let github = (!owner.is_empty() && !repo.is_empty()).then(|| GitHubRepoRef {
        host: key.host.clone(),
        owner: owner.to_string(),
        repo: repo.to_string(),
    });
    LinkResolver::new(Vec::new(), github)
}

/// The issues the pull request closes, then the other references of its title, description
/// and branch, each once.
fn linked_issues(
    row: &QueueRow,
    detail: Option<&PullRequestDetail>,
    resolver: &LinkResolver,
) -> Vec<LinkedIssue> {
    let host = &row.item.key.host;
    let badge = TrackerDescriptor::new(TrackerKind::GitHub, host, "github").badge;
    let mut out: Vec<LinkedIssue> = Vec::new();
    if let Some(detail) = detail {
        for issue in &detail.closing_issues {
            out.push(LinkedIssue {
                display_key: issue.display_key.clone(),
                url: (!issue.url.is_empty()).then(|| issue.url.clone()),
                title: (!issue.title.is_empty()).then(|| issue.title.clone()),
                state: issue.state.clone(),
                badge: badge.clone(),
                origin: "closes".to_string(),
            });
        }
    }
    let references = collect_references(
        resolver,
        detail.map_or("", |d| d.head_ref.as_str()),
        Some(&row.item.title),
        detail.map(|d| d.body.as_str()),
        &[],
        Some(row.item.key.number),
    );
    for reference in references {
        if out
            .iter()
            .any(|known| known.display_key.eq_ignore_ascii_case(&reference.key))
        {
            continue;
        }
        let badge = if reference.key.contains('#') {
            badge.clone()
        } else {
            TrackerDescriptor::new(TrackerKind::Unknown, "", "").badge
        };
        out.push(LinkedIssue {
            origin: reference.sources_label(),
            display_key: reference.key,
            url: reference.url,
            title: None,
            state: None,
            badge,
        });
    }
    out
}

fn reviewer_lines(row: &QueueRow, detail: Option<&PullRequestDetail>) -> Vec<ReviewerLine> {
    let mut out: Vec<ReviewerLine> = Vec::new();
    if let Some(detail) = detail {
        for review in &detail.reviews {
            let status = match review.state {
                ReviewState::Approved => "approved",
                ReviewState::ChangesRequested => "changes requested",
                ReviewState::Commented => "commented",
                ReviewState::Dismissed => "dismissed",
            };
            out.push(ReviewerLine {
                name: review.login.clone(),
                status: status.to_string(),
            });
        }
    }
    for request in &row.item.requested {
        let name = match &request.who {
            Reviewer::User(login) => login.clone(),
            Reviewer::Team(team) => format!("team: {team}"),
        };
        if out.iter().any(|line| line.name == name) {
            continue;
        }
        let status = if request.code_owner {
            "requested · code owner"
        } else {
            "requested"
        };
        out.push(ReviewerLine {
            name,
            status: status.to_string(),
        });
    }
    out
}

/// The CI rollup of a row, as words.
fn ci_text(ci: &Known<super::CiRollup>) -> String {
    use super::CiRollup;
    match ci {
        Known::Unknown => "checks not known yet".to_string(),
        Known::Known(CiRollup::Passing) => "checks passing".to_string(),
        Known::Known(CiRollup::Failing) => "checks failing".to_string(),
        Known::Known(CiRollup::Pending) => "checks running".to_string(),
        Known::Known(CiRollup::None) => "no checks".to_string(),
    }
}

/// The checks of the details, as words: `9 checks passing`, `2 of 9 checks failing`.
fn checks_text(checks: &Known<Vec<CheckLine>>, total: u32) -> String {
    let Known::Known(lines) = checks else {
        return "checks not known".to_string();
    };
    if total == 0 {
        return "no checks".to_string();
    }
    let count = |outcome| lines.iter().filter(|l| l.outcome == outcome).count();
    let failed = count(CheckOutcome::Failed);
    let pending = count(CheckOutcome::Pending);
    let word = if total == 1 { "check" } else { "checks" };
    if failed > 0 {
        format!("{failed} of {total} {word} failing")
    } else if pending > 0 {
        format!("{pending} of {total} {word} running")
    } else {
        format!("{total} {word} passing")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration as StdDuration, Instant};

    use chrono::TimeZone;

    use super::*;
    use crate::error::{CoreError, Result};
    use crate::review_queue::provider::{QueueEnrichment, QueueListing, QueueSearch};
    use crate::review_queue::run::tests::item;
    use crate::review_queue::{CiRollup, RequestedReviewer};

    fn row(number: u64) -> QueueRow {
        QueueRow {
            item: item("github.com", "acme/app", number),
            local: Known::Unknown,
        }
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap()
    }

    fn detail_of(row: &QueueRow) -> PullRequestDetail {
        PullRequestDetail {
            key: row.item.key.clone(),
            state: crate::issues::state::github_pull_state("open", false, false),
            head_ref: "feature/PROJ-1234-login".to_string(),
            base_ref: "main".to_string(),
            body: "Fixes the login.\n\nSee #38 and <b>bold</b>.".to_string(),
            closing_issues: vec![IssueLink {
                display_key: "#38".to_string(),
                url: "https://github.com/acme/app/issues/38".to_string(),
                title: "Login fails".to_string(),
                state: Some(crate::issues::state::github_issue_state("open", None)),
            }],
            reviews: vec![LatestReview {
                login: "maria".to_string(),
                state: ReviewState::Approved,
            }],
            checks: Known::Known(vec![
                CheckLine {
                    name: "build".to_string(),
                    outcome: CheckOutcome::Passed,
                },
                CheckLine {
                    name: "test".to_string(),
                    outcome: CheckOutcome::Failed,
                },
            ]),
            checks_total: 2,
            updated_at: row.item.updated_at,
            fetched_at: now(),
        }
    }

    fn error(kind: ProviderErrorKind, retry_at: Option<DateTime<Utc>>) -> ProviderError {
        ProviderError {
            provider: "github".to_string(),
            host: Some("github.com".to_string()),
            kind,
            retry_at,
            message: "GitHub could not be reached.".to_string(),
        }
    }

    #[test]
    fn a_row_is_asked_about_once_until_it_changes() {
        let mut cache = DetailCache::default();
        let mut r = row(1);
        assert!(cache.wants(&r, now()));
        cache.mark_loading(&r.item.key);
        assert!(
            !cache.wants(&r, now()),
            "never while a request is on its way"
        );
        cache.apply(&r.item.key, Ok(detail_of(&r)), now());
        assert!(!cache.wants(&r, now()));
        assert!(cache.detail(&r.item.key).is_some());
        r.item.updated_at += Duration::minutes(5);
        assert!(cache.wants(&r, now()), "updated after it was read");
    }

    #[test]
    fn a_new_request_keeps_the_details_shown() {
        let mut cache = DetailCache::default();
        let r = row(1);
        cache.apply(&r.item.key, Ok(detail_of(&r)), now());
        cache.mark_loading(&r.item.key);
        assert!(matches!(
            cache.get(&r.item.key),
            Some(DetailEntry::Loaded(_))
        ));
        cache.apply(
            &r.item.key,
            Err(error(ProviderErrorKind::Unreachable, None)),
            now(),
        );
        assert!(
            cache.detail(&r.item.key).is_some(),
            "a failure keeps what was read"
        );
    }

    #[test]
    fn a_failure_is_retried_when_due() {
        let mut cache = DetailCache::default();
        let r = row(1);
        cache.mark_loading(&r.item.key);
        cache.apply(
            &r.item.key,
            Err(error(ProviderErrorKind::Unreachable, None)),
            now(),
        );
        assert!(!cache.wants(&r, now()));
        assert!(!cache.wants(&r, now() + Duration::seconds(59)));
        assert!(cache.wants(&r, now() + DETAIL_RETRY_AFTER));

        let limited = now() + Duration::minutes(10);
        cache.apply(
            &r.item.key,
            Err(error(ProviderErrorKind::RateLimited, Some(limited))),
            now(),
        );
        assert!(!cache.wants(&r, now() + DETAIL_RETRY_AFTER));
        assert!(cache.wants(&r, limited));

        // A retry time already past is no reason to wait less than the default.
        cache.apply(
            &r.item.key,
            Err(error(
                ProviderErrorKind::RateLimited,
                Some(now() - Duration::minutes(1)),
            )),
            now(),
        );
        assert!(!cache.wants(&r, now()));
    }

    #[test]
    fn the_oldest_row_asked_about_goes_first() {
        let mut cache = DetailCache::default();
        let rows: Vec<QueueRow> = (1..=DETAIL_CACHE_CAP as u64 + 1).map(row).collect();
        for r in &rows[..DETAIL_CACHE_CAP] {
            cache.apply(&r.item.key, Ok(detail_of(r)), now());
        }
        // Asking about the first again makes the second the oldest.
        cache.mark_loading(&rows[0].item.key);
        let last = &rows[DETAIL_CACHE_CAP];
        cache.apply(&last.item.key, Ok(detail_of(last)), now());
        assert!(cache.detail(&rows[0].item.key).is_some());
        assert!(cache.get(&rows[1].item.key).is_none());
        assert!(cache.detail(&last.item.key).is_some());
    }

    #[test]
    fn a_dropped_request_is_forgotten() {
        let mut cache = DetailCache::default();
        let (a, b) = (row(1), row(2));
        cache.mark_loading(&a.item.key);
        cache.apply(&b.item.key, Ok(detail_of(&b)), now());
        cache.mark_loading(&b.item.key);
        cache.cancel_loading();
        assert!(cache.get(&a.item.key).is_none());
        assert!(cache.detail(&b.item.key).is_some());
    }

    /// Answers `detail` from `row`, after the gate opens, and records what it was asked.
    struct DetailProvider {
        calls: Arc<Mutex<Vec<u64>>>,
        gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
    }

    impl ReviewQueueProvider for DetailProvider {
        fn provider_name(&self) -> &'static str {
            "fake"
        }
        fn host(&self) -> &str {
            "github.com"
        }
        fn viewer(&self) -> Result<String> {
            Ok("niklas".to_string())
        }
        fn list(&self, _: &QueueSearch, _: usize) -> Result<QueueListing> {
            unreachable!("details never list")
        }
        fn enrich(&self, _: &[String]) -> Result<Vec<(String, QueueEnrichment)>> {
            unreachable!("details never enrich")
        }
        fn detail(&self, key: &QueueItemKey, node_id: &str) -> Result<PullRequestDetail> {
            self.calls.lock().unwrap().push(key.number);
            let (open, wake) = &*self.gate;
            let mut open = open.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
            assert_eq!(node_id, format!("PR_acme/app_{}", key.number));
            if key.number == 13 {
                return Err(CoreError::ProviderRequest(error(
                    ProviderErrorKind::NotFound,
                    None,
                )));
            }
            Ok(detail_of(&row(key.number)))
        }
    }

    fn wait_for(fetch: &DetailFetch, count: usize) -> Vec<DetailAnswer> {
        let deadline = Instant::now() + StdDuration::from_secs(10);
        let mut answers = Vec::new();
        while answers.len() < count {
            answers.extend(fetch.poll());
            assert!(Instant::now() < deadline, "no answer in time");
            thread::sleep(StdDuration::from_millis(5));
        }
        answers
    }

    fn request(number: u64) -> DetailRequest {
        let r = row(number);
        DetailRequest {
            key: r.item.key,
            node_id: r.item.node_id,
        }
    }

    #[test]
    fn the_fetch_reads_the_row_asked_about_last() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let provider = DetailProvider {
            calls: Arc::clone(&calls),
            gate: Arc::clone(&gate),
        };
        let notified = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&notified);
        let fetch = DetailFetch::start(
            move || vec![("GitHub.com".to_string(), Ok(Box::new(provider) as _))],
            Some(Arc::new(move || *counter.lock().unwrap() += 1)),
        );
        // The first is read while the others wait; of those only the last is read.
        fetch.request(request(1));
        let deadline = Instant::now() + StdDuration::from_secs(10);
        while calls.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the first request was not read");
            thread::sleep(StdDuration::from_millis(5));
        }
        for number in 2..=5 {
            fetch.request(request(number));
        }
        {
            let (open, wake) = &*gate;
            *open.lock().unwrap() = true;
            wake.notify_all();
        }
        let answers = wait_for(&fetch, 2);
        assert_eq!(
            answers.iter().map(|a| a.key.number).collect::<Vec<_>>(),
            [1, 5]
        );
        assert!(answers.iter().all(|a| a.result.is_ok()));
        assert_eq!(*calls.lock().unwrap(), [1, 5]);
        assert_eq!(*notified.lock().unwrap(), 2);

        fetch.request(request(13));
        let answers = wait_for(&fetch, 1);
        assert_eq!(
            answers[0].result.as_ref().unwrap_err().kind,
            ProviderErrorKind::NotFound
        );
    }

    #[test]
    fn a_host_without_an_account_is_said_so() {
        let fetch = DetailFetch::start(Vec::new, None);
        fetch.request(request(1));
        let answers = wait_for(&fetch, 1);
        let error = answers[0].result.as_ref().unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::NotConfigured);
        assert!(error.message.contains("github.com"), "{}", error.message);
    }

    #[test]
    fn a_provider_without_details_says_it_cannot() {
        let fetch = DetailFetch::start(
            || {
                vec![(
                    "github.com".to_string(),
                    Err(CoreError::ProviderRequest(error(
                        ProviderErrorKind::Unauthenticated,
                        None,
                    ))),
                )]
            },
            None,
        );
        fetch.request(request(1));
        let answers = wait_for(&fetch, 1);
        assert_eq!(
            answers[0].result.as_ref().unwrap_err().kind,
            ProviderErrorKind::Unauthenticated
        );
    }

    fn requested_row() -> QueueRow {
        let mut r = row(7);
        r.item.title = "PROJ-1234 Fix the\nlogin".to_string();
        r.item.ci = Known::Known(CiRollup::Failing);
        r.item.requested = vec![
            RequestedReviewer {
                who: Reviewer::User("maria".to_string()),
                code_owner: false,
            },
            RequestedReviewer {
                who: Reviewer::User("niklas".to_string()),
                code_owner: true,
            },
            RequestedReviewer {
                who: Reviewer::Team("acme/core".to_string()),
                code_owner: false,
            },
        ];
        r.item.review_decision = Some(ReviewDecision::ReviewRequired);
        r
    }

    #[test]
    fn the_view_of_loaded_details() {
        let r = requested_row();
        let entry = DetailEntry::Loaded(Arc::new(detail_of(&r)));
        let view = DetailView::build(&r, Some(&entry), "niklas");
        assert_eq!(view.status, DetailStatus::Loaded);
        assert_eq!(view.status_sentence(), None);
        assert_eq!(view.title, "PROJ-1234 Fix the login");
        assert_eq!(view.label, "acme/app #7");
        assert_eq!(view.branches, "main ← feature/PROJ-1234-login");
        assert_eq!(view.decision, Some("Review required"));
        assert_eq!(view.checks, "1 of 2 checks failing");
        assert_eq!(view.check_lines.len(), 2);
        assert_eq!(view.fetched_at, Some(now()));
        match &view.description {
            Description::Markdown(text) => {
                assert!(text.contains("Fixes the login."), "{text}");
                assert!(!text.contains("<b>"), "HTML is removed: {text}");
            }
            other => panic!("a Markdown description, not {other:?}"),
        }
        assert_eq!(
            view.reviewers,
            [
                ("maria", "approved"),
                ("niklas", "requested · code owner"),
                ("team: acme/core", "requested"),
            ]
            .map(|(name, status)| ReviewerLine {
                name: name.to_string(),
                status: status.to_string(),
            })
        );
        let closes = &view.linked_issues[0];
        assert_eq!(
            (closes.display_key.as_str(), closes.origin.as_str()),
            ("#38", "closes")
        );
        assert_eq!(closes.badge, "GH");
        assert_eq!(closes.title.as_deref(), Some("Login fails"));
        assert_eq!(
            view.linked_issues
                .iter()
                .filter(|issue| issue.display_key.ends_with("#38"))
                .count(),
            1,
            "the closing issue is not listed again as a reference: {:?}",
            view.linked_issues
        );
    }

    #[test]
    fn the_view_while_the_details_are_on_their_way() {
        let r = requested_row();
        for entry in [None, Some(DetailEntry::Loading)] {
            let view = DetailView::build(&r, entry.as_ref(), "niklas");
            assert_eq!(view.status, DetailStatus::Loading);
            assert!(view.status_sentence().is_some());
            assert_eq!(view.branches, "main");
            assert_eq!(view.checks, "checks failing");
            assert_eq!(view.description, Description::Empty);
            assert!(view.check_lines.is_empty());
            assert_eq!(view.fetched_at, None);
            assert_eq!(view.reviewers.len(), 3, "the requested reviewers");
        }
    }

    #[test]
    fn the_view_of_details_that_could_not_be_read() {
        let r = requested_row();
        let entry = DetailEntry::Failed {
            error: error(ProviderErrorKind::Unreachable, None),
            retry_at: now(),
        };
        let view = DetailView::build(&r, Some(&entry), "niklas");
        assert_eq!(
            view.status_sentence().as_deref(),
            Some("GitHub could not be reached. What the queue already knows is shown.")
        );
        assert_eq!(view.state.category, crate::issues::StateCategory::Open);
    }

    #[test]
    fn checks_in_words() {
        let line = |outcome| CheckLine {
            name: "ci".to_string(),
            outcome,
        };
        assert_eq!(checks_text(&Known::Unknown, 0), "checks not known");
        assert_eq!(checks_text(&Known::Known(Vec::new()), 0), "no checks");
        assert_eq!(
            checks_text(&Known::Known(vec![line(CheckOutcome::Passed)]), 1),
            "1 check passing"
        );
        assert_eq!(
            checks_text(
                &Known::Known(vec![
                    line(CheckOutcome::Pending),
                    line(CheckOutcome::Neutral)
                ]),
                2
            ),
            "1 of 2 checks running"
        );
    }
}
