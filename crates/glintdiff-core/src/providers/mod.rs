//! Domain traits, normalized DTOs, and the concrete implementations for external providers
//! (GitHub & Atlassian / Jira + Confluence).
//!
//! All provider results are normalized into typed structs cached in `.git/glintdiff.db`.
//! Secrets are never stored in SQLite; write operations (`publish_review`, `reply_to_thread`,
//! `set_thread_resolved`) are only executed after explicit human confirmation.

mod address;
pub mod atlassian;
pub mod error;
pub mod facts;
pub mod github;
pub mod github_queue;

pub use address::RepositoryAddress;
pub(crate) use address::host_of_ssh_only;
pub use error::{ProviderError, ProviderErrorKind};
pub use facts::{ChecksRead, MergeState, PrFacts, ReviewerVerdict};

use std::collections::BTreeSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::autolinks::Autolink;
use crate::comment_labels::LabelSet;
use crate::comment_location::location_label;
use crate::config::{AppConfig, AtlassianBackend, GitHubBackend};
use crate::error::{CoreError, Result};
use crate::issue_links::{HostedRepository, LinkPatterns};
use crate::providers::atlassian::{AtlassianMcpProvider, JiraRestProvider};
use crate::providers::github::{
    GitHubIssueProvider, GitHubLinkPatterns, GitHubMcpLinkPatterns, GitHubMcpProvider,
    GitHubRepoRef, GitHubRestProvider, parse_github_remote,
};
use crate::references::{
    IssuePin, IssueReference, IssueRoute, LinkResolver, PrimaryIssue, is_github_host, issue_route,
    primary_issue,
};
use crate::store::{AnchorKind, CommentState, DiffSide, PublishedComment, ReviewComment};

/// Review verdict when explicitly publishing a review to a pull request host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    #[default]
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewVerdict {
    pub fn next(self) -> Self {
        match self {
            Self::Comment => Self::Approve,
            Self::Approve => Self::RequestChanges,
            Self::RequestChanges => Self::Comment,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Comment => "Comment",
            Self::Approve => "Approve",
            Self::RequestChanges => "Request Changes",
        }
    }
}

/// Normalized CI check status attached to a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiCheck {
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub details_url: Option<String>,
    /// How long it ran, when the host says when it started and ended.
    #[serde(default)]
    pub seconds: Option<u32>,
}

impl CiCheck {
    /// Compact status icon suitable for TUI and GUI rendering.
    pub fn badge(&self) -> &'static str {
        match self.conclusion.as_deref() {
            Some("success") => "✓",
            Some("failure" | "timed_out" | "action_required" | "error") => "✗",
            Some("neutral" | "skipped" | "cancelled") => "–",
            _ => match self.status.as_str() {
                "completed" => "✓",
                _ => "◔",
            },
        }
    }
}

/// Normalized inline review thread from a PR host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    /// The line the thread is on in the pull request's current head, on `side`. `None` for a
    /// thread whose line the newer commits removed (an outdated thread) and for a thread on
    /// the file as a whole.
    pub line: Option<u32>,
    pub side: DiffSide,
    pub is_resolved: bool,
    pub comments: Vec<PrThreadComment>,
    /// The line the thread was written on, in the commit it was written against. For an
    /// outdated thread it is the only line there is, and it is never taken for `line`: the
    /// file may say something else there now.
    #[serde(default)]
    pub original_line: Option<u32>,
    /// Whether commits pushed since changed the lines the thread is on.
    #[serde(default)]
    pub is_outdated: bool,
    /// Whether the signed-in user may resolve the thread, as the host says.
    #[serde(default)]
    pub viewer_can_resolve: bool,
    /// Whether the signed-in user may reopen the thread, as the host says.
    #[serde(default)]
    pub viewer_can_unresolve: bool,
    /// The diff the first comment was written under, as the host shows it: its last line is
    /// the line the thread is on, as it read then.
    #[serde(default)]
    pub diff_hunk: Option<String>,
    /// How many comments the thread has at the host, when more than `comments` holds.
    #[serde(default)]
    pub total_comments: Option<u32>,
}

/// Single comment inside a `PrReviewThread`, or a comment on the pull request's conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    /// The comment's page at the host.
    #[serde(default)]
    pub url: Option<String>,
    /// The number of the review the comment was sent in: what tells a comment GlintDiff
    /// published from one somebody wrote on the host.
    #[serde(default)]
    pub review_id: Option<u64>,
}

/// The verdict of a submitted review, as the host reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    #[default]
    Commented,
    Dismissed,
}

impl ReviewState {
    /// Reads GitHub's spelling (`APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`).
    pub fn from_github(raw: &str) -> Option<Self> {
        match raw.to_ascii_uppercase().as_str() {
            "APPROVED" => Some(Self::Approved),
            "CHANGES_REQUESTED" => Some(Self::ChangesRequested),
            "COMMENTED" => Some(Self::Commented),
            "DISMISSED" => Some(Self::Dismissed),
            _ => None,
        }
    }

    /// What the review did, as a phrase after its author: "approved".
    pub fn phrase(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ChangesRequested => "requested changes",
            Self::Commented => "reviewed",
            Self::Dismissed => "reviewed (dismissed)",
        }
    }
}

/// A submitted review with a body: what its author wrote above its inline comments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewSummary {
    pub id: String,
    pub author: String,
    pub state: ReviewState,
    pub body: String,
    pub submitted_at: DateTime<Utc>,
    #[serde(default)]
    pub url: Option<String>,
}

/// One entry of a pull request's discussion in time order: a review's summary or a comment on
/// the conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscussionEntry<'a> {
    Review(&'a PrReviewSummary),
    Comment(&'a PrThreadComment),
}

impl<'a> DiscussionEntry<'a> {
    pub fn author(&self) -> &'a str {
        match self {
            Self::Review(r) => &r.author,
            Self::Comment(c) => &c.author,
        }
    }

    pub fn body(&self) -> &'a str {
        match self {
            Self::Review(r) => &r.body,
            Self::Comment(c) => &c.body,
        }
    }

    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Self::Review(r) => r.submitted_at,
            Self::Comment(c) => c.created_at,
        }
    }

    pub fn url(&self) -> Option<&'a str> {
        match self {
            Self::Review(r) => r.url.as_deref(),
            Self::Comment(c) => c.url.as_deref(),
        }
    }

    /// What the entry is, after its author: "approved", "commented".
    pub fn phrase(&self) -> &'static str {
        match self {
            Self::Review(r) => r.state.phrase(),
            Self::Comment(_) => "commented",
        }
    }
}

/// The most review threads read of one pull request.
pub const MAX_REVIEW_THREADS: usize = 1000;
/// The most comments read of one review thread.
pub const MAX_THREAD_COMMENTS: usize = 500;
/// The most review comments read over REST, which lists them flat across all threads.
pub const MAX_REST_REVIEW_COMMENTS: usize = 5000;
/// The most review summaries read of one pull request.
pub const MAX_REVIEW_SUMMARIES: usize = 500;
/// The most conversation comments read of one pull request.
pub const MAX_CONVERSATION_COMMENTS: usize = 500;

/// What of a pull request's discussion was left unread because a cap was reached.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscussionCut {
    /// The review threads stopped at [`MAX_REVIEW_THREADS`].
    #[serde(default)]
    pub threads: bool,
    /// How many threads stopped at [`MAX_THREAD_COMMENTS`] comments.
    #[serde(default)]
    pub long_threads: u32,
    /// The review summaries stopped at [`MAX_REVIEW_SUMMARIES`].
    #[serde(default)]
    pub reviews: bool,
    /// The conversation stopped at [`MAX_CONVERSATION_COMMENTS`] comments.
    #[serde(default)]
    pub conversation: bool,
    /// The GitHub MCP server returned fewer threads than the pull request has.
    #[serde(default)]
    pub mcp_threads: bool,
    /// The review comments read over REST, which lists them flat across all threads, stopped
    /// at [`MAX_REST_REVIEW_COMMENTS`]: any thread may miss comments, and whole threads may be
    /// missing.
    #[serde(default)]
    pub review_comments: bool,
    /// Without a GitHub login, fewer pages were read than the caps allow, to stay inside
    /// GitHub's small allowance of requests for anonymous clients.
    #[serde(default)]
    pub anonymous: bool,
}

impl DiscussionCut {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The sentence that says what was left out (`glintdiff sync` and `summary`, the
    /// assistant's tools), `None` when nothing was.
    pub fn sentence(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.mcp_threads {
            parts.push("the review threads the GitHub MCP server returned".to_string());
        } else if self.threads && !self.anonymous {
            parts.push(format!("the first {MAX_REVIEW_THREADS} review threads"));
        }
        if self.review_comments && !self.anonymous {
            parts.push(format!(
                "the first {MAX_REST_REVIEW_COMMENTS} review comments"
            ));
        }
        if self.long_threads > 0 {
            let threads = if self.long_threads == 1 {
                "1 thread".to_string()
            } else {
                format!("{} threads", self.long_threads)
            };
            parts.push(format!(
                "the first {MAX_THREAD_COMMENTS} comments of {threads}"
            ));
        }
        if self.reviews && !self.anonymous {
            parts.push(format!("the first {MAX_REVIEW_SUMMARIES} reviews"));
        }
        if self.conversation && !self.anonymous {
            parts.push(format!(
                "the first {MAX_CONVERSATION_COMMENTS} conversation comments"
            ));
        }
        if self.anonymous
            && (self.threads || self.review_comments || self.reviews || self.conversation)
        {
            parts.push("the first pages of the discussion, read without a GitHub login".into());
        }
        if parts.is_empty() {
            return None;
        }
        let list = match parts.len() {
            1 => parts.remove(0),
            _ => {
                let last = parts.pop().unwrap_or_default();
                format!("{} and {last}", parts.join(", "))
            }
        };
        Some(format!(
            "Showing only {list}; the rest are on the pull request's page."
        ))
    }
}

/// The parts of a pull request's discussion that could not be read the last time it was
/// fetched. Such a part keeps what an earlier fetch read ([`PullRequestInfo::keep_unread_from`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadParts {
    #[serde(default)]
    pub threads: bool,
    #[serde(default)]
    pub reviews: bool,
    #[serde(default)]
    pub conversation: bool,
}

