//! The queue both apps draw in their headless scenes and tests: one state, built through the
//! public API ([`ReviewQueue::refresh_request`] and [`ReviewQueue::apply`]), so the scenes of
//! the terminal app and of the desktop app show the same rows, in the same order, in the same
//! words.
//!
//! Nothing here touches the network or the file system.

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};

use crate::comment_time::Clock;
use crate::issues::IssueLink;
use crate::issues::state::{github_issue_state, github_pull_state};
use crate::providers::ReviewState;
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::references::LinkResolver;
use crate::review_queue::detail::{
    CheckLine, CheckOutcome, DetailAnswer, DetailCache, DetailOutcome, LatestReview,
    PreparedDetail, PullRequestDetail,
};
use crate::review_queue::provider::QueueEnrichment;
use crate::review_queue::query::ViewQuery;
use crate::review_queue::run::{QueueEvent, QueuePart, QueueStep};
use crate::review_queue::{
    CiRollup, DiffSize, Involvement, Known, LocalFacts, QueueAuthor, QueueItem, QueueItemKey,
    QueueRow, RequestedReviewer, ReviewQueue, Reviewer, SnoozeUntil, ThreadCount,
};

/// The host of every sample row.
pub const SAMPLE_HOST: &str = "github.com";

/// The login the sample account belongs to.
pub const SAMPLE_LOGIN: &str = "acme-reviewer";

/// Which state of the queue a scene shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleQueue {
    /// Rows with known, unknown and local facts.
    Rows,
    /// The involvement listing was fetched and is empty.
    Empty,
    /// The rows of an earlier refresh, and a refresh that hit the request limit.
    RateLimited,
    /// No login: the host refused before anything was listed.
    SignedOut,
    /// The rows of an earlier refresh, and a refresh that did not reach the host.
    Offline,
    /// [`Self::Rows`] with what only this machine knows: `acme/app #412` changed since its
    /// review was opened here, `acme/web #1203` is snoozed until tomorrow and
    /// `acme/infra #77` until it changes.
    LocalFirst,
    /// [`Self::Rows`] with a forced refresh on its way that has listed again and is asking
    /// for the checks and threads of the rows: 20 of 45 done.
    Enriching,
    /// [`Self::Rows`] with a forced refresh on its way that is still finding the accounts,
    /// before any host is asked.
    Refreshing,
}

/// The head `acme/app #412` was last opened at here in [`SampleQueue::LocalFirst`]: not the
/// one its host lists, so it changed since.
pub const SAMPLE_OPENED_HEAD: &str = "0a1b2c3d";

/// When the sample listing was fetched: 4 minutes before [`sample_clock`].
pub fn sample_fetched_at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-08T10:00:00Z")
        .expect("a valid time")
        .with_timezone(&Utc)
}

/// The clock sample queues are drawn against, so "updated 4m ago" reads the same anywhere.
pub fn sample_clock() -> Clock {
    Clock::fixed(sample_fetched_at() + TimeDelta::minutes(4))
}

