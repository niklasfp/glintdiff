//! Canned reviews for the scenes and tests of the page about the whole review: one of each
//! kind, with everything the page can show and nothing that depends on the repository it is
//! drawn in or on the time.

use chrono::{DateTime, Duration, Utc};

use super::{BehindUpstream, LastPass, OverviewFacts};
use crate::classify::TriageBucket;
use crate::comment_time::sample_clock;
use crate::git::{CommitSummary, DiffTarget, FileChangeKind, FileChangeStat, RepoContext};
use crate::issues::{IssueId, IssueInfo, state::jira_state};
use crate::providers::facts::{MergeState, PrFacts, ReviewerVerdict};
use crate::providers::github::GitHubRepoRef;
use crate::providers::{
    ChecksRead, CiCheck, ExternalReviewContext, PrDiscussion, PrReviewSummary, PrReviewThread,
    PrThreadComment, PullRequestInfo, ReviewState,
};
use crate::references::{IssuePin, LinkResolver, collect_references};
use crate::refs::AheadBehind;
use crate::review_scope::{RangePart, ResolvedPart};
use crate::store::{DerivedStatus, DiffSide, ReviewComment, sample_located_comments};
use crate::{ReviewProgressSummary, ReviewedFileEntry, autolinks::Autolink};

/// Which review a sample is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplePage {
    PullRequest,
    /// The same pull request before its host was asked.
    Unsynced,
    /// A checked-out branch without a pull request.
    Branch,
    /// The same branch while the base lags behind the branch it follows.
    BehindUpstream,
    Comparison,
    /// The branch with more files than are named one by one, some of them reviewed.
    ManyFiles,
    /// The pull request with a very long description and a thousand comments.
    Long,
}

/// A review as the page needs it.
pub struct SampleReview {
    pub target: DiffTarget,
    pub context: RepoContext,
    pub entries: Vec<ReviewedFileEntry>,
    pub summary: ReviewProgressSummary,
    pub external: ExternalReviewContext,
    pub facts: OverviewFacts,
    pub comments: Vec<ReviewComment>,
}

const HEAD: &str = "4f1c2ab09d3e5f60718293a4b5c6d7e8f9012345";
const BASE: &str = "9e8d7c6b5a49382716f5e4d3c2b1a09f8e7d6c5b";

/// The time in the samples.
pub fn now() -> DateTime<Utc> {
    sample_clock().now()
}

/// The canned review of `page`.
pub fn review(page: SamplePage) -> SampleReview {
    match page {
        SamplePage::PullRequest => pull_request(),
        SamplePage::Unsynced => SampleReview {
            external: ExternalReviewContext {
                links: links(),
                ..ExternalReviewContext::default()
            },
            ..pull_request()
        },
        SamplePage::Branch => branch(),
        SamplePage::BehindUpstream => {
            let mut review = branch();
            for n in 1..=6 {
                review.context.commits.push(commit(
                    0x30 + n,
                    &format!("Bump the client library to 2.{n} (#{})", 170 + n),
                    n * 26 + 40,
                ));
            }
            review.facts.behind_upstream = Some(BehindUpstream {
                base: "main".into(),
                upstream: "origin/main".into(),
                behind: AheadBehind {
                    behind: 6,
                    ..AheadBehind::default()
                },
                already_there: 6,
                merged: false,
            });
            review
        }
        SamplePage::Comparison => comparison(),
        SamplePage::ManyFiles => {
            let entries = many_files();
            SampleReview {
                summary: summary_of(&entries),
                entries,
                ..branch()
            }
        }
        SamplePage::Long => long(),
    }
}

// ----- The files ----------------------------------------------------------------------------

fn entry(
    path: &str,
    kind: FileChangeKind,
    (additions, deletions): (usize, usize),
    bucket: TriageBucket,
    status: DerivedStatus,
) -> ReviewedFileEntry {
    ReviewedFileEntry {
        stat: FileChangeStat {
            path: path.into(),
            old_path: None,
            kind,
            additions,
            deletions,
            is_binary: false,
            is_untracked: false,
            old_oid: None,
            new_oid: None,
            old_size: 0,
            new_size: 4000,
            truncated: false,
            net_diff_hash: format!("sample-{path}"),
            submodule: None,
            stats_pending: false,
            whole: None,
            before_part: Default::default(),
            old_mode: 0,
            new_mode: 0,
            clean_merges: Vec::new(),
        },
        base_bucket: bucket,
        effective_bucket: match status {
            DerivedStatus::Stale => TriageBucket::StaleOrFlagged,
            _ => bucket,
        },
        status,
        open_comments: 0,
        addressed_comments: 0,
        has_snapshot: false,
        shown_reviewed: false,
        marked_hunks: 0,
    }
}