impl UnreadParts {
    pub fn any(&self) -> bool {
        self.threads || self.reviews || self.conversation
    }

    /// The sentence said while a part is unread (`glintdiff sync` and `summary`, the
    /// assistant's tools): what could not be read, and that what is shown of it is from
    /// before (or that nothing is).
    pub fn sentence(&self, kept_earlier: bool) -> Option<String> {
        let mut parts = Vec::new();
        if self.threads {
            parts.push("the review threads");
        }
        if self.reviews {
            parts.push("the review summaries");
        }
        if self.conversation {
            parts.push("the conversation");
        }
        let list = match parts.as_slice() {
            [] => return None,
            [one] => one.to_string(),
            [first @ .., last] => format!("{} and {last}", first.join(", ")),
        };
        Some(if kept_earlier {
            format!(
                "Could not read {list} from GitHub this time; showing what an earlier sync read. \
                 Sync again to retry."
            )
        } else {
            format!("Could not read {list} from GitHub. Sync again to retry.")
        })
    }
}

/// What a pull request's discussion holds besides its review threads, as `pr_cache` keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDiscussion {
    #[serde(default)]
    pub reviews: Vec<PrReviewSummary>,
    #[serde(default)]
    pub conversation: Vec<PrThreadComment>,
    #[serde(default)]
    pub cut: DiscussionCut,
    /// The parts the last fetch could not read.
    #[serde(default)]
    pub unread: UnreadParts,
    /// Whether what is shown of an unread part was read by an earlier fetch.
    #[serde(default)]
    pub kept_earlier: bool,
    /// When the pull request this was read with was fetched, as `pr_cache` stores it: a row
    /// that an older version of GlintDiff wrote again since has another time, and its
    /// discussion is not this one.
    #[serde(default)]
    pub fetched_at: Option<String>,
    /// What the host says of the pull request as a whole.
    #[serde(default)]
    pub facts: PrFacts,
    /// The threads were read in a way that does not say which of them are resolved (GitHub's
    /// REST API): all of them count as open.
    #[serde(default)]
    pub resolved_unknown: bool,
}

impl PrDiscussion {
    /// The sentences said with the discussion: what a cap left out and what could not be
    /// read.
    pub fn discussion_notes(&self) -> Vec<String> {
        self.cut
            .sentence()
            .into_iter()
            .chain(self.unread.sentence(self.kept_earlier))
            .collect()
    }

    /// [`Self::discussion_notes`] and what is to be known of the checks and the threads, for a
    /// place that says all of it at once.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = self.discussion_notes();
        if self.facts.checks_kept_from.is_some() {
            notes.push(
                "Could not read the checks from GitHub this time; showing what an earlier sync \
                 read. Sync again to retry."
                    .to_string(),
            );
        } else if self.facts.checks_read == ChecksRead::Cut {
            notes.push("Not all checks were read; the rest are on the pull request's page.".into());
        }
        if self.resolved_unknown {
            notes.push(RESOLVED_UNKNOWN.to_string());
        }
        notes
    }
}

/// Said with threads of which it is not known whether they are resolved.
pub const RESOLVED_UNKNOWN: &str = "Not known which threads are resolved: GitHub says that only \
                                    to a sync with a login.";

/// Normalized Pull Request metadata cached in `pr_cache`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestInfo {
    pub provider: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub body: String,
    pub base_ref: String,
    pub head_ref: String,
    pub state: String,
    pub checks: Vec<CiCheck>,
    pub threads: Vec<PrReviewThread>,
    pub fetched_at: DateTime<Utc>,
    /// Review summaries and conversation comments, and what of the discussion a cap cut off.
    #[serde(default)]
    pub discussion: PrDiscussion,
}

impl PullRequestInfo {
    /// The host as a reader knows it: the product's name where the provider has one, else the
    /// host of the pull request's address.
    pub fn host_name(&self) -> String {
        if self.provider.starts_with("github") {
            return "GitHub".to_string();
        }
        let host = self.url.split_once("://").map_or("", |(_, rest)| rest);
        match host.split(['/', '?', '#']).next() {
            Some(host) if !host.is_empty() => host.rsplit('@').next().unwrap_or(host).to_string(),
            _ => self.provider.clone(),
        }
    }

    /// Whether this is a pull request of the same repository as `other`, by their addresses.
    /// `false` when an address does not say.
    pub fn is_of_repository_of(&self, other: &PullRequestInfo) -> bool {
        match (RepositoryAddress::of(self), RepositoryAddress::of(other)) {
            (Some(own), Some(other)) => own.is_same(&other),
            _ => false,
        }
    }

    /// What the host says of the pull request as a whole.
    pub fn facts(&self) -> &PrFacts {
        &self.discussion.facts
    }

    /// Whether a part of it could not be read, so that [`Self::keep_unread_from`] has
    /// something to do.
    pub fn has_unread_parts(&self) -> bool {
        self.discussion.unread.any() || self.facts().checks_read == ChecksRead::Unknown
    }

    /// Takes the parts this fetch could not read from `cached`, what an earlier fetch of the
    /// same pull request read, so a failed request never replaces what was read before with
    /// nothing. Checks are kept only while the head is the commit they are of.
    pub fn keep_unread_from(&mut self, cached: Option<&PullRequestInfo>) {
        let Some(cached) = cached.filter(|c| c.number == self.number && c.url == self.url) else {
            return;
        };
        self.keep_checks_from(cached);
        let unread = self.discussion.unread.clone();
        if !unread.any() {
            return;
        }
        let mut kept = false;
        let mut kept_cut = false;
        if unread.threads && !cached.threads.is_empty() {
            self.threads = cached.threads.clone();
            self.discussion.cut.threads = cached.discussion.cut.threads;
            self.discussion.cut.long_threads = cached.discussion.cut.long_threads;
            self.discussion.cut.mcp_threads = cached.discussion.cut.mcp_threads;
            self.discussion.cut.review_comments = cached.discussion.cut.review_comments;
            self.discussion.resolved_unknown = cached.discussion.resolved_unknown;
            kept_cut |= cached.discussion.cut.threads || cached.discussion.cut.review_comments;
            kept = true;
        }
        if unread.reviews && self.discussion.facts.verdicts.is_none() {
            self.discussion.facts.verdicts = cached.discussion.facts.verdicts.clone();
        }
        if unread.reviews && !cached.discussion.reviews.is_empty() {
            self.discussion.reviews = cached.discussion.reviews.clone();
            self.discussion.cut.reviews = cached.discussion.cut.reviews;
            kept_cut |= cached.discussion.cut.reviews;
            kept = true;
        }
        if unread.conversation && !cached.discussion.conversation.is_empty() {
            self.discussion.conversation = cached.discussion.conversation.clone();
            self.discussion.cut.conversation = cached.discussion.cut.conversation;
            kept_cut |= cached.discussion.cut.conversation;
            kept = true;
        }
        // A part kept from a read without a login stopped at its page budget, not its cap.
        if kept_cut && cached.discussion.cut.anonymous {
            self.discussion.cut.anonymous = true;
        }
        self.discussion.kept_earlier = kept;
    }

    fn keep_checks_from(&mut self, cached: &PullRequestInfo) {
        let (now, then) = (self.facts(), cached.facts());
        if now.checks_read != ChecksRead::Unknown
            || now.head_sha.is_none()
            || now.head_sha != then.head_sha
        {
            return;
        }
        // One of the two requests for them may have been answered.
        let read = |check: &CiCheck| self.checks.iter().any(|c| c.name == check.name);
        let kept: Vec<CiCheck> = cached.checks.iter().filter(|c| !read(c)).cloned().collect();
        if !kept.is_empty() {
            let from = then.checks_kept_from.unwrap_or(cached.fetched_at);
            self.checks.extend(kept);
            self.discussion.facts.checks_kept_from = Some(from);
        }
    }

    /// The review summaries and conversation comments, oldest first.
    pub fn discussion_entries(&self) -> Vec<DiscussionEntry<'_>> {
        let mut entries: Vec<DiscussionEntry<'_>> = self
            .discussion
            .reviews
            .iter()
            .map(DiscussionEntry::Review)
            .chain(
                self.discussion
                    .conversation
                    .iter()
                    .map(DiscussionEntry::Comment),
            )
            .collect();
        entries.sort_by_key(|e| e.at());
        entries
    }
}

/// A pull request looked up by its number, with what is needed to fetch it for review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestLookup {
    pub info: PullRequestInfo,
    /// The commit the pull request's head is at, when the host reported it.
    pub head_sha: Option<String>,
    /// The commit of the base branch the pull request is compared with, when the host reported
    /// it. For a merged pull request this is the base from before the merge.
    pub base_sha: Option<String>,
    /// Whether the head branch lives in a fork rather than in the repository itself.
    pub head_in_fork: bool,
}

/// Single draft comment queued for explicit human-confirmed PR publication.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftPrComment {
    pub path: String,
    pub line: u32,
    pub side: DiffSide,
    pub body: String,
}