/// The queue `state` shows, filled as a run would fill it.
pub fn sample_queue(state: SampleQueue) -> ReviewQueue {
    let mut queue = ReviewQueue::default();
    let at = sample_fetched_at();
    match state {
        SampleQueue::Rows => fill(&mut queue, sample_items(), true, at),
        SampleQueue::LocalFirst => {
            fill(&mut queue, sample_items(), true, at);
            let local = queue.local_request().expect("rows to look up");
            let mut opened = sample_local_facts()
                .into_iter()
                .find(|(key, _)| key.number == 412)
                .expect("a sample row");
            opened.1.last_opened_head = Some(SAMPLE_OPENED_HEAD.to_string());
            queue.apply(
                local.seq,
                QueueEvent::Local {
                    updates: vec![opened],
                },
                at,
            );
            queue.apply(local.seq, QueueEvent::Finished, at);
            let clock = sample_clock();
            for (repo_path, number, until) in [
                ("acme/web", 1203, SnoozeUntil::Tomorrow),
                ("acme/infra", 77, SnoozeUntil::Changed),
            ] {
                let key = QueueItemKey {
                    host: SAMPLE_HOST.to_string(),
                    repo_path: repo_path.to_string(),
                    number,
                };
                queue.snooze(&key, until, &clock);
            }
        }
        SampleQueue::Enriching | SampleQueue::Refreshing => {
            fill(&mut queue, sample_items(), true, at);
            let request = queue
                .refresh_request(&involvement_view(), at, Duration::ZERO, true)
                .expect("a forced request");
            if state == SampleQueue::Enriching {
                queue.apply(
                    request.seq,
                    QueueEvent::Progress {
                        host: SAMPLE_HOST.to_string(),
                        step: QueueStep::Enriching {
                            done: 20,
                            total: 45,
                        },
                    },
                    at,
                );
            }
        }
        SampleQueue::Empty => fill(&mut queue, Vec::new(), false, at),
        SampleQueue::RateLimited => {
            fill(&mut queue, sample_items(), true, at - TimeDelta::hours(1));
            fail(
                &mut queue,
                ProviderError {
                    provider: "github".to_string(),
                    host: Some(SAMPLE_HOST.to_string()),
                    kind: ProviderErrorKind::RateLimited,
                    retry_at: Some(at + TimeDelta::minutes(30)),
                    message: "GitHub's request limit is used up until 10:30. Try again then."
                        .to_string(),
                },
                at,
            );
        }
        SampleQueue::Offline => {
            fill(&mut queue, sample_items(), true, at - TimeDelta::days(1));
            fail(
                &mut queue,
                ProviderError {
                    provider: "github".to_string(),
                    host: Some(SAMPLE_HOST.to_string()),
                    kind: ProviderErrorKind::Unreachable,
                    retry_at: None,
                    message: "Could not reach github.com. Check the network connection."
                        .to_string(),
                },
                at,
            );
        }
        SampleQueue::SignedOut => fail(
            &mut queue,
            ProviderError {
                provider: "github".to_string(),
                host: Some(SAMPLE_HOST.to_string()),
                kind: ProviderErrorKind::Unauthenticated,
                retry_at: None,
                message: "Not signed in to github.com. Run `gh auth login`, or set GITHUB_TOKEN."
                    .to_string(),
            },
            at,
        ),
    }
    queue
}

/// A queue with `count` plain rows requested of the viewer, for tests of long lists.
pub fn sample_queue_of(count: usize) -> ReviewQueue {
    let mut queue = ReviewQueue::default();
    let items = (1..=count)
        .map(|number| {
            let mut item = item(
                "acme/app",
                number as u64,
                &format!("Change {number}"),
                "maria",
            );
            item.requested = vec![you()];
            item
        })
        .collect();
    fill(&mut queue, items, false, sample_fetched_at());
    queue
}

fn involvement_view() -> ViewQuery {
    ViewQuery::parse("review-requested:@me").expect("a valid query")
}

/// One finished run that lists `items`, with their enrichment and local facts when `facts`.
fn fill(queue: &mut ReviewQueue, items: Vec<QueueItem>, facts: bool, at: DateTime<Utc>) {
    let request = queue
        .refresh_request(&involvement_view(), at, Duration::ZERO, true)
        .expect("a forced request");
    let mut events = vec![QueueEvent::Listed {
        host: SAMPLE_HOST.to_string(),
        login: SAMPLE_LOGIN.to_string(),
        search: None,
        items,
        truncated: false,
    }];
    if facts {
        events.push(QueueEvent::Enriched {
            host: SAMPLE_HOST.to_string(),
            updates: sample_enrichment(),
        });
        events.push(QueueEvent::Local {
            updates: sample_local_facts(),
        });
    }
    events.push(QueueEvent::Finished);
    for event in events {
        queue.apply(request.seq, event, at);
    }
}