fn summary_of(entries: &[ReviewedFileEntry]) -> ReviewProgressSummary {
    let mut summary = ReviewProgressSummary {
        shown_files: entries.len(),
        ..ReviewProgressSummary::default()
    };
    for entry in entries {
        summary.count(entry.status);
        summary.total_additions += entry.stat.additions;
        summary.total_deletions += entry.stat.deletions;
    }
    summary
}

fn pull_request_files() -> Vec<ReviewedFileEntry> {
    use DerivedStatus::{Reviewed, Stale, Unreviewed};
    use FileChangeKind::{Added, Modified};
    use TriageBucket::{ConfigAndBuild, Docs, GeneratedOrBinary, Source, Tests};

    let mut entries = vec![
        entry("src/auth/refresh.rs", Added, (48, 0), Source, Stale),
        entry("src/auth/client.rs", Modified, (10, 4), Source, Unreviewed),
        entry("src/auth/mod.rs", Modified, (2, 1), Source, Reviewed),
        entry("src/auth/session.rs", Modified, (6, 5), Source, Unreviewed),
        entry("tests/refresh_race.rs", Added, (40, 0), Tests, Unreviewed),
        entry("Cargo.toml", Modified, (1, 0), ConfigAndBuild, Reviewed),
        entry("docs/auth.md", Modified, (23, 1), Docs, Unreviewed),
        entry("Cargo.lock", Modified, (1, 1), GeneratedOrBinary, Reviewed),
        entry(
            "docs/refresh-latency.png",
            Added,
            (0, 0),
            GeneratedOrBinary,
            Unreviewed,
        ),
    ];
    entries[3].marked_hunks = 1;
    entries[3].open_comments = 1;
    entries[8].stat.is_binary = true;
    entries
}

fn branch_files() -> Vec<ReviewedFileEntry> {
    use DerivedStatus::Unreviewed;
    use FileChangeKind::Modified;
    vec![
        entry(
            "src/config.rs",
            Modified,
            (14, 2),
            TriageBucket::Source,
            Unreviewed,
        ),
        entry(
            "src/retry.rs",
            Modified,
            (31, 9),
            TriageBucket::Source,
            Unreviewed,
        ),
        entry(
            "tests/retry_jitter.rs",
            FileChangeKind::Added,
            (27, 0),
            TriageBucket::Tests,
            Unreviewed,
        ),
    ]
}

fn many_files() -> Vec<ReviewedFileEntry> {
    use DerivedStatus::{Reviewed, Stale, Unreviewed};
    use FileChangeKind::Modified;
    use TriageBucket::{ConfigAndBuild, Docs, GeneratedOrBinary, Source, Tests};
    // A folder, how many files of it changed, how many of those are reviewed, and about how
    // much each did.
    let folders = [
        ("crates/gateway/src", 14, 5, 120, Source),
        ("crates/gateway/src/auth", 11, 2, 64, Source),
        ("crates/gateway/src/limits", 9, 0, 41, Source),
        ("crates/client/src", 8, 8, 30, Source),
        ("crates/client/src/retry", 5, 0, 22, Source),
        ("crates/client/src/codec", 4, 0, 18, Source),
        ("crates/gateway/src/metrics", 3, 1, 9, Source),
        ("crates/gateway/tests", 12, 0, 74, Tests),
        ("crates/client/tests", 6, 1, 25, Tests),
        ("crates/gateway", 1, 0, 3, ConfigAndBuild),
        ("crates/client", 1, 1, 2, ConfigAndBuild),
        ("docs", 4, 0, 14, Docs),
        ("docs/images", 3, 0, 0, GeneratedOrBinary),
    ];
    let mut entries = vec![
        entry(
            "crates/gateway/src/auth/refresh.rs",
            Modified,
            (48, 6),
            Source,
            Stale,
        ),
        entry(
            "crates/client/src/session.rs",
            Modified,
            (12, 30),
            Source,
            Stale,
        ),
    ];
    for (folder, files, reviewed, lines, bucket) in folders {
        for n in 0..files {
            let ending = match bucket {
                ConfigAndBuild => "toml",
                Docs => "md",
                GeneratedOrBinary => "png",
                _ => "rs",
            };
            let status = if n < reviewed { Reviewed } else { Unreviewed };
            let path = format!("{folder}/part_{:02}.{ending}", n + 1);
            let counts = (lines + 3 * n, (lines / 4) * (n % 3));
            let counts = if lines == 0 { (0, 0) } else { counts };
            let mut file = entry(&path, Modified, counts, bucket, status);
            file.stat.is_binary = lines == 0;
            entries.push(file);
        }
    }
    entries
}