/// Explicit review publication payload (never executed without human confirmation).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishReviewRequest {
    pub pr_number: u64,
    pub verdict: ReviewVerdict,
    pub summary_body: String,
    pub comments: Vec<DraftPrComment>,
    /// The commit the line comments were written against. A review of a fetched pull request
    /// is a snapshot: when the author has pushed since, the host must anchor the comments to
    /// the commit that was read, not to the newest one. `None` leaves it to the host.
    #[serde(default)]
    pub commit_id: Option<String>,
    /// The local comments the review carries, inline or among its notes, as it says them.
    /// Once it is published, those that still say it are marked published, which locks them
    /// against edits. Never sent.
    #[serde(skip)]
    pub published: Vec<PublishedComment>,
    /// The repository of the pull request the reviewer read when they confirmed the review
    /// ([`RepositoryAddress::of`]). What is stored can be another pull request of that number
    /// by the time it is sent, and a review that does not say this is not sent. Never sent
    /// itself, nor written down.
    #[serde(skip)]
    pub repository: Option<RepositoryAddress>,
}

/// Normalized Pull Request provider boundary (GitHub REST / `gh` CLI / GitHub MCP).
pub trait PullRequestProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;

    /// Fetches the open/latest PR matching `branch_name`, if any.
    fn fetch_for_branch(&self, branch_name: &str) -> Result<Option<PullRequestInfo>>;

    /// Fetches the pull request with this number, whatever its state and wherever its head
    /// branch lives. `Ok(None)` means the repository has no such pull request.
    fn fetch_by_number(&self, number: u64) -> Result<Option<PullRequestLookup>>;

    /// Publishes an explicitly confirmed review to the PR host.
    fn publish_review(&self, request: &PublishReviewRequest) -> Result<String>;

    /// Replies to an existing PR review thread after explicit human confirmation.
    fn reply_to_thread(&self, pr_number: u64, thread_id: &str, body: &str) -> Result<String>;

    /// Resolves the review thread with the host's id `thread_id` (`resolved`), or opens it
    /// again, after explicit human confirmation. Never offered to an agent.
    fn set_thread_resolved(&self, thread_id: &str, resolved: bool) -> Result<String>;
}

pub use crate::issues::{IssueInfo, LinkedDocument};

/// Read-only issue tracker boundary (Atlassian MCP / Jira Cloud or Data Center REST, and
/// GitHub for a repository's own issue numbers).
pub trait IssueTrackerProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;

    /// Fetches normalized ticket details + linked docs for an issue key (e.g. `"PROJ-123"`).
    fn fetch_issue(&self, issue_key: &str) -> Result<Option<IssueInfo>>;
}

/// Read-only boundary to the link patterns a repository has on its host: GitHub's autolink
/// references. A host that has such patterns gets an implementation and a case in
/// [`build_link_pattern_provider`]; the settings page and the sync name the host as
/// [`Self::host_name`] says.
pub trait LinkPatternProvider: Send + Sync {
    /// The host as a reader knows it.
    fn host_name(&self) -> &'static str;

    /// The repository the patterns are read from, as a reader names it.
    fn repository(&self) -> String;

    /// Reads them all. An account the host does not show them to is an answer
    /// ([`LinkPatterns::NotShown`]), not an error.
    fn fetch_link_patterns(&self) -> Result<LinkPatterns>;
}

/// Snapshot of cached external context for the current branch session (offline-readable).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalReviewContext {
    pub pull_request: Option<PullRequestInfo>,
    /// The keys of `references`, in the same order.
    pub issue_keys: Vec<String>,
    /// Fetched details of the references that have any.
    pub issues: Vec<IssueInfo>,
    /// Every issue reference found in the branch name, the pull request and the commits,
    /// highest-priority source first, each with its link and where it was found.
    #[serde(default)]
    pub references: Vec<IssueReference>,
    /// The issue the review belongs to: the reviewer's pin, or the first reference that names
    /// it ([`IssueReference::can_be_primary`]).
    #[serde(default)]
    pub primary_issue: Option<PrimaryIssue>,
    /// The reviewer's own choice of primary issue for this session.
    #[serde(default)]
    pub issue_pin: IssuePin,
    /// Turns references in any text of this review into links.
    #[serde(skip)]
    pub links: LinkResolver,
}

/// One issue of a review as both frontends list it: the primary issue first, then the other
/// references.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueRow<'a> {
    pub key: &'a str,
    /// The link, when a pattern, the GitHub remote or a fetched issue gives one.
    pub url: Option<&'a str>,
    /// Where the key came from: "from the branch name", "pinned by you", or the sources of a
    /// related reference ("commit message, PR title").
    pub origin: String,
    pub primary: bool,
    /// The primary issue, chosen by the reviewer.
    pub pinned: bool,
    /// Found in commit messages and nowhere else: other work it stands on or mentions more
    /// often than what the review is about.
    pub in_commits: bool,
    /// Title, state and description, once sync fetched them.
    pub details: Option<&'a IssueInfo>,
}

impl ExternalReviewContext {
    /// Puts a review's context together from its parts: the references found, the reviewer's
    /// pin, and the issue details fetched before (`cached` looks one up by key). Works out
    /// the primary issue, and gives a key without a pattern the link of its fetched issue.
    pub fn assemble(
        mut links: LinkResolver,
        pull_request: Option<PullRequestInfo>,
        mut references: Vec<IssueReference>,
        issue_pin: IssuePin,
        mut cached: impl FnMut(&str) -> Option<IssueInfo>,
    ) -> Self {
        let mut keys: Vec<String> = references.iter().map(|r| r.key.clone()).collect();
        if let IssuePin::Pinned(key) = &issue_pin {
            let pinned = links.resolve_key(key).key;
            if !keys.contains(&pinned) {
                keys.push(pinned);
            }
        }
        let mut issues = Vec::new();
        for key in &keys {
            if let Some(issue) = cached(key) {
                links.remember_url(key, &issue.url);
                issues.push(issue);
            }
        }
        for reference in references.iter_mut().filter(|r| r.url.is_none()) {
            reference.url = links.resolve_key(&reference.key).url;
        }
        let primary_issue = primary_issue(&references, &issue_pin, &links);
        Self {
            pull_request,
            issue_keys: references.iter().map(|r| r.key.clone()).collect(),
            issues,
            references,
            primary_issue,
            issue_pin,
            links,
        }
    }

    /// The references a sync fetches details for, with the provider that answers for each:
    /// the primary issue first (pinned or deduced), then the others in priority order. A
    /// reference no provider knows is left out, so it takes none of the `max` places.
    pub fn fetch_plan(&self, jira_host: Option<&str>, max: usize) -> Vec<(String, IssueRoute)> {
        let mut plan: Vec<(String, IssueRoute)> = Vec::new();
        let mut add = |key: &str, kind| {
            let route = issue_route(&self.links, key, kind, jira_host);
            if route != IssueRoute::LinkOnly && !plan.iter().any(|(k, _)| k == key) {
                plan.push((key.to_string(), route));
            }
        };
        if let Some(primary) = &self.primary_issue {
            let kind = match self.references.iter().find(|r| r.key == primary.key) {
                Some(found) => found.kind,
                None => self.links.resolve_key(&primary.key).kind,
            };
            add(&primary.key, kind);
        }
        for reference in &self.references {
            add(&reference.key, reference.kind);
        }
        plan.truncate(max);
        plan
    }

    /// The issues of the review in display order: the primary issue, then every other
    /// reference in priority order.
    pub fn issue_rows(&self) -> Vec<IssueRow<'_>> {
        let mut rows = Vec::new();
        if let Some(primary) = &self.primary_issue {
            rows.push(IssueRow {
                key: &primary.key,
                url: primary.url.as_deref(),
                origin: primary.origin_label(),
                primary: true,
                pinned: primary.pinned,
                in_commits: false,
                details: self.issue(&primary.key),
            });
        }
        rows.extend(self.related_references().map(|r| IssueRow {
            key: &r.key,
            url: r.url.as_deref(),
            origin: r.sources_label(),
            primary: false,
            pinned: false,
            in_commits: r.only_in_commits(),
            details: self.issue(&r.key),
        }));
        rows
    }

    /// Fetched details of the issue with this key, if any.
    pub fn issue(&self, key: &str) -> Option<&IssueInfo> {
        self.issues
            .iter()
            .find(|i| i.display_key.eq_ignore_ascii_case(key))
    }

    /// The primary issue as one line of text: `PROJ-1234 (from the branch name) <url>`.
    pub fn primary_issue_line(&self) -> Option<String> {
        let primary = self.primary_issue.as_ref()?;
        let mut line = format!("{} ({})", primary.key, primary.origin_label());
        if let Some(url) = &primary.url {
            line.push(' ');
            line.push_str(url);
        }
        Some(line)
    }

    /// The references other than the primary issue.
    pub fn related_references(&self) -> impl Iterator<Item = &IssueReference> {
        let primary = self.primary_issue.as_ref().map(|p| p.key.as_str());
        self.references
            .iter()
            .filter(move |r| Some(r.key.as_str()) != primary)
    }
}

/// A canned review context for headless scenes and tests: a pull request, a primary issue
/// matched by a Jira pattern in the branch name, and GitHub and tracker references with and
/// without fetched details.
#[doc(hidden)]
pub fn sample_review_context() -> ExternalReviewContext {
    sample_context(
        "Closes #37. Follow-up to acme/platform#12 and PROJ-1180.\n\nThe session cookie \
         is now refreshed before the redirect.",
    )
}

/// [`sample_review_context`] with a pull request description that uses what descriptions
/// commonly hold: headings, a task list, a table, a code block, links, references, a
/// template comment, a `<details>` block and an image.
#[doc(hidden)]
pub fn sample_description_context() -> ExternalReviewContext {
    sample_context(SAMPLE_DESCRIPTION)
}

/// A canned pull request whose description holds the five kinds of alert and a quote that
/// is none, for scenes and tests.
#[doc(hidden)]
pub fn sample_alerts_context() -> ExternalReviewContext {
    sample_context(SAMPLE_ALERTS_DESCRIPTION)
}