/// Adds the listing of the built-in *Mine* view (`author:@me`) to `queue`, as a run that
/// finished at [`sample_fetched_at`] lists it: the sample rows, written by the viewer, with
/// their facts. For the tests of a custom-search view.
pub fn list_mine(queue: &mut ReviewQueue) {
    let at = sample_fetched_at();
    let mine = ViewQuery::parse("author:@me").expect("a built-in view");
    let request = queue
        .refresh_request(&mine, at, Duration::ZERO, true)
        .expect("a forced request");
    let items = sample_items()
        .into_iter()
        .map(|mut item| {
            item.author.login = SAMPLE_LOGIN.to_string();
            item
        })
        .collect();
    for event in [
        QueueEvent::Listed {
            host: SAMPLE_HOST.to_string(),
            login: SAMPLE_LOGIN.to_string(),
            search: Some("author:@me".to_string()),
            items,
            truncated: false,
        },
        QueueEvent::Enriched {
            host: SAMPLE_HOST.to_string(),
            updates: sample_enrichment(),
        },
        QueueEvent::Local {
            updates: sample_local_facts(),
        },
        QueueEvent::Finished,
    ] {
        queue.apply(request.seq, event, at);
    }
}

/// One finished run whose host refused with `error`.
fn fail(queue: &mut ReviewQueue, error: ProviderError, at: DateTime<Utc>) {
    let request = queue
        .refresh_request(&involvement_view(), at, Duration::ZERO, true)
        .expect("a forced request");
    for event in [
        QueueEvent::Failed {
            host: SAMPLE_HOST.to_string(),
            part: QueuePart::List,
            error,
        },
        QueueEvent::Finished,
    ] {
        queue.apply(request.seq, event, at);
    }
}

fn you() -> RequestedReviewer {
    RequestedReviewer {
        who: Reviewer::User(SAMPLE_LOGIN.to_string()),
        code_owner: false,
    }
}

fn team(slug: &str, code_owner: bool) -> RequestedReviewer {
    RequestedReviewer {
        who: Reviewer::Team(format!("acme/{slug}")),
        code_owner,
    }
}

fn item(repo_path: &str, number: u64, title: &str, author: &str) -> QueueItem {
    let at = sample_fetched_at() - TimeDelta::minutes(i64::try_from(number % 600).unwrap_or(0));
    QueueItem {
        key: QueueItemKey {
            host: SAMPLE_HOST.to_string(),
            repo_path: repo_path.to_string(),
            number,
        },
        node_id: format!("PR_{repo_path}_{number}"),
        url: format!("https://{SAMPLE_HOST}/{repo_path}/pull/{number}"),
        title: title.to_string(),
        author: QueueAuthor {
            login: author.to_string(),
            is_bot: false,
        },
        is_draft: false,
        created_at: at,
        updated_at: at,
        base_ref: "main".to_string(),
        head_oid: format!("head{number}"),
        labels: Vec::new(),
        assignees: Vec::new(),
        size: None,
        review_decision: None,
        requested: Vec::new(),
        involvement: Involvement {
            review_requested: true,
            reviewed: false,
        },
        my_review: None,
        threads: Known::Unknown,
        ci: Known::Unknown,
    }
}

fn size(additions: u32, deletions: u32, changed_files: u32) -> Option<DiffSize> {
    Some(DiffSize {
        additions,
        deletions,
        changed_files,
    })
}

/// The rows of [`SampleQueue::Rows`], as the host lists them: no thread counts or CI yet.
pub fn sample_items() -> Vec<QueueItem> {
    let mut token = item("acme/app", 412, "Fix token refresh race", "maria");
    token.size = size(182, 40, 6);
    token.requested = vec![you()];
    token.updated_at = sample_fetched_at() - TimeDelta::minutes(12);

    let mut billing = item("acme/app", 398, "Split billing worker", "jon");
    billing.size = size(940, 310, 31);
    billing.requested = vec![team("platform", false)];
    billing.updated_at = sample_fetched_at() - TimeDelta::hours(3);
    billing.labels = vec!["needs review".to_string()];

    let mut image = item("acme/infra", 77, "Bump base image", "dependabot");
    image.author.is_bot = true;
    image.size = size(4, 4, 1);
    image.requested = vec![you()];
    image.updated_at = sample_fetched_at() - TimeDelta::days(2);
    image.labels = vec!["dependencies".to_string()];

    let mut onboarding = item("acme/web", 1203, "New onboarding flow", "lee");
    onboarding.is_draft = true;
    onboarding.labels = vec!["bug".to_string(), "needs review".to_string()];
    onboarding.requested = vec![team("design", true)];
    onboarding.updated_at = sample_fetched_at() - TimeDelta::minutes(40);

    vec![token, billing, image, onboarding]
}