fn commit(seed: i64, summary: &str, hours: i64) -> CommitSummary {
    let oid = format!("{:02x}c4e{seed:03}", (seed * 37) % 256).repeat(5);
    CommitSummary {
        short_oid: oid[..8].to_string(),
        oid,
        summary: summary.into(),
        body: String::new(),
        author: "Maria Lind".into(),
        timestamp: (now() - Duration::hours(hours)).timestamp(),
    }
}

fn context(name: &str, commits: Vec<CommitSummary>) -> RepoContext {
    RepoContext {
        workdir: "/work/gateway".into(),
        git_dir: "/work/gateway/.git".into(),
        git_common_dir: "/work/gateway/.git".into(),
        branch_name: name.into(),
        head_branch: None,
        head_oid: Some(HEAD.into()),
        base_ref: "main".into(),
        base_oid: Some(BASE.into()),
        merge_base_oid: Some(BASE.into()),
        on_base_branch: false,
        commits,
        commits_cut: false,
        part: ResolvedPart::All,
    }
}

// ----- The three kinds ------------------------------------------------------------------------

fn links() -> LinkResolver {
    LinkResolver::new(
        vec![Autolink {
            key_prefix: "PROJ-".into(),
            url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
            is_alphanumeric: false,
        }],
        Some(GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "gateway".into(),
        }),
    )
}

fn issue(key: &str, title: &str) -> IssueInfo {
    IssueInfo {
        description_md: "Clients are signed out when two requests refresh at once.".into(),
        acceptance_criteria_md: Some(
            "- One refresh per client at a time\n- Nobody is signed out by a deploy".into(),
        ),
        fetched_at: now(),
        ..IssueInfo::new(
            IssueId::jira("jira.example.com", key),
            key,
            "jira",
            format!("https://jira.example.com/browse/{key}"),
            title,
            jira_state(Some("indeterminate"), "In Progress", None),
        )
    }
}

const DESCRIPTION: &str = "\
Two requests that both find the token expired both refresh it. The issuer revokes a refresh \
token once it is used, so the second refresh fails and the client is signed out. It shows during \
deploys, when every client comes back at once.

This puts one gate per client in front of the issuer. The first request refreshes. The others \
wait, then use the token it stored. Fixes PROJ-1234.

> [!NOTE]
> A 401 from upstream now renews the token and retries once. It used to end the request.

- [x] One refresh per client at a time
- [x] A test that fails without the gate
- [ ] Decide who calls `RefreshGate::prune`

| When a token expires under load | Before | After |
|:--|:--|:--|
| Refreshes per client | 2 to 9 | 1 |
| Clients signed out | 3 in 1,000 | none |
";

fn said(id: &str, author: &str, hours: i64, body: &str) -> PrThreadComment {
    PrThreadComment {
        id: id.into(),
        author: author.into(),
        body: body.into(),
        created_at: now() - Duration::hours(hours),
        url: Some(format!(
            "https://github.com/acme/gateway/pull/412#discussion_{id}"
        )),
        review_id: None,
    }
}

fn thread(id: &str, path: &str, line: u32, comments: Vec<PrThreadComment>) -> PrReviewThread {
    PrReviewThread {
        id: id.into(),
        path: path.into(),
        line: Some(line),
        side: DiffSide::New,
        viewer_can_resolve: true,
        comments,
        ..PrReviewThread::default()
    }
}