/// [`sample_review_context`] with review threads whose first comments are Markdown, one of
/// them with an alert, for scenes and tests of how a thread's body is drawn.
#[doc(hidden)]
pub fn sample_threads_context() -> ExternalReviewContext {
    let mut context = sample_review_context();
    if let Some(pr) = &mut context.pull_request {
        let thread =
            |id: &str, path: &str, line, resolved, author: &str, body: &str| PrReviewThread {
                id: id.into(),
                path: path.into(),
                line,
                side: DiffSide::New,
                is_resolved: resolved,
                comments: vec![PrThreadComment {
                    id: format!("{id}-1"),
                    author: author.into(),
                    body: body.into(),
                    created_at: pr.fetched_at,
                    ..PrThreadComment::default()
                }],
                ..PrReviewThread::default()
            };
        pr.threads = vec![
            thread(
                "t1",
                "src/session.rs",
                Some(42),
                false,
                "reviewer",
                "Should `MAX_AGE` be a **setting**?\n\n> [!TIP]\n> A constant is fine \
                 until PROJ-1180 lands.",
            ),
            thread(
                "t2",
                "src/login.rs",
                None,
                true,
                "maintainer",
                "Done:\n\n- redirect checked\n- cookie refreshed",
            ),
        ];
    }
    context
}

/// [`sample_threads_context`] with what a reviewed pull request also holds: an outdated
/// thread, a resolved one with a reply, review summaries and conversation comments, for
/// scenes and tests of GitHub's comments next to the reviewer's own.
#[doc(hidden)]
pub fn sample_discussion_context() -> ExternalReviewContext {
    let mut context = sample_threads_context();
    if let Some(pr) = &mut context.pull_request {
        let at = |minutes: i64| pr.fetched_at - chrono::Duration::minutes(minutes);
        let comment = |id: &str, author: &str, body: &str, minutes: i64| PrThreadComment {
            id: id.into(),
            author: author.into(),
            body: body.into(),
            created_at: at(minutes),
            url: Some(format!(
                "https://github.com/acme/widgets/pull/42#discussion_{id}"
            )),
            review_id: None,
        };
        for thread in &mut pr.threads {
            thread.viewer_can_resolve = !thread.is_resolved;
            thread.viewer_can_unresolve = thread.is_resolved;
        }
        if let Some(resolved) = pr.threads.get_mut(1) {
            resolved.line = Some(12);
            resolved
                .comments
                .push(comment("t2-2", "reviewer", "Thanks, looks right now.", 30));
        }
        pr.threads.push(PrReviewThread {
            id: "t3".into(),
            path: "src/session.rs".into(),
            line: None,
            side: DiffSide::New,
            is_resolved: false,
            comments: vec![comment(
                "t3-1",
                "reviewer",
                "This `unwrap` panics on an empty cookie.",
                240,
            )],
            original_line: Some(17),
            is_outdated: true,
            viewer_can_resolve: true,
            viewer_can_unresolve: false,
            diff_hunk: Some(
                "@@ -15,3 +15,3 @@\n fn read(c: &str) {\n-    c.parse().unwrap()".into(),
            ),
            total_comments: None,
        });
        pr.discussion = PrDiscussion {
            reviews: vec![
                PrReviewSummary {
                    id: "r1".into(),
                    author: "reviewer".into(),
                    state: ReviewState::ChangesRequested,
                    body: "Close. The cookie parsing needs a look before this goes in.".into(),
                    submitted_at: at(235),
                    url: Some("https://github.com/acme/widgets/pull/42#pullrequestreview-1".into()),
                },
                PrReviewSummary {
                    id: "r2".into(),
                    author: "maintainer".into(),
                    state: ReviewState::Approved,
                    body: "**Approved** once the redirect test is green.".into(),
                    submitted_at: at(20),
                    url: Some("https://github.com/acme/widgets/pull/42#pullrequestreview-2".into()),
                },
            ],
            conversation: vec![comment(
                "c1",
                "author",
                "Rebased on `main`; the flaky test is fixed in PROJ-1180.",
                120,
            )],
            ..PrDiscussion::default()
        };
    }
    context
}

const SAMPLE_ALERTS_DESCRIPTION: &str = "\
## Summary

Closes #37. The session cookie is refreshed before the redirect.

> [!NOTE]
> The refresh happens once per request; see acme/platform#12.

> [!TIP]
> Start the review with `session.rs`.

> [!IMPORTANT]
> Deploy the migration **before** this change.

> [!WARNING]
> Sessions older than 30 days are signed out.

> [!CAUTION]
> Rolling back needs the old cookie key; see the
> [runbook](https://example.com/runbook).

> An ordinary quote stays a quote.
";

const SAMPLE_DESCRIPTION: &str = "\
<!-- Thanks for the pull request. Describe the change below. -->
## Summary

Closes #37. The session cookie is now refreshed **before** the redirect, so an expired
session asks once. Follow-up to acme/platform#12 and PROJ-1180; background in the
[design note](https://example.com/design/sessions).

## Checklist

- [x] Refresh the cookie before redirecting
- [x] Decode the `state` parameter as UTF-8
- [ ] Remove the legacy `/login/loop` route

## Behaviour

| Case | Before | After |
|:-----|:------:|------:|
| Fresh session | 1 redirect | 1 redirect |
| Expired session | loops | 1 redirect |

```rust
fn redirect_target(session: &Session) -> Option<Url> {
    session.refresh()?;
    session.return_to()
}
```

> Reviewers: start with `session.rs`.

<details>
<summary>How to test</summary>

Sign in with an expired cookie and open https://staging.example.com/account.

</details>

![Login screen after the fix](https://github.com/user-attachments/assets/login-after.png)
";

fn sample_context(description: &str) -> ExternalReviewContext {
    use crate::references::collect_references;

    let now = Utc::now();
    let links = LinkResolver::new(
        vec![Autolink {
            key_prefix: "PROJ-".into(),
            url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
            is_alphanumeric: false,
        }],
        Some(GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "widgets".into(),
        }),
    );
    let pull_request = PullRequestInfo {
        provider: "github".into(),
        number: 42,
        url: "https://github.com/acme/widgets/pull/42".into(),
        title: "PROJ-1234: Fix login redirect loop".into(),
        body: description.into(),
        base_ref: "main".into(),
        head_ref: "feature/proj-1234-fix-login".into(),
        state: "open".into(),
        checks: vec![CiCheck {
            name: "cargo test".into(),
            status: "completed".into(),
            conclusion: Some("success".into()),
            details_url: None,
            ..Default::default()
        }],
        threads: Vec::new(),
        fetched_at: now,
        discussion: PrDiscussion::default(),
    };
    let references = collect_references(
        &links,
        "feature/proj-1234-fix-login",
        Some(&pull_request.title),
        Some(&pull_request.body),
        &[
            ("PROJ-1234: stop the redirect loop", "Refs: PROJ-1180"),
            ("Decode the UTF-8 state parameter", "Fixes #37"),
        ],
        Some(pull_request.number),
    );
    let fetched = [
        IssueInfo {
            description_md: "Users land back on the login page after signing in.".into(),
            acceptance_criteria_md: Some(
                "- Signing in ends on the page the user asked for\n- An expired session asks once"
                    .into(),
            ),
            fetched_at: now,
            ..IssueInfo::new(
                crate::issues::IssueId::jira("jira.example.com", "PROJ-1234"),
                "PROJ-1234",
                "atlassian-mcp",
                "https://jira.example.com/browse/PROJ-1234",
                "Login redirects forever after SSO",
                crate::issues::state::jira_state(Some("indeterminate"), "In Progress", None),
            )
        },
        IssueInfo {
            fetched_at: now,
            ..IssueInfo::new(
                crate::issues::IssueId::github("github.com", "acme/widgets", 37),
                "#37",
                "github",
                "https://github.com/acme/widgets/issues/37",
                "Redirect loop on an expired session",
                crate::issues::state::github_issue_state("open", None),
            )
        },
    ];
    ExternalReviewContext::assemble(
        links,
        Some(pull_request),
        references,
        IssuePin::Auto,
        |key| fetched.iter().find(|i| i.display_key == key).cloned(),
    )
}

/// Result returned by [`crate::ReviewWorkspace::sync_external_context`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    pub context: ExternalReviewContext,
    pub warnings: Vec<String>,
    /// How asking for the pull request ended.
    #[serde(skip)]
    pub host: crate::overview::HostState,
    /// The issues whose details could not be read, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<crate::overview::SyncFailure>,
}

/// Whether a publish sends `comment`: it is `Open` and has not gone out in an earlier review.
/// A comment recorded as published still says what was sent (an edit is refused from then
/// on, and one edited while its review was on its way is not recorded), so sending it again
/// would only repeat it on GitHub.
pub fn publish_sends(comment: &ReviewComment) -> bool {
    comment.state == CommentState::Open && comment.github_comment_id.is_none()
}

/// The verdict the publish dialog opens with, and why. Only the comments a publish sends
/// count ([`publish_sends`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublishDefaults {
    pub verdict: ReviewVerdict,
    /// How many of the comments to publish block.
    pub blocking: usize,
    /// How many comments the publish sends, inline and in the summary.
    pub sending: usize,
    /// How many open comments are left out because an earlier review sent them.
    pub already_published: usize,
}

impl PublishDefaults {
    /// `Request Changes` when a comment to publish blocks, else `Comment`.
    pub fn for_comments(comments: &[ReviewComment]) -> Self {
        let sent: Vec<&ReviewComment> = comments.iter().filter(|c| publish_sends(c)).collect();
        let blocking = sent.iter().filter(|c| c.blocking).count();
        let already_published = comments
            .iter()
            .filter(|c| c.state == CommentState::Open && c.github_comment_id.is_some())
            .count();
        let verdict = if blocking > 0 {
            ReviewVerdict::RequestChanges
        } else {
            ReviewVerdict::Comment
        };
        Self {
            verdict,
            blocking,
            sending: sent.len(),
            already_published,
        }
    }