/// Thread counts and CI of the sample rows that have them; `acme/web #1203` and the threads
/// of `acme/infra #77` stay unknown.
fn sample_enrichment() -> Vec<(String, QueueEnrichment)> {
    let known = |unresolved, ci| QueueEnrichment {
        threads: Known::Known(ThreadCount {
            unresolved,
            total: unresolved + 1,
        }),
        ci: Known::Known(ci),
    };
    vec![
        ("PR_acme/app_412".to_string(), known(2, CiRollup::Passing)),
        ("PR_acme/app_398".to_string(), known(0, CiRollup::Failing)),
        (
            "PR_acme/infra_77".to_string(),
            QueueEnrichment {
                threads: Known::Unknown,
                ci: Known::Known(CiRollup::Pending),
            },
        ),
    ]
}

/// What the local clones know: `acme/app` is cloned with a review under way, `acme/infra` is
/// not cloned, and `acme/web` was not looked up.
fn sample_local_facts() -> Vec<(QueueItemKey, LocalFacts)> {
    let key = |repo_path: &str, number| QueueItemKey {
        host: SAMPLE_HOST.to_string(),
        repo_path: repo_path.to_string(),
        number,
    };
    let cloned = |reviewed_files, unpublished_comments| LocalFacts {
        clone: Some(PathBuf::from("/repos/app")),
        remote: Some("origin".to_string()),
        repository: None,
        reviewed_files,
        flagged_files: 0,
        open_comments: unpublished_comments,
        unpublished_comments,
        last_opened_head: None,
    };
    vec![
        (key("acme/app", 412), cloned(3, 2)),
        (key("acme/app", 398), cloned(0, 0)),
        (
            key("acme/infra", 77),
            LocalFacts {
                clone: None,
                remote: None,
                repository: None,
                reviewed_files: 0,
                flagged_files: 0,
                open_comments: 0,
                unpublished_comments: 0,
                last_opened_head: None,
            },
        ),
    ]
}

/// What the list says of the checks of a sample row; none have run on a row of another sample.
fn sample_ci(item: &QueueItem) -> Known<CiRollup> {
    if !sample_items().iter().any(|sample| sample.key == item.key) {
        return Known::Known(CiRollup::None);
    }
    let id = format!("PR_{}_{}", item.key.repo_path, item.key.number);
    let mut enriched = sample_enrichment().into_iter();
    enriched
        .find(|(of, _)| *of == id)
        .map_or(Known::Unknown, |(_, enrichment)| enrichment.ci)
}

/// Two checks that add up to `ci`.
fn sample_checks(ci: CiRollup) -> Vec<CheckLine> {
    let last = match ci {
        CiRollup::None => return Vec::new(),
        CiRollup::Passing => CheckOutcome::Passed,
        CiRollup::Failing => CheckOutcome::Failed,
        CiRollup::Pending => CheckOutcome::Pending,
    };
    let check = |name: &str, outcome| CheckLine {
        name: name.to_string(),
        outcome,
    };
    vec![
        check("build", CheckOutcome::Passed),
        check("test (ubuntu)", last),
    ]
}