fn check(name: &str, conclusion: Option<&str>, seconds: Option<u32>) -> CiCheck {
    CiCheck {
        name: name.into(),
        status: conclusion.map_or("in_progress", |_| "completed").into(),
        conclusion: conclusion.map(str::to_string),
        details_url: Some("https://github.com/acme/gateway/actions/runs/1".into()),
        seconds,
    }
}

fn pull_request_info() -> PullRequestInfo {
    let at = |hours: i64| now() - Duration::hours(hours);
    let verdict = |author: &str, state, hours| ReviewerVerdict {
        author: author.into(),
        state,
        at: at(hours),
    };
    let summary = |id: &str, author: &str, state, hours, body: &str| PrReviewSummary {
        id: id.into(),
        author: author.into(),
        state,
        body: body.into(),
        submitted_at: at(hours),
        url: Some(format!(
            "https://github.com/acme/gateway/pull/412#pullrequestreview-{id}"
        )),
    };
    PullRequestInfo {
        provider: "github".into(),
        number: 412,
        url: "https://github.com/acme/gateway/pull/412".into(),
        title: "Fix token refresh race".into(),
        body: DESCRIPTION.into(),
        base_ref: "main".into(),
        head_ref: "single-flight-refresh".into(),
        state: "open".into(),
        checks: vec![
            check("test (ubuntu)", Some("success"), Some(134)),
            check("test (macos)", Some("success"), Some(231)),
            check("clippy", Some("success"), Some(58)),
            check("docs", Some("success"), Some(31)),
            check("load test", None, None),
        ],
        threads: vec![
            thread(
                "t1",
                "src/auth/session.rs",
                56,
                vec![
                    said(
                        "1",
                        "Priya Nair",
                        70,
                        "Does the wait have an end when the issuer hangs?",
                    ),
                    said(
                        "2",
                        "Maria Lind",
                        66,
                        "It does. The issuer client has a 5 s timeout, so that is the longest \
                         anyone waits.",
                    ),
                ],
            ),
            thread(
                "t2",
                "src/auth/refresh.rs",
                27,
                vec![said(
                    "3",
                    "Jon Reyes",
                    40,
                    "Nothing calls `prune` yet, so `turns` keeps one entry per client for the \
                     life of the process. Should `sweep` call it?",
                )],
            ),
            PrReviewThread {
                is_resolved: true,
                viewer_can_unresolve: true,
                ..thread(
                    "t3",
                    "src/auth/client.rs",
                    12,
                    vec![said("4", "Jon Reyes", 80, "This clone is not needed.")],
                )
            },
        ],
        fetched_at: now() - Duration::minutes(4),
        discussion: PrDiscussion {
            reviews: vec![
                summary(
                    "r1",
                    "Priya Nair",
                    ReviewState::ChangesRequested,
                    72,
                    "The approach is right. Two things to settle first: how long a request can \
                     wait behind a slow issuer, and a test that fails without the gate.",
                ),
                summary(
                    "r2",
                    "Jon Reyes",
                    ReviewState::Approved,
                    20,
                    "Good once `prune` has a caller.",
                ),
            ],
            conversation: vec![
                said(
                    "5",
                    "Jon Reyes",
                    96,
                    "We hit this in staging twice last week, both times during a deploy. Same \
                     line in the logs.",
                ),
                said(
                    "6",
                    "Maria Lind",
                    16,
                    "Pushed the test, and the wait is bounded by the client's timeout now.",
                ),
            ],
            facts: PrFacts {
                author: Some("Maria Lind".into()),
                created_at: Some(at(97)),
                updated_at: Some(at(16)),
                additions: Some(131),
                deletions: Some(12),
                changed_files: Some(9),
                merge: MergeState::Clean,
                requested: vec!["platform-team".into()],
                verdicts: Some(vec![
                    verdict("Jon Reyes", ReviewState::Approved, 20),
                    verdict("Priya Nair", ReviewState::ChangesRequested, 72),
                ]),
                checks_read: ChecksRead::All,
                ..PrFacts::default()
            },
            ..PrDiscussion::default()
        },
    }
}