    /// What the dialog says the review carries, given how many of the comments it sends are
    /// inline (the rest go into the summary as notes).
    pub fn sending_line(&self, inline: usize) -> String {
        let left_out = match self.already_published {
            0 => String::new(),
            1 => " 1 open comment is on GitHub already and is not sent again.".to_string(),
            n => format!(" {n} open comments are on GitHub already and are not sent again."),
        };
        if self.sending == 0 {
            return format!("No comments to send: only the verdict and the summary.{left_out}");
        }
        let notes = self.sending.saturating_sub(inline);
        let count = |n: usize, one: &str, many: &str| {
            if n == 1 {
                format!("1 {one}")
            } else {
                format!("{n} {many}")
            }
        };
        let parts = match (inline, notes) {
            (i, 0) => count(i, "inline comment", "inline comments"),
            (0, n) => count(n, "note in the summary", "notes in the summary"),
            (i, n) => format!(
                "{} and {}",
                count(i, "inline comment", "inline comments"),
                count(n, "note in the summary", "notes in the summary")
            ),
        };
        format!("Sends {parts}.{left_out}")
    }

    /// Why the dialog chose its verdict: `2 blocking comments`. `None` without one.
    pub fn reason(&self) -> Option<String> {
        (self.blocking > 0).then(|| blocking_comments(self.blocking))
    }

    /// The warning the dialog shows while `verdict` approves a review with blocking comments
    /// among those it publishes. `None` otherwise.
    pub fn warning(&self, verdict: ReviewVerdict) -> Option<String> {
        (verdict == ReviewVerdict::Approve && self.blocking > 0)
            .then(|| format!("Approving with {} open.", blocking_comments(self.blocking)))
    }
}

fn blocking_comments(n: usize) -> String {
    if n == 1 {
        "1 blocking comment".to_string()
    } else {
        format!("{n} blocking comments")
    }
}

/// Whether `comment` is on a line of a file the pull request does not change, so that it is
/// written into the summary.
pub fn goes_outside(comment: &ReviewComment, not_in_pr: &BTreeSet<String>) -> bool {
    matches!(comment.anchor_kind, AnchorKind::Line | AnchorKind::Range)
        && comment.start_line.is_some_and(|line| line > 0)
        && comment
            .path
            .as_ref()
            .is_some_and(|path| not_in_pr.contains(path))
}

/// What both apps say before a review is sent when comments of it are not in the diff of the
/// pull request ([`goes_outside`]); `None` when all are.
pub fn outside_sentence(
    comments: &[ReviewComment],
    not_in_pr: &BTreeSet<String>,
) -> Option<String> {
    let places: Vec<String> = comments
        .iter()
        .filter(|c| publish_sends(c) && goes_outside(c, not_in_pr))
        .map(location_label)
        .collect();
    let (first, more) = places.split_first()?;
    Some(match more.len() {
        0 => format!(
            "The pull request does not change the file of {first}: that comment goes into the \
             summary, with its place."
        ),
        n => format!(
            "The pull request does not change the files of {first} and {n} more: those comments \
             go into the summary, with their places."
        ),
    })
}

/// Why a review that was confirmed is not sent: `now`, what would go out, is not `shown`, what
/// the reviewer read when they confirmed it. A comment can have been written, edited or
/// resolved in between, by another window or program. `None` when it is the same. Both are
/// built with the same words and verdict, those of the dialog.
pub fn changed_since_shown(
    shown: &PublishReviewRequest,
    now: &PublishReviewRequest,
) -> Option<String> {
    if shown.repository != now.repository {
        return Some(other_pull_request(
            shown.pr_number,
            shown.repository.as_ref(),
            now.repository.as_ref(),
        ));
    }
    (shown != now).then(|| comments_changed(shown.published.len(), now.published.len()))
}

/// Why `request` is not sent when `stored`, the comments of its review as they are at this
/// moment, are not the ones it carries: one was written, edited, resolved, deleted or sent
/// since, by any program. `None` when they are the same.
pub fn changed_since_confirmed(
    request: &PublishReviewRequest,
    stored: &[ReviewComment],
) -> Option<String> {
    let now: Vec<PublishedComment> = stored
        .iter()
        .filter(|c| publish_sends(c))
        .map(PublishedComment::from)
        .collect();
    (now != request.published).then(|| comments_changed(request.published.len(), now.len()))
}

/// Why `request` is not sent from the review whose pull request is `own`, by its number, and
/// `stored`, as it was read last: it was confirmed for another one, or for one that is not
/// known. `None` when it is the same.
pub fn not_of_this_review(
    request: &PublishReviewRequest,
    own: Option<u64>,
    stored: Option<&PullRequestInfo>,
) -> Option<String> {
    let asked = request.pr_number;
    match own {
        Some(own) if own == asked => {}
        Some(own) => {
            return Some(format!(
                "Nothing was sent: this is the review of PR #{own} now, not of PR #{asked}."
            ));
        }
        None => {
            return Some(format!(
                "Nothing was sent: no pull request is known for this review, so it cannot be \
                 told that PR #{asked} is its own. Sync with GitHub, then send."
            ));
        }
    }
    let stored = stored.filter(|pr| pr.number == asked);
    let (confirmed, now) = (
        request.repository.as_ref(),
        stored.and_then(RepositoryAddress::of),
    );
    let same = confirmed
        .zip(now.as_ref())
        .is_some_and(|(confirmed, now)| confirmed.is_same(now));
    (!same).then(|| other_pull_request(asked, confirmed, now.as_ref()))
}

/// Why the dialog or form of a review of PR `number` in `repository` does not stay open, when
/// `now`, the pull request of the review on screen, is another one. `None` when it is the same.
pub fn belongs_to_another(
    number: u64,
    repository: Option<&RepositoryAddress>,
    now: Option<&PullRequestInfo>,
) -> Option<String> {
    let same_number = now.is_some_and(|pr| pr.number == number);
    let address = now.and_then(RepositoryAddress::of);
    match (repository, &address) {
        (Some(own), Some(now)) if same_number => {
            (!own.is_same(now)).then(|| format!("this review belongs to PR #{number} of {now} now"))
        }
        (None, None) if same_number => None,
        _ => Some("this review belongs to another pull request now".to_string()),
    }
}

/// The sentence for a review of PR `number` that was confirmed for `confirmed`, where the
/// pull request of its review is of `now`.
fn other_pull_request(
    number: u64,
    confirmed: Option<&RepositoryAddress>,
    now: Option<&RepositoryAddress>,
) -> String {
    match (confirmed, now) {
        (Some(confirmed), Some(now)) => format!(
            "Nothing was sent: the review was confirmed for PR #{number} of {confirmed}, and it \
             belongs to PR #{number} of {now} now. Look once more, then send."
        ),
        _ => format!(
            "Nothing was sent: it is not known which repository PR #{number} is of. Sync with \
             GitHub, then send."
        ),
    }
}

/// Why nothing is written to pull request `number` in `sent_to`, the repository the requests
/// go to: `stored`, the pull request as it was read, is not of that repository, or does not say
/// which one it is of. `None` when it is. A number alone says nothing: a remote can lead to
/// another repository by now, whose pull request of that number is somebody else's.
/// `ssh_host` is the host of `sent_to` when only an SSH remote says it: that can be a name of
/// the user's SSH configuration.
pub(crate) fn not_where_it_was_read(
    number: u64,
    stored: Option<&PullRequestInfo>,
    sent_to: &RepositoryAddress,
    ssh_host: Option<&str>,
) -> Option<String> {
    let read_from = stored
        .filter(|pr| pr.number == number)
        .and_then(RepositoryAddress::of);
    let Some(read_from) = read_from else {
        return Some(other_pull_request(number, None, None));
    };
    if read_from.is_same(sent_to) {
        return None;
    }
    let host = read_from.host();
    if let Some(ssh_host) = ssh_host.filter(|ssh| !ssh.eq_ignore_ascii_case(host)) {
        // Another address would take the remote away from the key that name stands for.
        return Some(format!(
            "Nothing was sent: PR #{number} was read from {read_from}, and the Git remote leads \
             to {sent_to}. If {ssh_host} is a name for {host} in your SSH configuration, leave \
             the remote as it is and set `[github] host = \"{host}\"`; if the repository was \
             moved to {sent_to}, sync. Then send."
        ));
    }
    Some(format!(
        "Nothing was sent: PR #{number} was read from {read_from}, and the Git remote leads to \
         {sent_to}. If the repository was renamed to {read_from}, give the remote that address \
         (git remote set-url); if it was renamed to {sent_to}, sync. Then send."
    ))
}

/// What there is to say when `remote`, through which pull request `number` was fetched, has no
/// address in the repository any more.
pub(crate) fn remote_is_gone(number: u64, remote: &str) -> String {
    format!(
        "PR #{number} was fetched through the Git remote {remote}, which this repository does \
         not have now. Restore it (git remote rename, or git remote add), or open the pull \
         request again."
    )
}

/// Why what a sync read of a pull request that was fetched for review is not kept: `read` is
/// of another repository than `stored`, the one under review, and not at the commit under
/// review (`same_head`), which a pull request keeps when its repository is renamed.
pub(crate) fn not_the_fetched_one(
    stored: Option<&PullRequestInfo>,
    read: &PullRequestInfo,
    same_head: bool,
) -> Option<String> {
    let stored = stored.filter(|stored| !same_head && !read.is_of_repository_of(stored))?;
    let named = |pr: &PullRequestInfo| {
        RepositoryAddress::of(pr).map_or_else(
            || "a repository its address does not name".to_string(),
            |address| address.to_string(),
        )
    };
    Some(format!(
        "The Git remote leads to {} now, and PR #{} there is not the one under review, which is \
         of {}. Nothing was changed. Check the address of the remote, then open the pull \
         request again.",
        named(read),
        read.number,
        named(stored)
    ))
}