/// The details the host would give for a sample row, read from its host alone: `acme/app
/// #412` has a description, the issue it closes, two reviews and its checks; every other row
/// has a short description. The checks of a row are what the list says of them.
pub fn sample_detail(item: &QueueItem) -> PullRequestDetail {
    let rich = item.key.repo_path == "acme/app" && item.key.number == 412;
    let (body, closing, reviews, checks, checks_state) = if rich {
        (
            "Two requests that both find the token expired both refresh it, and the second \
             refresh revokes the token the first one just stored.\n\n\
             - [x] Refresh under one lock\n\
             - [ ] Retry once on a 401\n\n\
             Part of PROJ-1234."
                .to_string(),
            vec![IssueLink {
                display_key: "#381".to_string(),
                url: format!("https://{SAMPLE_HOST}/acme/app/issues/381"),
                title: "Token refresh fails under load".to_string(),
                state: Some(github_issue_state("open", None)),
            }],
            vec![
                LatestReview {
                    login: "jon".to_string(),
                    state: ReviewState::Approved,
                },
                LatestReview {
                    login: "priya".to_string(),
                    state: ReviewState::ChangesRequested,
                },
            ],
            vec![
                CheckLine {
                    name: "build".to_string(),
                    outcome: CheckOutcome::Passed,
                },
                CheckLine {
                    name: "test (ubuntu)".to_string(),
                    outcome: CheckOutcome::Passed,
                },
                CheckLine {
                    name: "lint".to_string(),
                    outcome: CheckOutcome::Passed,
                },
            ],
            CiRollup::Passing,
        )
    } else {
        (
            format!("{}.", item.title),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            CiRollup::None,
        )
    };
    let (checks, checks_state) = match sample_ci(item) {
        Known::Known(ci) if !rich => (sample_checks(ci), Known::Known(ci)),
        Known::Known(_) => (checks, Known::Known(checks_state)),
        Known::Unknown => (Vec::new(), Known::Unknown),
    };
    let checks_total = u32::try_from(checks.len()).unwrap_or(u32::MAX);
    PullRequestDetail {
        key: item.key.clone(),
        title: item.title.clone(),
        state: github_pull_state("open", item.is_draft, false),
        head_ref: format!("{}/pr-{}", item.author.login, item.key.number),
        base_ref: item.base_ref.clone(),
        body,
        closing_issues: Known::Known(closing),
        reviews: Known::Known(reviews),
        checks_state,
        checks: Known::Known(checks),
        checks_total,
        updated_at: item.updated_at,
        fetched_at: sample_fetched_at(),
    }
}