fn pull_request() -> SampleReview {
    let info = pull_request_info();
    let commits = vec![
        commit(1, "Wait for the refresh that is under way", 16),
        commit(2, "Add a test for two refreshes at once", 18),
        commit(3, "Put one gate per client before the issuer (#398)", 90),
        commit(4, "Keep the issuer client's timeout, see #377", 97),
    ];
    let messages: Vec<(&str, &str)> = commits.iter().map(|c| (c.summary.as_str(), "")).collect();
    let links = links();
    let references = collect_references(
        &links,
        &info.head_ref,
        Some(&info.title),
        Some(&info.body),
        &messages,
        Some(info.number),
    );
    let entries = pull_request_files();
    SampleReview {
        target: DiffTarget::Range {
            base: "refs/glintdiff/pr/origin/412/base".into(),
            head: "refs/glintdiff/pr/origin/412/head".into(),
            name: None,
            part: RangePart::All,
        },
        context: context("PR #412 (origin)", commits),
        summary: summary_of(&entries),
        entries,
        external: ExternalReviewContext::assemble(
            links,
            Some(info),
            references,
            IssuePin::Auto,
            |key| {
                (key == "PROJ-1234").then(|| issue(key, "Clients are signed out during a deploy"))
            },
        ),
        facts: OverviewFacts {
            last_pass: Some(LastPass {
                at: now() - Duration::hours(60),
                landed: Some(2),
                landed_capped: false,
            }),
            has_host: true,
            ..OverviewFacts::default()
        },
        comments: Vec::new(),
    }
}

fn branch() -> SampleReview {
    let name = "feature/proj-1301-retry-jitter";
    let commits = vec![commit(5, "Spread the retries over the whole window", 3)];
    let links = links();
    let messages: Vec<(&str, &str)> = commits.iter().map(|c| (c.summary.as_str(), "")).collect();
    let references = collect_references(&links, name, None, None, &messages, None);
    let entries = branch_files();
    SampleReview {
        target: DiffTarget::default(),
        context: context(name, commits),
        summary: summary_of(&entries),
        external: ExternalReviewContext::assemble(links, None, references, IssuePin::Auto, |key| {
            (key == "PROJ-1301").then(|| issue(key, "Retries arrive in waves"))
        }),
        facts: OverviewFacts {
            uncommitted: vec![entries[0].stat.clone(), entries[2].stat.clone()],
            uncommitted_total: 2,
            has_host: true,
            ..OverviewFacts::default()
        },
        comments: sample_located_comments("src/retry.rs", 18),
        entries,
    }
}

fn comparison() -> SampleReview {
    let mut context = context(
        "feature/batch-writes (comparison)",
        vec![
            commit(7, "Write a batch in one round trip", 30),
            commit(8, "Split a batch that is too large", 52),
            commit(9, "Count what a batch saved", 55),
        ],
    );
    context.head_branch = Some("feature/batch-writes".into());
    context.base_ref = "release/2.4".into();
    let entries = branch_files();
    SampleReview {
        target: DiffTarget::Range {
            base: "release/2.4".into(),
            head: "feature/batch-writes".into(),
            name: Some(context.branch_name.clone()),
            part: RangePart::All,
        },
        context,
        summary: summary_of(&entries),
        entries,
        external: ExternalReviewContext {
            links: links(),
            ..ExternalReviewContext::default()
        },
        facts: OverviewFacts {
            has_host: true,
            ..OverviewFacts::default()
        },
        comments: Vec::new(),
    }
}

fn long() -> SampleReview {
    let mut review = pull_request();
    let Some(pr) = &mut review.external.pull_request else {
        return review;
    };
    let paragraph = "Every paragraph of a long description says something about the change, and \
                     somebody took the time to write it, so none of it may be lost.\n\n";
    pr.body.push('\n');
    pr.body.push_str(&paragraph.repeat(400));
    for n in 0..700_i64 {
        let author = ["Jon Reyes", "Priya Nair", "Maria Lind"][n as usize % 3];
        let text = format!("Comment {n}: the numbers of run {n} look the same as before.");
        pr.discussion
            .conversation
            .push(said(&format!("c{n}"), author, 2000 - n, &text));
    }
    for n in 0..300_u32 {
        let id = format!("long-{n}");
        let text = format!("Remark {n}: this could be shorter.");
        let first = said(&id, "Jon Reyes", 50, &text);
        pr.threads
            .push(thread(&id, "src/auth/client.rs", n + 1, vec![first]));
    }
    review
}