/// What the question about unsaved text calls the words of a review that is on its way, and of
/// one that did not get there.
pub const REVIEW_ON_ITS_WAY: &str = "The summary of the review that is still being sent";
pub const REVIEW_NOT_SENT: &str = "The summary of a review that was not sent";

fn comments_changed(before: usize, now: usize) -> String {
    let counts = if before == now {
        String::new()
    } else {
        format!(" ({now} to send now, {before} before)")
    };
    format!("Nothing was sent: the comments have changed{counts}. Look once more, then send.")
}

/// Builds a [`PublishReviewRequest`] from the local comments a publish sends
/// ([`publish_sends`]: open, and not sent by an earlier review), converting line/range
/// comments into inline PR comments and rolling file/branch comments into the review summary.
/// Each body is written with its label in front (`nit: trailing space`), with a
/// `(blocking)` or `(non-blocking)` decoration where the comment differs from its label's
/// default in `labels`. It is sent only once it says which pull request it was confirmed for
/// ([`PublishReviewRequest::confirmed_for`]).
///
/// A host takes a review whole or not at all, and refuses it for one comment on a file the pull
/// request does not change. A line comment on one of the paths in `not_in_pr`
/// ([`ReviewProgressSummary::commented_outside`](crate::ReviewProgressSummary)) is therefore
/// one of the notes too, with the place it is about.
pub fn build_publish_request_from_comments(
    pr_number: u64,
    verdict: ReviewVerdict,
    summary_body: &str,
    local_comments: &[ReviewComment],
    labels: &LabelSet,
    not_in_pr: &BTreeSet<String>,
) -> PublishReviewRequest {
    let mut inline = Vec::new();
    let mut general_notes = Vec::new();
    let mut published = Vec::new();

    for c in local_comments {
        if !publish_sends(c) {
            continue;
        }
        published.push(PublishedComment::from(c));
        let tagged_body = labels.written(&c.label, c.blocking, &c.body);
        if goes_outside(c, not_in_pr) {
            general_notes.push(format!("- `{}`: {tagged_body}", location_label(c)));
            continue;
        }
        match (c.anchor_kind, c.path.as_deref(), c.start_line) {
            (AnchorKind::Line | AnchorKind::Range, Some(path), Some(line)) if line > 0 => {
                inline.push(DraftPrComment {
                    path: path.to_string(),
                    line,
                    side: c.side,
                    body: tagged_body,
                });
            }
            (_, Some(path), _) => {
                general_notes.push(format!("- `{path}`: {tagged_body}"));
            }
            _ => {
                general_notes.push(format!("- {tagged_body}"));
            }
        }
    }

    let mut full_summary = summary_body.trim().to_string();
    if !general_notes.is_empty() {
        if !full_summary.is_empty() {
            full_summary.push_str("\n\n");
        }
        full_summary.push_str("### Review Notes\n");
        full_summary.push_str(&general_notes.join("\n"));
    }

    PublishReviewRequest {
        pr_number,
        verdict,
        summary_body: full_summary,
        comments: inline,
        commit_id: None,
        published,
        repository: None,
    }
}

impl PublishReviewRequest {
    /// The review as it is confirmed for `pull_request`, the one the reviewer reads.
    pub fn confirmed_for(mut self, pull_request: &PullRequestInfo) -> Self {
        self.repository = RepositoryAddress::of(pull_request);
        self
    }
}

/// The repository a provider for `remote_url` sends its requests to: the one the URL names, at
/// `[github] host` when that is set.
pub(crate) fn github_repo_asked(remote_url: &str, config: &AppConfig) -> Result<GitHubRepoRef> {
    let repo = parse_github_remote(remote_url).ok_or_else(|| {
        CoreError::Config(format!(
            "cannot parse GitHub owner/repo from Git remote '{remote_url}'"
        ))
    })?;
    Ok(repo.at_configured_host(&config.github))
}

/// Constructs the configured GitHub [`PullRequestProvider`] for a repository remote URL.
/// `repository` is the repository under review: an MCP server started over stdio is started
/// outside it ([`crate::mcp_client::McpClient::connect`]).
pub fn build_github_provider(
    remote_url: &str,
    config: &AppConfig,
    repository: &Path,
) -> Result<Box<dyn PullRequestProvider>> {
    let repo = github_repo_asked(remote_url, config)?;

    match config.github.backend {
        GitHubBackend::GhCliOrRest => Ok(Box::new(GitHubRestProvider::from_config(
            repo,
            &config.github,
        )?)),
        GitHubBackend::Mcp => {
            let server_name = config.github.mcp_server.as_deref().unwrap_or("github");
            let server_cfg = config.mcp_servers.get(server_name).ok_or_else(|| {
                CoreError::Config(format!(
                    "GitHub MCP backend selected, but `[mcp_servers.{server_name}]` is missing in config.toml"
                ))
            })?;
            Ok(Box::new(GitHubMcpProvider::new(
                repo,
                server_cfg.clone(),
                repository,
            )))
        }
    }
}

/// The GitHub repository a remote URL names, when the remote is on GitHub: github.com, a
/// `github.` host, or the host configured as `[github] host`.
pub fn github_repo_for_remote(
    remote_url: &str,
    configured_host: Option<&str>,
) -> Option<GitHubRepoRef> {
    let repo = parse_github_remote(remote_url)?;
    is_github_host(&repo.host, configured_host).then_some(repo)
}

/// Constructs the provider that reads details of the repository's own `#N` references, or
/// `Ok(None)` when the GitHub backend is an MCP server (a number then stays a plain link).
pub fn build_github_issue_provider(
    remote_url: &str,
    config: &AppConfig,
) -> Result<Option<Box<dyn IssueTrackerProvider>>> {
    if config.github.backend != GitHubBackend::GhCliOrRest {
        return Ok(None);
    }
    let Some(repo) = parse_github_remote(remote_url) else {
        return Ok(None);
    };
    Ok(Some(Box::new(GitHubIssueProvider(
        GitHubRestProvider::from_config(repo, &config.github)?,
    ))))
}

/// What the link patterns of the repository a remote URL names are kept under. `None` for a
/// remote that names no host, such as a folder.
pub fn hosted_repository(remote_url: &str) -> Option<HostedRepository> {
    let repo = parse_github_remote(remote_url)?;
    let host = match repo.host.as_str() {
        // GitHub's SSH server for networks that let only the port of HTTPS through.
        "ssh.github.com" => "github.com".to_string(),
        _ => repo.host,
    };
    Some(HostedRepository {
        host,
        path: format!("{}/{}", repo.owner, repo.repo),
    })
}

/// The host of `remote_url` and the repository there as [`LinkPatternProvider`] names them, or
/// `None` when GlintDiff reads no patterns from there. Asks nobody and needs no login.
pub fn link_pattern_host(
    remote_url: &str,
    config: &AppConfig,
    is_github: bool,
) -> Option<(&'static str, String)> {
    let is_offered =
        is_github || github_repo_for_remote(remote_url, config.github.host.as_deref()).is_some();
    let of = hosted_repository(remote_url).filter(|_| is_offered)?;
    let shown_as = github_repo_asked(remote_url, config).map_or(of.path, |repo| {
        RepositoryAddress::asked(&repo, remote_url).short_name()
    });
    Some(("GitHub", shown_as))
}

/// The provider that reads the link patterns the repository of `remote_url` has on its host, or
/// `Ok(None)` when GlintDiff reads none from there. Credentials go to GitHub only:
/// `is_github` says that the remote's host has answered as GitHub before, which its name alone
/// may not give away.
pub fn build_link_pattern_provider(
    remote_url: &str,
    config: &AppConfig,
    is_github: bool,
) -> Result<Option<Box<dyn LinkPatternProvider>>> {
    let named = github_repo_for_remote(remote_url, config.github.host.as_deref());
    let Some(repo) = named.or_else(|| parse_github_remote(remote_url).filter(|_| is_github)) else {
        return Ok(None);
    };
    let shown_as =
        RepositoryAddress::asked(&github_repo_asked(remote_url, config)?, remote_url).short_name();
    Ok(Some(match config.github.backend {
        GitHubBackend::GhCliOrRest => Box::new(GitHubLinkPatterns {
            provider: GitHubRestProvider::from_config(repo, &config.github)?,
            shown_as,
        }),
        GitHubBackend::Mcp => Box::new(GitHubMcpLinkPatterns { shown_as }),
    }))
}

/// Reads the autolink references of the GitHub repository a remote URL names, with the
/// credentials of the GitHub provider (`gh auth token`, `GITHUB_TOKEN`, or `[github]
/// token_env`). This is a network request and runs only when the user asks for an import.
pub fn fetch_github_autolinks(
    remote_url: &str,
    config: &AppConfig,
) -> Result<(GitHubRepoRef, Vec<Autolink>)> {
    // Credentials go to GitHub only: a remote on another host is refused before any request.
    let repo =
        github_repo_for_remote(remote_url, config.github.host.as_deref()).ok_or_else(|| {
            CoreError::AutolinkImport {
                reason: format!(
                    "the Git remote '{remote_url}' is not on GitHub (github.com, a github.* \
                     host, or the GitHub host set for the GitHub provider), so there are no \
                     autolinks to import from it"
                ),
                cli_hint: "add patterns with `glintdiff autolink add`, or import a saved list \
                           with `glintdiff autolink import <FILE>`"
                    .into(),
            }
        })?;
    let provider = GitHubRestProvider::from_config(repo.clone(), &config.github)?;
    Ok((repo, provider.fetch_autolinks()?))
}