/// The details a scene shows next to `rows`: read from the host for each, or with `loading`
/// on their way. Filled through [`DetailCache::mark_loading`] and [`DetailCache::apply`] as a
/// fetch fills them.
pub fn sample_details<'a>(
    rows: impl IntoIterator<Item = &'a QueueRow>,
    loading: bool,
) -> DetailCache {
    let mut cache = DetailCache::default();
    for row in rows {
        cache.mark_loading(row);
        if !loading {
            let prepared =
                PreparedDetail::prepare(sample_detail(&row.item), &LinkResolver::default());
            cache.apply(
                DetailAnswer {
                    key: row.item.key.clone(),
                    outcome: DetailOutcome::Read(Ok(Box::new(prepared))),
                },
                sample_fetched_at(),
            );
        }
    }
    cache
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_queue::text::{ci_badge, local_line, threads_text, why_text};

    #[test]
    fn the_sample_rows_show_known_unknown_and_local_facts() {
        let queue = sample_queue(SampleQueue::Rows);
        let view = involvement_view();
        let rows = queue.rows(&view, None);
        let labels: Vec<String> = rows.iter().map(|row| row.row.item.key.label()).collect();
        assert_eq!(
            labels,
            [
                "acme/app #412",
                "acme/web #1203",
                "acme/app #398",
                "acme/infra #77"
            ]
        );
        let token = rows[0].row;
        assert_eq!(ci_badge(&token.item.ci), "✓");
        assert_eq!(threads_text(&token.item.threads), "2 unresolved");
        assert_eq!(why_text(&token.item, SAMPLE_LOGIN), "you");
        assert_eq!(
            local_line(token, None).as_deref(),
            Some("3 of 6 files marked reviewed · 2 local drafts")
        );
        let draft = rows[1].row;
        assert_eq!(threads_text(&draft.item.threads), "?");
        assert_eq!(
            why_text(&draft.item, SAMPLE_LOGIN),
            "team: design · code owner"
        );
        assert_eq!(local_line(draft, None), None);
        assert_eq!(local_line(rows[3].row, None).as_deref(), Some("not cloned"));
        assert_eq!(queue.status_line(&view, &sample_clock()), "updated 4m ago");
    }

    #[test]
    fn the_details_say_the_same_of_the_checks_as_the_list() {
        let queue = sample_queue(SampleQueue::Rows);
        let rows = queue.rows(&involvement_view(), None);
        assert_eq!(rows.len(), 4);
        for row in rows {
            let item = &row.row.item;
            let detail = sample_detail(item);
            assert_eq!(detail.checks_state, item.ci, "{}", item.key.label());
            let ran = matches!(item.ci, Known::Known(ci) if ci != CiRollup::None);
            assert_eq!(detail.checks_total > 0, ran, "{}", item.key.label());
        }
    }

    #[test]
    fn the_failing_samples_keep_their_rows_and_say_why() {
        let view = involvement_view();
        let limited = sample_queue(SampleQueue::RateLimited);
        assert_eq!(limited.count(&view, None), Some(4));
        let accounts = limited.accounts(&view);
        assert_eq!(
            accounts[0].error.as_ref().map(|e| e.kind),
            Some(ProviderErrorKind::RateLimited)
        );

        let signed_out = sample_queue(SampleQueue::SignedOut);
        assert_eq!(signed_out.count(&view, None), None);
        assert_eq!(
            signed_out.accounts(&view)[0].error.as_ref().map(|e| e.kind),
            Some(ProviderErrorKind::Unauthenticated)
        );

        let offline = sample_queue(SampleQueue::Offline);
        assert_eq!(offline.count(&view, None), Some(4));
        assert_eq!(
            offline.accounts(&view)[0].error.as_ref().map(|e| e.kind),
            Some(ProviderErrorKind::Unreachable)
        );

        let empty = sample_queue(SampleQueue::Empty);
        assert_eq!(empty.count(&view, None), Some(0));
        assert_eq!(sample_queue_of(500).count(&view, None), Some(500));
    }

    #[test]
    fn the_local_first_sample_has_a_changed_row_and_two_snoozed_ones() {
        use crate::review_queue::text::second_line;

        let queue = sample_queue(SampleQueue::LocalFirst);
        let view = involvement_view();
        let rows = queue.rows(&view, None);
        let labels: Vec<String> = rows.iter().map(|row| row.row.item.key.label()).collect();
        assert_eq!(labels, ["acme/app #412", "acme/app #398"]);
        assert_eq!(
            local_line(rows[0].row, None).as_deref(),
            Some("changed since you opened it · 3 of 6 files marked reviewed · 2 local drafts")
        );
        let snoozed = ViewQuery::parse("is:snoozed").unwrap();
        let rows = queue.rows(&snoozed, None);
        let lines: Vec<Option<String>> = rows
            .iter()
            .map(|row| {
                second_line(
                    row.row,
                    None,
                    queue.snooze_of(&row.row.item.key),
                    &sample_clock(),
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                Some("snoozed until tomorrow".to_string()),
                Some("not cloned · snoozed until it changes".to_string()),
            ]
        );
    }

    #[test]
    fn the_sample_details_read_as_the_host_would_answer() {
        use crate::review_queue::detail::{DetailStatus, DetailView};

        let queue = sample_queue(SampleQueue::Rows);
        let view = involvement_view();
        let rows: Vec<QueueRow> = queue
            .rows(&view, None)
            .iter()
            .map(|row| row.row.clone())
            .collect();
        let now = sample_clock().now();
        let mut read = sample_details(&rows, false);
        let token = DetailView::build(&rows[0], &mut read, SAMPLE_LOGIN, now);
        assert_eq!(token.status, DetailStatus::Loaded);
        assert_eq!(token.branches, "main ← maria/pr-412");
        assert_eq!(token.checks, "3 checks passing");
        assert_eq!(token.reviewers.len(), 3);
        let keys: Vec<&str> = token
            .linked_issues
            .iter()
            .map(|issue| issue.display_key.as_str())
            .collect();
        assert_eq!(keys, ["#381", "PROJ-1234"]);
        assert!(rows.iter().all(|row| !read.wants(row, now)));

        let mut loading = sample_details(&rows[..1], true);
        let token = DetailView::build(&rows[0], &mut loading, SAMPLE_LOGIN, now);
        assert_eq!(token.status, DetailStatus::Loading);
    }
}