/// Constructs the configured Atlassian [`IssueTrackerProvider`], returning `Ok(None)` when
/// neither an Atlassian MCP server nor Jira REST settings are configured. `repository` is the
/// repository under review, as for [`build_github_provider`].
pub fn build_atlassian_provider(
    config: &AppConfig,
    repository: &Path,
) -> Result<Option<Box<dyn IssueTrackerProvider>>> {
    match config.atlassian.backend {
        AtlassianBackend::Mcp => {
            let server_name = config
                .atlassian
                .mcp_server
                .as_deref()
                .unwrap_or("atlassian");
            if let Some(server_cfg) = config.mcp_servers.get(server_name) {
                return Ok(Some(Box::new(AtlassianMcpProvider::new(
                    server_cfg.clone(),
                    config.atlassian.base_url.clone(),
                    repository,
                ))));
            }
            // Fall back to direct Jira REST automatically if base_url is configured.
            if config.atlassian.base_url.is_some() {
                return Ok(Some(Box::new(JiraRestProvider::from_config(
                    &config.atlassian,
                )?)));
            }
            Ok(None)
        }
        AtlassianBackend::Rest => {
            if config.atlassian.base_url.is_none() {
                return Ok(None);
            }
            Ok(Some(Box::new(JiraRestProvider::from_config(
                &config.atlassian,
            )?)))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pull_request_names_its_host_by_product_or_by_address() {
        let of = |provider: &str, url: &str| {
            PullRequestInfo {
                provider: provider.into(),
                url: url.into(),
                ..PullRequestInfo::default()
            }
            .host_name()
        };
        for provider in ["github", "github-mcp"] {
            assert_eq!(of(provider, "https://git.example.com/a/b/pull/7"), "GitHub");
        }
        let url = "https://code.example.com/a/b/-/merge_requests/7";
        assert_eq!(of("other", url), "code.example.com");
        assert_eq!(
            of("other", "https://me@code.example.com?x"),
            "code.example.com"
        );
        assert_eq!(of("other", ""), "other");
    }

    #[test]
    fn what_a_cap_cut_off_is_said_in_one_sentence() {
        assert_eq!(DiscussionCut::default().sentence(), None);
        let one = DiscussionCut {
            threads: true,
            ..DiscussionCut::default()
        };
        assert_eq!(
            one.sentence().unwrap(),
            "Showing only the first 1000 review threads; the rest are on the pull request's page."
        );
        let all = DiscussionCut {
            threads: true,
            long_threads: 2,
            reviews: true,
            conversation: true,
            ..DiscussionCut::default()
        };
        assert_eq!(
            all.sentence().unwrap(),
            "Showing only the first 1000 review threads, the first 500 comments of 2 threads, \
             the first 500 reviews and the first 500 conversation comments; the rest are on \
             the pull request's page."
        );
    }

    #[test]
    fn review_comments_cut_over_rest_are_said_as_comments_not_threads() {
        let rest = DiscussionCut {
            review_comments: true,
            ..DiscussionCut::default()
        };
        assert_eq!(
            rest.sentence().unwrap(),
            "Showing only the first 5000 review comments; the rest are on the pull request's \
             page."
        );
    }

    #[test]
    fn a_part_kept_from_a_read_without_a_login_is_said_as_one() {
        let mut earlier = PullRequestInfo {
            number: 7,
            url: "https://github.com/acme/app/pull/7".into(),
            threads: vec![PrReviewThread::default()],
            ..PullRequestInfo::default()
        };
        earlier.discussion.cut.review_comments = true;
        earlier.discussion.cut.anonymous = true;
        let mut now = PullRequestInfo {
            number: 7,
            url: earlier.url.clone(),
            ..PullRequestInfo::default()
        };
        now.discussion.unread.threads = true;
        now.keep_unread_from(Some(&earlier));
        let said = now.discussion.cut.sentence().unwrap();
        assert!(said.contains("without a GitHub login"), "{said}");
        assert!(!said.contains("5000"), "{said}");
    }

    #[test]
    fn the_mcp_server_and_an_anonymous_read_say_what_they_left_out() {
        let mcp = DiscussionCut {
            mcp_threads: true,
            ..DiscussionCut::default()
        };
        assert_eq!(
            mcp.sentence().unwrap(),
            "Showing only the review threads the GitHub MCP server returned; the rest are on \
             the pull request's page."
        );
        let anonymous = DiscussionCut {
            threads: true,
            anonymous: true,
            ..DiscussionCut::default()
        };
        assert!(
            anonymous
                .sentence()
                .unwrap()
                .contains("without a GitHub login")
        );
        assert!(!anonymous.sentence().unwrap().contains("1000"));
    }

    #[test]
    fn a_part_that_could_not_be_read_keeps_what_was_read_before() {
        let cached = sample_discussion_context().pull_request.unwrap();
        let mut fetched = cached.clone();
        fetched.threads.clear();
        fetched.discussion.reviews.clear();
        fetched.discussion.unread.threads = true;
        fetched.discussion.unread.reviews = true;
        fetched.keep_unread_from(Some(&cached));
        assert_eq!(fetched.threads, cached.threads);
        assert_eq!(fetched.discussion.reviews, cached.discussion.reviews);
        assert!(fetched.discussion.kept_earlier);
        assert_eq!(
            fetched.discussion.notes(),
            [
                "Could not read the review threads and the review summaries from GitHub this \
              time; showing what an earlier sync read. Sync again to retry."
            ]
        );

        // Another pull request's cache is not this one's.
        let mut other = cached.clone();
        other.number = 7;
        other.url = "https://github.com/acme/widgets/pull/7".into();
        let mut fetched = cached.clone();
        fetched.threads.clear();
        fetched.discussion.unread.threads = true;
        fetched.keep_unread_from(Some(&other));
        assert!(fetched.threads.is_empty());
        assert_eq!(
            fetched.discussion.notes(),
            ["Could not read the review threads from GitHub. Sync again to retry."]
        );
    }

    #[test]
    fn the_discussion_is_in_time_order() {
        let pr = sample_discussion_context().pull_request.unwrap();
        let authors: Vec<(&str, &str)> = pr
            .discussion_entries()
            .iter()
            .map(|e| (e.author(), e.phrase()))
            .collect();
        assert_eq!(
            authors,
            [
                ("reviewer", "requested changes"),
                ("author", "commented"),
                ("maintainer", "approved"),
            ]
        );
    }

    use super::*;
    use crate::comment_labels::{CustomLabel, LabelIcon, LabelSet};

    #[test]
    fn a_sync_fetches_the_primary_issue_first_and_skips_what_no_provider_knows() {
        use crate::references::{IssueRoute::*, primary_issue};
        let mut ctx = sample_review_context();
        let jira = Some("jira.example.com");
        // `acme/platform#12` is another repository's: a link only, and it takes no place.
        assert_eq!(
            ctx.fetch_plan(jira, 20),
            vec![
                ("PROJ-1234".to_string(), Atlassian),
                ("#37".to_string(), GitHub),
                ("PROJ-1180".to_string(), Atlassian),
            ]
        );
        // The pinned issue comes first, even one that was found last or nowhere.
        for (pin, first) in [("PROJ-1180", "PROJ-1180"), ("proj-77", "PROJ-77")] {
            ctx.issue_pin = IssuePin::Pinned(pin.into());
            ctx.primary_issue = primary_issue(&ctx.references, &ctx.issue_pin, &ctx.links);
            let plan = ctx.fetch_plan(jira, 2);
            assert_eq!(plan.len(), 2);
            assert_eq!(plan[0], (first.to_string(), Atlassian), "{pin}");
        }
        // With Jira on another host the patterns are links only.
        ctx.issue_pin = IssuePin::Auto;
        ctx.primary_issue = primary_issue(&ctx.references, &ctx.issue_pin, &ctx.links);
        assert_eq!(
            ctx.fetch_plan(Some("other.example.com"), 20),
            vec![("#37".to_string(), GitHub)]
        );
    }

    #[test]
    fn autolinks_are_never_requested_from_a_host_that_is_not_github() {
        let config = AppConfig::default();
        for remote in [
            "https://gitlab.com/acme/widgets.git",
            "git@bitbucket.org:acme/widgets.git",
            "https://git.corp.example.com/acme/widgets.git",
        ] {
            // Refused before a provider is built: no token is resolved, no request is sent.
            let err = fetch_github_autolinks(remote, &config)
                .unwrap_err()
                .to_string();
            assert!(err.contains("is not on GitHub"), "{remote}: {err}");
            assert!(err.contains("glintdiff autolink import <FILE>"), "{err}");
        }
        assert!(github_repo_for_remote("git@github.com:acme/widgets.git", None).is_some());
        assert!(
            github_repo_for_remote(
                "https://git.corp.example.com/acme/widgets.git",
                Some("git.corp.example.com")
            )
            .is_some()
        );
    }

    #[test]
    fn the_sample_context_lists_the_primary_issue_first() {
        let ctx = sample_review_context();
        let rows = ctx.issue_rows();
        let shown: Vec<(&str, bool, &str, bool)> = rows
            .iter()
            .map(|r| (r.key, r.primary, r.origin.as_str(), r.details.is_some()))
            .collect();
        assert_eq!(
            shown,
            vec![
                ("PROJ-1234", true, "from the branch name", true),
                ("#37", false, "PR description, commit message", true),
                ("acme/platform#12", false, "PR description", false),
                ("PROJ-1180", false, "PR description, commit message", false),
            ]
        );
        assert!(rows.iter().all(|r| r.url.is_some()));
        assert_eq!(
            ctx.primary_issue_line().as_deref(),
            Some("PROJ-1234 (from the branch name) https://jira.example.com/browse/PROJ-1234")
        );
        assert!(!ctx.issue("#37").unwrap().is_pull_request());
        // The review's own pull request number is not one of its issues.
        assert!(!ctx.issue_keys.contains(&"#42".to_string()));
    }

    #[test]
    fn builds_publish_request_separating_inline_and_general_comments() {
        let now = Utc::now();
        let comments = vec![
            ReviewComment {
                id: 1,
                session_id: 1,
                path: Some("src/lib.rs".into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(12),
                end_line: Some(12),
                hunk_hash: None,
                label: "blocker".into(),
                blocking: true,
                state: CommentState::Open,
                body: "Avoid unwrap here".into(),
                snippet: None,
                github_comment_id: None,
                created_at: now,
                updated_at: now,
                edited_at: None,
                fold: Default::default(),
                replies: Vec::new(),
            },
            ReviewComment {
                id: 2,
                session_id: 1,
                path: Some("README.md".into()),
                anchor_kind: AnchorKind::File,
                side: DiffSide::New,
                start_line: None,
                end_line: None,
                hunk_hash: None,
                label: "nit".into(),
                blocking: false,
                state: CommentState::Open,
                body: "Add usage note".into(),
                snippet: None,
                github_comment_id: None,
                created_at: now,
                edited_at: None,
                fold: Default::default(),
                updated_at: now,
                replies: Vec::new(),
            },
            ReviewComment {
                id: 3,
                session_id: 1,
                path: Some("src/lib.rs".into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(5),
                end_line: Some(5),
                hunk_hash: None,
                label: "change".into(),
                blocking: false,
                state: CommentState::Resolved,
                body: "Already resolved".into(),
                snippet: None,
                github_comment_id: None,
                edited_at: None,
                fold: Default::default(),
                created_at: now,
                updated_at: now,
                replies: Vec::new(),
            },
        ];

        let req = build_publish_request_from_comments(
            42,
            ReviewVerdict::RequestChanges,
            "Overall looking good.",
            &comments,
            &LabelSet::system(),
            &BTreeSet::new(),
        );
        assert_eq!(req.pr_number, 42);
        // Every open comment it carries, inline or among the notes, is locked once published.
        let ids: Vec<i64> = req.published.iter().map(|c| c.id).collect();
        assert_eq!(ids, [1, 2]);
        assert!(!serde_json::to_string(&req).unwrap().contains("published"));
        assert_eq!(req.comments.len(), 1);
        assert_eq!(req.comments[0].line, 12);
        assert_eq!(req.comments[0].body, "blocker: Avoid unwrap here");
        assert!(req.summary_body.contains("Overall looking good."));
        assert!(
            req.summary_body
                .contains("- `README.md`: nit: Add usage note")
        );
        assert!(!req.summary_body.contains("Already resolved"));
    }

    fn line_comment(id: i64, label: &str, blocking: bool, state: CommentState) -> ReviewComment {
        let now = Utc::now();
        ReviewComment {
            id,
            session_id: 1,
            path: Some("src/lib.rs".into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(id as u32),
            end_line: Some(id as u32),
            hunk_hash: None,
            label: label.into(),
            blocking,
            state,
            body: format!("body {id}"),
            snippet: None,
            edited_at: None,
            fold: Default::default(),
            github_comment_id: None,
            created_at: now,
            updated_at: now,
            replies: Vec::new(),
        }
    }

    #[test]
    fn a_published_body_carries_a_decoration_only_where_blocking_differs_from_the_default() {
        let labels = LabelSet::with_custom([CustomLabel {
            name: "security".into(),
            icon: LabelIcon::Flag,
            blocking: true,
        }]);
        let comments = [
            line_comment(1, "blocker", false, CommentState::Open),
            line_comment(2, "change", true, CommentState::Open),
            line_comment(3, "security", true, CommentState::Open),
            line_comment(4, "security", false, CommentState::Open),
            line_comment(5, "typed-in", false, CommentState::Open),
        ];
        let req = build_publish_request_from_comments(
            1,
            ReviewVerdict::Comment,
            "",
            &comments,
            &labels,
            &BTreeSet::new(),
        );
        let bodies: Vec<_> = req.comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(
            bodies,
            [
                "blocker (non-blocking): body 1",
                "change (blocking): body 2",
                "security: body 3",
                "security (non-blocking): body 4",
                "typed-in: body 5",
            ]
        );
    }

    #[test]
    fn blocking_comments_to_publish_make_request_changes_the_default_verdict() {
        let none =
            PublishDefaults::for_comments(&[line_comment(1, "nit", false, CommentState::Open)]);
        assert_eq!(none.verdict, ReviewVerdict::Comment);
        assert_eq!(none.reason(), None);
        assert_eq!(none.warning(ReviewVerdict::Approve), None);

        // Only open comments are published, so only they count.
        let comments = [
            line_comment(1, "blocker", true, CommentState::Open),
            line_comment(2, "change", true, CommentState::Open),
            line_comment(3, "blocker", true, CommentState::Addressed),
            line_comment(4, "blocker", true, CommentState::Resolved),
            line_comment(5, "blocker", false, CommentState::Open),
        ];
        let two = PublishDefaults::for_comments(&comments);
        assert_eq!(two.verdict, ReviewVerdict::RequestChanges);
        assert_eq!(two.blocking, 2);
        assert_eq!(two.reason().as_deref(), Some("2 blocking comments"));
        assert_eq!(
            two.warning(ReviewVerdict::Approve).as_deref(),
            Some("Approving with 2 blocking comments open.")
        );
        assert_eq!(two.warning(ReviewVerdict::Comment), None);
        assert_eq!(two.warning(ReviewVerdict::RequestChanges), None);

        let one = PublishDefaults::for_comments(&comments[..1]);
        assert_eq!(one.reason().as_deref(), Some("1 blocking comment"));
        assert_eq!(
            one.warning(ReviewVerdict::Approve).as_deref(),
            Some("Approving with 1 blocking comment open.")
        );
    }

    fn published(mut c: ReviewComment) -> ReviewComment {
        c.github_comment_id = Some("https://github.com/acme/platform/pull/7".into());
        c
    }

    #[test]
    fn a_comment_published_before_is_not_sent_again() {
        let mut note = line_comment(3, "comment", false, CommentState::Open);
        note.anchor_kind = AnchorKind::File;
        note.start_line = None;
        let comments = [
            published(line_comment(1, "nit", false, CommentState::Open)),
            line_comment(2, "question", false, CommentState::Open),
            published(note.clone()),
            note.clone(),
        ];
        let req = build_publish_request_from_comments(
            7,
            ReviewVerdict::Comment,
            "",
            &comments,
            &LabelSet::default(),
            &BTreeSet::new(),
        );
        assert_eq!(
            req.published.iter().map(|c| c.id).collect::<Vec<_>>(),
            [2, 3]
        );
        assert_eq!(req.comments.len(), 1);
        assert_eq!(req.comments[0].body, "question: body 2");
        // Of the two notes on the file, only the one not sent before is in the summary.
        assert_eq!(req.summary_body.matches("body 3").count(), 1);

        // Everything sent before: the review carries only its verdict and summary.
        let req = build_publish_request_from_comments(
            7,
            ReviewVerdict::Approve,
            "Looks good.",
            &comments[..1],
            &LabelSet::default(),
            &BTreeSet::new(),
        );
        assert!(req.comments.is_empty() && req.published.is_empty());
        assert_eq!(req.summary_body, "Looks good.");
    }

    #[test]
    fn a_comment_edited_after_it_went_out_is_sent_again() {
        // Edited while its review was on its way, it was not recorded as published (the
        // store only records a comment that still says what was sent), so it is sent again.
        let mut edited = line_comment(1, "nit", false, CommentState::Open);
        edited.body = "reworded".into();
        edited.edited_at = Some(Utc::now());
        let req = build_publish_request_from_comments(
            7,
            ReviewVerdict::Comment,
            "",
            &[edited],
            &LabelSet::default(),
            &BTreeSet::new(),
        );
        assert_eq!(req.comments.len(), 1);
        assert_eq!(req.comments[0].body, "nit: reworded");
    }

    #[test]
    fn the_dialog_counts_only_what_it_sends() {
        let mut note = line_comment(4, "comment", false, CommentState::Open);
        note.anchor_kind = AnchorKind::Branch;
        note.path = None;
        let comments = [
            published(line_comment(1, "blocker", true, CommentState::Open)),
            line_comment(2, "change", true, CommentState::Open),
            line_comment(3, "nit", false, CommentState::Open),
            note,
        ];
        let defaults = PublishDefaults::for_comments(&comments);
        assert_eq!(defaults.blocking, 1);
        assert_eq!(defaults.reason().as_deref(), Some("1 blocking comment"));
        assert_eq!((defaults.sending, defaults.already_published), (3, 1));
        assert_eq!(
            defaults.sending_line(2),
            "Sends 2 inline comments and 1 note in the summary. 1 open comment is on GitHub \
             already and is not sent again."
        );

        // A blocking comment that went out before no longer makes the verdict Request Changes.
        let defaults = PublishDefaults::for_comments(&comments[..1]);
        assert_eq!(defaults.verdict, ReviewVerdict::Comment);
        assert_eq!(defaults.reason(), None);
        assert_eq!(defaults.warning(ReviewVerdict::Approve), None);
        assert_eq!(
            defaults.sending_line(0),
            "No comments to send: only the verdict and the summary. 1 open comment is on \
             GitHub already and is not sent again."
        );
        assert_eq!(
            PublishDefaults::for_comments(&[]).sending_line(0),
            "No comments to send: only the verdict and the summary."
        );
        assert_eq!(
            PublishDefaults::for_comments(&comments[2..3]).sending_line(1),
            "Sends 1 inline comment."
        );
    }
}
