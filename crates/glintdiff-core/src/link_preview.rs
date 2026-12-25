//! Preview cards for issue and pull request links, shared by both frontends.
//!
//! A link the apps draw (a reference in a comment, the review's pull request, an issue of the
//! `PR & Jira` tab) is read back into a [`LinkTarget`] from its address: a GitHub issue or
//! pull request, a key of an issue link pattern, or a Jira `browse/KEY` page. Anything
//! else is an ordinary web link and has no card.
//!
//! What the card says comes from what the app already holds first ([`local_card`]: the
//! review's context and the Review Queue), with no request at all. Only a link with nothing
//! known about it is fetched, on a thread of its own ([`LinkCardFetch`]), once the pointer has
//! rested on it for [`DWELL`] (or at once when the reader asks for the card with a key), and
//! what came back, found or not, is kept by [`LinkPreviews`] so the next hover asks nothing.
//! A fetch that fails gives a card with the reference, the address and why there is nothing
//! more: never an empty popover.
//!
//! Everything a card shows of the host's text is plain text cut to one line or a bounded
//! excerpt ([`card_line`], [`excerpt`]): HTML is dropped, control and bidirectional
//! characters become spaces, and nothing is ever interpreted. The card is prepared when it is
//! made, never while a frame is drawn.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};

use crate::comment_time::Clock;
use crate::config::AtlassianBackend;
use crate::config::{AppConfig, GitHubBackend, GitHubConfig};
use crate::error::CoreError;
use crate::issues::{IssueState, StateCategory};
use crate::providers::atlassian::JiraRestProvider;
use crate::providers::github::{GitHubRepoRef, GitHubRestProvider, resolve_github_token};
use crate::providers::github_queue::{home_host, normalize_host, queue_token};
use crate::providers::{
    ExternalReviewContext, IssueInfo, IssueTrackerProvider, ProviderErrorKind, PullRequestInfo,
    build_atlassian_provider,
};
use crate::references::{
    IssueRoute, LinkResolver, ReferenceKind, is_github_host, is_jira_shaped, issue_route,
};
use crate::review_queue::detail::{DetailCache, PreparedDetail};
use crate::review_queue::{CiRollup, DiffSize, Known, QueueItem, QueueItemKey, ReviewQueue};
use crate::store::ReviewStore;
use crate::visible_text::is_left_out_of_titles;

/// How long the pointer rests on a link before its details are fetched.
pub const DWELL: Duration = Duration::from_millis(300);
/// The most characters of a title a card shows.
pub const MAX_TITLE_CHARS: usize = 160;
/// The most characters of a description a card shows.
pub const MAX_EXCERPT_CHARS: usize = 280;
/// The most characters of the address a card shows.
pub const MAX_URL_CHARS: usize = 200;
/// The most bytes of a description read to make its excerpt.
pub const MAX_EXCERPT_SOURCE_BYTES: usize = 16 * 1024;
/// The most labels and assignees a card names.
pub const MAX_NAMES: usize = 6;
/// The most characters of a login, a label or a branch name.
pub const MAX_NAME_CHARS: usize = 40;
/// The most links whose fetched details are kept.
pub const MAX_CACHED: usize = 256;
/// How long a failed fetch is not tried again, when the host named no time.
pub const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(60);
/// How long a link the host does not know is not asked about again.
pub const RETRY_AFTER_NOT_FOUND: Duration = Duration::from_secs(600);
/// How long fetched details are shown before they are asked for again.
pub const KEEP_FOUND: Duration = Duration::from_secs(600);

/// What a link is a link to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CardKind {
    Issue,
    PullRequest,
    /// A GitHub number of the review's own repository whose page was not fetched yet: GitHub
    /// numbers issues and pull requests in one sequence.
    IssueOrPullRequest,
}

impl CardKind {
    /// "Issue", "Pull request", "Issue or pull request".
    pub fn label(self) -> &'static str {
        match self {
            Self::Issue => "Issue",
            Self::PullRequest => "Pull request",
            Self::IssueOrPullRequest => "Issue or pull request",
        }
    }
}

/// Who answers for a link's details.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TargetRoute {
    /// An issue or pull request of a GitHub repository.
    GitHub {
        host: String,
        owner: String,
        repo: String,
        number: u64,
    },
    /// A key of the configured Jira site.
    Jira { key: String },
    /// A tracker no provider knows: the card shows the link only.
    LinkOnly,
}

/// A link the apps can show a card for, read from its address.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LinkTarget {
    pub url: String,
    /// `acme/widgets#42`, `PROJ-1180`.
    pub reference: String,
    pub kind: CardKind,
    pub route: TargetRoute,
}

impl LinkTarget {
    /// The card target of the link to `url`, or `None` for a link that is not to an issue
    /// or a pull request. `resolver` holds the review's issue link patterns, `jira_host`
    /// the host of the configured Jira site and `github_host` the configured `[github] host`.
    pub fn from_url(
        url: &str,
        resolver: &LinkResolver,
        jira_host: Option<&str>,
        github_host: Option<&str>,
    ) -> Option<Self> {
        if !crate::references::is_http_url(url) {
            return None;
        }
        if let Some(target) = github_target(url, github_host) {
            return Some(target);
        }
        if let Some(key) = pattern_key(url, resolver) {
            let route = match issue_route(resolver, &key, ReferenceKind::Pattern, jira_host) {
                IssueRoute::Atlassian => TargetRoute::Jira { key: key.clone() },
                _ => TargetRoute::LinkOnly,
            };
            return Some(Self {
                url: url.to_string(),
                reference: key,
                kind: CardKind::Issue,
                route,
            });
        }
        let key = jira_browse_key(url)?;
        // Only a page of the configured site is that site's issue: a `browse/KEY` page of any
        // other host would be answered by the reader's Jira under someone else's address.
        let on_jira = jira_host
            .is_some_and(|host| url_host(url).is_some_and(|h| h.eq_ignore_ascii_case(host)));
        Some(Self {
            url: url.to_string(),
            route: if on_jira {
                TargetRoute::Jira { key: key.clone() }
            } else {
                TargetRoute::LinkOnly
            },
            reference: key,
            kind: CardKind::Issue,
        })
    }

    /// The card target of a pull request the Review Queue lists, whatever host it is on.
    pub fn of_queue_item(item: &QueueItem) -> Self {
        let key = &item.key;
        let (owner, repo) = key
            .repo_path
            .split_once('/')
            .unwrap_or((key.repo_path.as_str(), ""));
        Self {
            url: item.url.clone(),
            reference: format!("{}#{}", key.repo_path, key.number),
            kind: CardKind::PullRequest,
            route: TargetRoute::GitHub {
                host: key.host.clone(),
                owner: owner.to_string(),
                repo: repo.to_string(),
                number: key.number,
            },
        }
    }

    /// Whether it is the pull request or issue `key` names.
    pub fn is_queue_item(&self, key: &QueueItemKey) -> bool {
        matches!(
            &self.route,
            TargetRoute::GitHub { host, owner, repo, number }
                if *number == key.number
                    && same_host(host, &key.host)
                    && format!("{owner}/{repo}").eq_ignore_ascii_case(&key.repo_path)
        )
    }

    /// The host the details come from, for the sentences of a card that has none.
    pub fn host(&self) -> String {
        match &self.route {
            TargetRoute::GitHub { .. } => "GitHub".to_string(),
            TargetRoute::Jira { .. } => "Jira".to_string(),
            // `url_host` is only ever a plain host name; the cap keeps a long one to a line.
            TargetRoute::LinkOnly => url_host(&self.url)
                .map(|host| card_line(&host, MAX_NAME_CHARS))
                .unwrap_or_else(|| "the tracker".into()),
        }
    }
}

/// The host of an http(s) address, lowercase, and only when it is a plain host name: letters,
/// digits, `.` and `-`, with an optional numeric port. An address with user information
/// (`https://github.com:x@evil.example/…`), which a browser opens at the host after the `@`,
/// or with any other character in its host has none, so it is never read as GitHub's or the
/// Jira site's and no host name in a card can carry a control or bidirectional character.
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let plain_host = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    let plain_port =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()));
    (plain_host && plain_port).then(|| host.to_ascii_lowercase())
}

/// The path of an http(s) address after its host, without query or fragment.
fn url_path(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    // The path starts where the authority ends, and only with `/`: a `/` in a query or a
    // fragment of an address without a path is not one.
    let path = &rest[rest.find(['/', '?', '#'])?..];
    if !path.starts_with('/') {
        return None;
    }
    Some(&path[..path.find(['?', '#']).unwrap_or(path.len())])
}

fn github_target(url: &str, github_host: Option<&str>) -> Option<LinkTarget> {
    let host = url_host(url)?;
    if !is_github_host(&host, github_host) {
        return None;
    }
    let mut parts = url_path(url)?.trim_matches('/').split('/');
    let (owner, repo, what, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let kind = match what {
        // The links GlintDiff makes of `#12` go to `/issues/12`, which GitHub forwards to the
        // pull request when the number is one.
        "issues" => CardKind::IssueOrPullRequest,
        "pull" => CardKind::PullRequest,
        _ => return None,
    };
    let valid = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.len() <= 100
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !valid(owner) || !valid(repo) || number.is_empty() || number.len() > 12 {
        return None;
    }
    let number: u64 = number.parse().ok().filter(|n| *n > 0)?;
    Some(LinkTarget {
        url: url.to_string(),
        reference: format!("{owner}/{repo}#{number}"),
        kind,
        route: TargetRoute::GitHub {
            host,
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        },
    })
}

/// The key of a pattern whose template gives exactly `url`.
fn pattern_key(url: &str, resolver: &LinkResolver) -> Option<String> {
    resolver.patterns().iter().find_map(|pattern| {
        let (before, after) = pattern.url_template.split_once("<num>")?;
        let middle = url.strip_prefix(before)?.strip_suffix(after)?;
        let fits = !middle.is_empty()
            && middle.len() <= 64
            && middle.chars().all(|c| {
                c.is_ascii_digit() || (pattern.is_alphanumeric && c.is_ascii_alphanumeric())
            });
        fits.then(|| format!("{}{middle}", pattern.key_prefix))
    })
}

/// `PROJ-12` of a `…/browse/PROJ-12` page.
fn jira_browse_key(url: &str) -> Option<String> {
    let path = url_path(url)?.trim_end_matches('/');
    let key = path.rsplit_once("/browse/")?.1;
    is_jira_shaped(key).then(|| key.to_string())
}

/// The state of an issue or a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardState {
    Open,
    Draft,
    Merged,
    Closed,
    /// A tracker's own word for it (`In Progress`).
    Status(String),
}

/// How a state badge is coloured: the same tone in both apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateTone {
    Open,
    Draft,
    Merged,
    Closed,
    Neutral,
}

impl CardState {
    /// Reads a state as GitHub and the review's cache write it (`open`, `closed`, `merged`).
    /// Any other word is a tracker's own and is kept as text.
    pub fn from_word(word: &str) -> Option<Self> {
        let word = card_line(word, MAX_NAME_CHARS);
        Some(match word.to_ascii_lowercase().as_str() {
            "" => return None,
            "open" | "opened" => Self::Open,
            "draft" => Self::Draft,
            "merged" => Self::Merged,
            "closed" => Self::Closed,
            _ => Self::Status(word),
        })
    }

    /// Reads the state of a cached issue: by the tracker's name for it, else by its category
    /// alone; `None` when neither says anything.
    pub fn from_issue_state(state: &IssueState) -> Option<Self> {
        Self::from_word(&state.name).or_else(|| match state.category {
            StateCategory::Open => Some(Self::Open),
            StateCategory::Done | StateCategory::Canceled => Some(Self::Closed),
            StateCategory::Started => Some(Self::Status("Started".to_string())),
            StateCategory::Unknown => None,
        })
    }

    /// "Open", "Draft", "Merged", "Closed", or the tracker's word.
    pub fn label(&self) -> &str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Merged => "Merged",
            Self::Closed => "Closed",
            Self::Status(s) => s,
        }
    }

    pub fn tone(&self) -> StateTone {
        match self {
            Self::Open => StateTone::Open,
            Self::Draft => StateTone::Draft,
            Self::Merged => StateTone::Merged,
            Self::Closed => StateTone::Closed,
            Self::Status(s) => {
                let s = s.to_ascii_lowercase();
                if ["done", "closed", "resolved", "fixed"].contains(&s.as_str()) {
                    StateTone::Merged
                } else {
                    StateTone::Neutral
                }
            }
        }
    }
}

/// What is known about an issue or a pull request, prepared for a card: every text is plain,
/// on one line and bounded, except the excerpt, which is plain and bounded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardDetails {
    pub kind: Option<CardKind>,
    pub state: Option<CardState>,
    pub title: String,
    pub author: Option<String>,
    pub assignees: Vec<String>,
    pub labels: Vec<String>,
    pub updated_at: Option<DateTime<Utc>>,
    /// The base and the head branch of a pull request.
    pub branches: Option<(String, String)>,
    pub size: Option<DiffSize>,
    pub ci: Option<CiRollup>,
    pub excerpt: String,
}

impl CardDetails {
    /// Details from the host's raw text: everything goes through [`card_line`] and
    /// [`excerpt`] here, so no caller can show a text that was not.
    #[allow(clippy::too_many_arguments)]
    pub fn from_host(
        kind: Option<CardKind>,
        state: Option<CardState>,
        title: &str,
        author: Option<&str>,
        assignees: &[String],
        labels: &[String],
        updated_at: Option<DateTime<Utc>>,
        description: &str,
    ) -> Self {
        let names = |list: &[String]| -> Vec<String> {
            list.iter()
                .map(|n| card_line(n, MAX_NAME_CHARS))
                .filter(|n| !n.is_empty())
                .take(MAX_NAMES)
                .collect()
        };
        Self {
            kind,
            state,
            title: card_line(title, MAX_TITLE_CHARS),
            author: author
                .map(|a| card_line(a, MAX_NAME_CHARS))
                .filter(|a| !a.is_empty()),
            assignees: names(assignees),
            labels: names(labels),
            updated_at,
            branches: None,
            size: None,
            ci: None,
            excerpt: excerpt(description, MAX_EXCERPT_CHARS),
        }
    }

    /// Sets the base and head branches, each made one bounded line.
    pub fn with_branches(mut self, base: &str, head: &str) -> Self {
        let (base, head) = (
            card_line(base, MAX_NAME_CHARS),
            card_line(head, MAX_NAME_CHARS),
        );
        if !base.is_empty() || !head.is_empty() {
            self.branches = Some((base, head));
        }
        self
    }

    /// Details of an issue as the review's cache keeps it.
    pub fn from_issue(issue: &IssueInfo) -> Self {
        let kind = if issue.is_pull_request() {
            CardKind::PullRequest
        } else {
            CardKind::Issue
        };
        Self::from_host(
            Some(kind),
            CardState::from_issue_state(&issue.state),
            &issue.title,
            issue.author.as_deref(),
            &issue.assignees,
            &issue.labels,
            issue.updated_at,
            &issue.description_md,
        )
    }

    /// Details of the review's own pull request.
    pub fn from_pull_request(pr: &PullRequestInfo) -> Self {
        let ci = (!pr.checks.is_empty()).then(|| {
            let badges: Vec<&str> = pr.checks.iter().map(|c| c.badge()).collect();
            if badges.contains(&"✗") {
                CiRollup::Failing
            } else if badges.contains(&"◔") {
                CiRollup::Pending
            } else {
                CiRollup::Passing
            }
        });
        let mut details = Self::from_host(
            Some(CardKind::PullRequest),
            CardState::from_word(&pr.state),
            &pr.title,
            None,
            &[],
            &[],
            None,
            &pr.body,
        )
        .with_branches(&pr.base_ref, &pr.head_ref);
        details.ci = ci;
        details
    }

    /// Details of a pull request the Review Queue lists.
    pub fn from_queue_item(item: &QueueItem) -> Self {
        let mut details = Self::from_host(
            Some(CardKind::PullRequest),
            Some(if item.is_draft {
                CardState::Draft
            } else {
                CardState::Open
            }),
            &item.title,
            Some(&item.author.login),
            &item.assignees,
            &item.labels,
            Some(item.updated_at),
            "",
        );
        if !item.base_ref.is_empty() {
            details.branches = Some((card_line(&item.base_ref, MAX_NAME_CHARS), String::new()));
        }
        details.size = item.size;
        details.ci = match item.ci {
            Known::Known(ci) => Some(ci),
            Known::Unknown => None,
        };
        details
    }

    /// Details of a pull request whose details the Review Queue read, with what its row
    /// knows (`item`) where the details say nothing: the author, the labels and the size.
    pub fn from_detail(prepared: &PreparedDetail, item: Option<&QueueItem>) -> Self {
        let detail = &prepared.detail;
        let mut details = match item {
            Some(item) => Self::from_queue_item(item),
            None => Self::default(),
        };
        details.kind = Some(CardKind::PullRequest);
        details.state = CardState::from_issue_state(&detail.state).or(details.state);
        details.title = card_line(&detail.title, MAX_TITLE_CHARS);
        details.updated_at = Some(detail.updated_at);
        details.excerpt = excerpt(&detail.body, MAX_EXCERPT_CHARS);
        details = details.with_branches(&detail.base_ref, &detail.head_ref);
        if let Known::Known(ci) = detail.checks_state {
            details.ci = Some(ci);
        }
        details
    }
}

/// What the card of a link shows now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardBody {
    /// Nothing is known yet; the details are on their way.
    Loading,
    Ready(CardDetails),
    /// No details: the sentence says why. The card still shows the reference and the link.
    Fallback(String),
}

/// A preview card as both apps draw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewCard {
    pub target: LinkTarget,
    pub body: CardBody,
}

impl PreviewCard {
    /// The kind of the link, from the details when they say it.
    pub fn kind(&self) -> CardKind {
        match &self.body {
            CardBody::Ready(d) => d.kind.unwrap_or(self.target.kind),
            _ => self.target.kind,
        }
    }

    /// The first line: `Pull request · acme/widgets#42`.
    pub fn heading(&self) -> String {
        format!("{} · {}", self.kind().label(), self.target.reference)
    }

    /// The state badge, when it is known.
    pub fn state(&self) -> Option<&CardState> {
        match &self.body {
            CardBody::Ready(d) => d.state.as_ref(),
            _ => None,
        }
    }

    /// The title, empty while none is known.
    pub fn title(&self) -> &str {
        match &self.body {
            CardBody::Ready(d) => &d.title,
            _ => "",
        }
    }

    /// The lines of facts under the title, in order: who, the branches, the size and CI,
    /// the labels, and when it was last updated. A line with nothing known is left out.
    pub fn meta_lines(&self, clock: &Clock) -> Vec<String> {
        let CardBody::Ready(d) = &self.body else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let mut who = Vec::new();
        if let Some(author) = &d.author {
            who.push(format!("by {author}"));
        }
        if !d.assignees.is_empty() {
            who.push(format!("assigned to {}", d.assignees.join(", ")));
        }
        if !who.is_empty() {
            lines.push(who.join(" · "));
        }
        match &d.branches {
            Some((base, head)) if !head.is_empty() => lines.push(format!("{base} ← {head}")),
            Some((base, _)) if !base.is_empty() => lines.push(format!("into {base}")),
            _ => {}
        }
        let mut numbers = Vec::new();
        if let Some(size) = &d.size {
            numbers.push(crate::review_queue::text::size_text(Some(size)));
        }
        if let Some(ci) = d.ci {
            let ci = match ci {
                CiRollup::Passing => Some("CI passing"),
                CiRollup::Failing => Some("CI failing"),
                CiRollup::Pending => Some("CI pending"),
                CiRollup::None => None,
            };
            numbers.extend(ci.map(str::to_string));
        }
        if !numbers.is_empty() {
            lines.push(numbers.join(" · "));
        }
        if !d.labels.is_empty() {
            lines.push(format!("labels: {}", d.labels.join(", ")));
        }
        if let Some(at) = d.updated_at {
            lines.push(format!("updated {}", clock.short(at)));
        }
        lines
    }

    /// The excerpt of the description, empty when there is none.
    pub fn excerpt(&self) -> &str {
        match &self.body {
            CardBody::Ready(d) => &d.excerpt,
            _ => "",
        }
    }

    /// The note in place of details: `Loading…`, or why there are none.
    pub fn note(&self) -> Option<&str> {
        match &self.body {
            CardBody::Loading => Some(LOADING_NOTE),
            CardBody::Fallback(note) => Some(note),
            CardBody::Ready(_) => None,
        }
    }

    /// The address, as the last line of the card shows it: one line through [`card_line`],
    /// at most [`MAX_URL_CHARS`] characters, so a link's address cannot reorder or flood it.
    pub fn url(&self) -> String {
        card_line(&self.target.url, MAX_URL_CHARS)
    }

    /// The card as lines of plain text, for a test or a screen reader: heading, state, title,
    /// facts, excerpt or note, address.
    pub fn text(&self, clock: &Clock) -> String {
        let mut lines = vec![self.heading()];
        if let Some(state) = self.state() {
            lines.push(state.label().to_string());
        }
        if !self.title().is_empty() {
            lines.push(self.title().to_string());
        }
        lines.extend(self.meta_lines(clock));
        if !self.excerpt().is_empty() {
            lines.push(self.excerpt().to_string());
        }
        lines.extend(self.note().map(str::to_string));
        lines.push(self.url());
        lines.join("\n")
    }
}

/// What a card says while its details are fetched.
pub const LOADING_NOTE: &str = "Loading details…";

/// How a fetch of a link's details ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchOutcome {
    Found(Box<CardDetails>),
    /// The host does not know it, or does not show it to this login.
    NotFound,
    /// No provider answers for this link.
    NoProvider,
    Failed {
        kind: ProviderErrorKind,
        retry_at: Option<DateTime<Utc>>,
    },
}

impl FetchOutcome {
    /// The outcome of a failed request.
    pub fn from_error(error: &CoreError) -> Self {
        match error.provider_error() {
            Some(e) if e.kind == ProviderErrorKind::NotFound => Self::NotFound,
            Some(e) => Self::Failed {
                kind: e.kind,
                retry_at: e.retry_at,
            },
            None => Self::Failed {
                kind: ProviderErrorKind::Other,
                retry_at: None,
            },
        }
    }

    /// The sentence a card without details shows for this outcome.
    pub fn sentence(&self, target: &LinkTarget, clock: &Clock) -> String {
        let host = target.host();
        match self {
            Self::Found(_) => String::new(),
            Self::NotFound => format!("{host} has no such page, or it is not shown to you."),
            Self::NoProvider => format!("No provider fetches details from {host}."),
            Self::Failed { kind, retry_at } => match kind {
                ProviderErrorKind::RateLimited => match retry_at {
                    Some(at) => format!(
                        "{host}'s request limit is used up until {}.",
                        clock.time_of_day(*at)
                    ),
                    None => format!("{host}'s request limit is used up for now."),
                },
                ProviderErrorKind::Unreachable => {
                    format!("{host} could not be reached: offline?")
                }
                ProviderErrorKind::Unauthenticated | ProviderErrorKind::NotConfigured => {
                    format!("Not signed in to {host}.")
                }
                ProviderErrorKind::Forbidden => format!("{host} does not show this to you."),
                ProviderErrorKind::Unsupported => {
                    format!("The {host} backend in use cannot fetch details.")
                }
                ProviderErrorKind::NotFound | ProviderErrorKind::Other => {
                    format!("{host} did not give the details.")
                }
            },
        }
    }
}

/// One line of a host's text: whitespace runs become one space, control and bidirectional
/// characters become separators, and at most `max_chars` characters are kept (`…` marks a
/// cut). The text is never interpreted.
pub fn card_line(text: &str, max_chars: usize) -> String {
    let mut out: Vec<char> = Vec::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() || is_left_out_of_titles(ch) {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
        if out.len() > max_chars {
            break;
        }
    }
    if out.len() > max_chars {
        out.truncate(max_chars.saturating_sub(1));
        while out.last() == Some(&' ') {
            out.pop();
        }
        out.push('…');
    }
    out.into_iter().collect()
}

/// The start of a Markdown description as plain text on one line, at most `max_chars`
/// characters: text and inline code are kept, HTML, images and code blocks are dropped, and
/// the result goes through [`card_line`]. At most [`MAX_EXCERPT_SOURCE_BYTES`] of the source
/// are read.
pub fn excerpt(markdown: &str, max_chars: usize) -> String {
    let mut end = markdown.len().min(MAX_EXCERPT_SOURCE_BYTES);
    while !markdown.is_char_boundary(end) {
        end -= 1;
    }
    let mut plain = String::new();
    let mut skip = 0usize;
    for event in Parser::new(&markdown[..end]) {
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Image { .. } | Tag::HtmlBlock) => skip += 1,
            Event::End(TagEnd::CodeBlock | TagEnd::Image | TagEnd::HtmlBlock) => {
                skip = skip.saturating_sub(1);
            }
            Event::Text(t) | Event::Code(t) if skip == 0 => plain.push_str(&t),
            Event::SoftBreak | Event::HardBreak => plain.push(' '),
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item) => plain.push(' '),
            _ => {}
        }
        if plain.len() > max_chars * 4 + 64 {
            break;
        }
    }
    card_line(&plain, max_chars)
}

/// What the app already holds about `target`: the review's pull request, the issues its sync
/// fetched, and the pull requests the Review Queue lists. No request is made.
pub fn local_card(
    target: &LinkTarget,
    context: &ExternalReviewContext,
    queue: Option<&ReviewQueue>,
    details: Option<&DetailCache>,
) -> Option<CardDetails> {
    let same_url = |url: &str| url.trim_end_matches('/') == target.url.trim_end_matches('/');
    if let Some(pr) = &context.pull_request {
        let own = match (&target.route, context.links.github()) {
            (
                TargetRoute::GitHub {
                    host,
                    owner,
                    repo,
                    number,
                },
                Some(github),
            ) => {
                *number == pr.number
                    && same_host(host, &github.host)
                    && owner.eq_ignore_ascii_case(&github.owner)
                    && repo.eq_ignore_ascii_case(&github.repo)
            }
            _ => false,
        };
        if own || same_url(&pr.url) {
            return Some(CardDetails::from_pull_request(pr));
        }
    }
    // A link no provider answers for (a `browse/KEY` page of another host) is the review's
    // issue only at the issue's own address, never by its key alone.
    let key = match target.route {
        TargetRoute::LinkOnly => None,
        _ => local_issue_key(target, context.links.github()),
    };
    if let Some(issue) = context.issues.iter().find(|i| {
        same_url(&i.url)
            || key
                .as_deref()
                .is_some_and(|k| i.display_key.eq_ignore_ascii_case(k))
    }) {
        return Some(CardDetails::from_issue(issue));
    }
    let TargetRoute::GitHub {
        host,
        owner,
        repo,
        number,
    } = &target.route
    else {
        return None;
    };
    let repo_path = format!("{owner}/{repo}");
    let row = queue.and_then(|queue| queue.find(host, &repo_path, *number));
    // What the Review Queue's details read about it says more than its row.
    if let Some(prepared) = details.and_then(|d| d.find(host, &repo_path, *number)) {
        return Some(CardDetails::from_detail(prepared, row.map(|row| &row.item)));
    }
    row.map(|row| CardDetails::from_queue_item(&row.item))
}

fn same_host(a: &str, b: &str) -> bool {
    normalize_host(a) == normalize_host(b)
}

/// The key the review's cache keeps `target` under: `#37` for the repository's own GitHub
/// numbers, the key itself for a tracker.
fn local_issue_key(target: &LinkTarget, github: Option<&GitHubRepoRef>) -> Option<String> {
    match &target.route {
        TargetRoute::GitHub {
            host,
            owner,
            repo,
            number,
        } => {
            // The review's own numbers only on the review's own host: a link elsewhere with
            // the same owner and name is another repository.
            let own = github.is_some_and(|g| {
                same_host(host, &g.host)
                    && g.owner.eq_ignore_ascii_case(owner)
                    && g.repo.eq_ignore_ascii_case(repo)
            });
            Some(if own {
                format!("#{number}")
            } else {
                format!("{owner}/{repo}#{number}")
            })
        }
        TargetRoute::Jira { key } => Some(key.clone()),
        TargetRoute::LinkOnly => Some(target.reference.clone()),
    }
}

/// What a fetch needs besides its target.
#[derive(Clone, Debug)]
pub struct FetchSetup {
    pub config: AppConfig,
    /// The review database, read (never written, never created) for issues a sync fetched.
    pub db_path: Option<PathBuf>,
    /// The repository under review, which an MCP server is never started in. Without one (a
    /// link on Home) no MCP server is started at all.
    pub repository: Option<PathBuf>,
    /// The review's own GitHub repository, whose numbers the cache keeps as `#N`.
    pub github: Option<GitHubRepoRef>,
}

/// Fetches the details of `target`: from the review's cache first, then from the provider
/// that answers for it. Network; call it off the UI thread ([`LinkCardFetch`]).
pub fn fetch_details(target: &LinkTarget, setup: &FetchSetup) -> FetchOutcome {
    if let Some(db) = &setup.db_path
        && target.route != TargetRoute::LinkOnly
        && let Some(key) = local_issue_key(target, setup.github.as_ref())
        && let Some(issue) = ReviewStore::peek_issue_cache(db, &key)
    {
        return FetchOutcome::Found(Box::new(CardDetails::from_issue(&issue)));
    }
    match &target.route {
        TargetRoute::LinkOnly => FetchOutcome::NoProvider,
        TargetRoute::GitHub {
            host,
            owner,
            repo,
            number,
        } => {
            let config = &setup.config.github;
            if config.backend != GitHubBackend::GhCliOrRest
                || !is_github_host(host, config.host.as_deref())
            {
                return FetchOutcome::NoProvider;
            }
            let token = match link_token(host, config, resolve_github_token, queue_token) {
                Ok(token) => token,
                Err(refused) => return refused,
            };
            let repo = GitHubRepoRef {
                host: normalize_host(host),
                owner: owner.clone(),
                repo: repo.clone(),
            };
            // The link's own host, never `[github] host` in its place: a link to github.com
            // is answered by github.com.
            let (rest, graphql) = (repo.rest_api_base(), repo.graphql_url());
            match GitHubRestProvider::with_endpoints(repo, rest, graphql, token)
                .and_then(|p| p.fetch_link_card(*number))
            {
                Ok(Some(details)) => FetchOutcome::Found(Box::new(details)),
                Ok(None) => FetchOutcome::NotFound,
                Err(e) => FetchOutcome::from_error(&e),
            }
        }
        TargetRoute::Jira { key } => {
            let provider = match &setup.repository {
                Some(repository) => build_atlassian_provider(&setup.config, repository),
                None => jira_rest_only(&setup.config),
            };
            match provider {
                Ok(Some(provider)) => match provider.fetch_issue(key) {
                    Ok(Some(issue)) => {
                        FetchOutcome::Found(Box::new(CardDetails::from_issue(&issue)))
                    }
                    Ok(None) => FetchOutcome::NotFound,
                    Err(e) => FetchOutcome::from_error(&e),
                },
                Ok(None) => FetchOutcome::NoProvider,
                Err(e) => FetchOutcome::from_error(&e),
            }
        }
    }
}

/// The Jira provider of a fetch with no repository under review: Jira's REST API where the
/// settings would use it, and none where they name an MCP server, which is never started
/// without a repository to keep it out of.
fn jira_rest_only(config: &AppConfig) -> crate::Result<Option<Box<dyn IssueTrackerProvider>>> {
    let atlassian = &config.atlassian;
    let mcp_server = atlassian.mcp_server.as_deref().unwrap_or("atlassian");
    let uses_mcp =
        atlassian.backend == AtlassianBackend::Mcp && config.mcp_servers.contains_key(mcp_server);
    if uses_mcp || atlassian.base_url.is_none() {
        return Ok(None);
    }
    Ok(Some(Box::new(JiraRestProvider::from_config(atlassian)?)))
}

/// The login a card's request to the GitHub `host` carries, or the outcome in place of a
/// request. The configured host (`[github] host`, else `github.com`) gets the login every
/// GitHub request uses (`configured`); any other host, which a link can name at will, only
/// the login `gh` keeps for exactly that host (`stored`), and without one it is not asked at
/// all. So a token is never sent to a host a link chose.
fn link_token(
    host: &str,
    config: &GitHubConfig,
    configured: impl FnOnce(&str, &GitHubConfig) -> Option<String>,
    stored: impl FnOnce(&str, &GitHubConfig) -> Option<String>,
) -> std::result::Result<Option<String>, FetchOutcome> {
    if normalize_host(host) == home_host(config) {
        return Ok(configured(host, config));
    }
    match stored(host, config) {
        Some(token) => Ok(Some(token)),
        None => Err(FetchOutcome::Failed {
            kind: ProviderErrorKind::Unauthenticated,
            retry_at: None,
        }),
    }
}

/// The details of one link being fetched on a thread of its own.
pub struct LinkCardFetch {
    url: String,
    result: mpsc::Receiver<FetchOutcome>,
}

impl LinkCardFetch {
    /// Starts [`fetch_details`] for `target`; `notify` runs on the fetch thread once the
    /// outcome is there, to wake the frontend.
    pub fn start(
        target: LinkTarget,
        setup: FetchSetup,
        notify: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self::run_then(
            target.url.clone(),
            move || fetch_details(&target, &setup),
            notify,
        )
    }

    /// Runs `fetch` on a background thread: [`Self::start`] with another fetch, for tests.
    pub fn run(url: String, fetch: impl FnOnce() -> FetchOutcome + Send + 'static) -> Self {
        Self::run_then(url, fetch, || {})
    }

    /// Runs `fetch` on a background thread and calls `notify` once its outcome is in the
    /// channel, so a frontend woken by it always finds the outcome at its next poll.
    fn run_then(
        url: String,
        fetch: impl FnOnce() -> FetchOutcome + Send + 'static,
        notify: impl FnOnce() + Send + 'static,
    ) -> Self {
        /// Calls `notify` when dropped: after the outcome is sent, and also when the fetch
        /// panics or the thread cannot start, so the frontend always polls once more.
        struct Wake<F: FnOnce()>(Option<F>);
        impl<F: FnOnce()> Drop for Wake<F> {
            fn drop(&mut self) {
                if let Some(notify) = self.0.take() {
                    notify();
                }
            }
        }
        let (tx, result) = mpsc::channel();
        let wake = Wake(Some(notify));
        // Without a thread the closure, and with it the sender and the guard, is dropped:
        // the receiver reports a failure at the next poll, which the guard asks for.
        let _ = thread::Builder::new()
            .name("glintdiff-link-card".to_string())
            .spawn(move || {
                // Declared before the sender, so it is dropped after it: on a panic the
                // channel is closed before the frontend is woken to see it.
                let _wake = wake;
                let tx = tx;
                let _ = tx.send(fetch());
            });
        Self { url, result }
    }

    /// The link being fetched.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The outcome once it is there.
    pub fn poll(&self) -> Option<FetchOutcome> {
        match self.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(FetchOutcome::Failed {
                kind: ProviderErrorKind::Other,
                retry_at: None,
            }),
        }
    }
}

/// The fetches of one frontend on their way.
#[derive(Default)]
pub struct LinkCardFetches {
    running: Vec<LinkCardFetch>,
}

impl LinkCardFetches {
    /// The most fetches on their way at once.
    pub const MAX_RUNNING: usize = 4;

    pub fn push(&mut self, fetch: LinkCardFetch) {
        self.running.push(fetch);
    }

    pub fn is_full(&self) -> bool {
        self.running.len() >= Self::MAX_RUNNING
    }

    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    /// The outcomes that are there, each with its link.
    pub fn poll(&mut self) -> Vec<(String, FetchOutcome)> {
        let mut done = Vec::new();
        self.running.retain(|fetch| match fetch.poll() {
            Some(outcome) => {
                done.push((fetch.url.clone(), outcome));
                false
            }
            None => true,
        });
        done
    }
}

impl std::fmt::Debug for LinkCardFetches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkCardFetches")
            .field("running", &self.running.len())
            .finish()
    }
}

#[derive(Clone, Debug)]
enum Cached {
    /// Asked for; the outcome is not there yet. `host` is the host it was asked of.
    Asked { host: Option<String> },
    Done {
        outcome: FetchOutcome,
        until: Instant,
    },
}

#[derive(Clone, Debug)]
struct Hover {
    target: LinkTarget,
    since: Instant,
    /// What the app already held, which is never fetched.
    local: Option<CardDetails>,
    /// What is held waits for the dwell too, instead of showing at once.
    waits: bool,
}

/// The preview card of one frontend: the link under the pointer (or the one the reader
/// asked about with a key), the dwell before its details are fetched, and the details kept
/// for every link fetched, found or not, so the next hover asks nothing.
#[derive(Clone, Debug, Default)]
pub struct LinkPreviews {
    hover: Option<Hover>,
    cache: HashMap<String, Cached>,
    order: VecDeque<String>,
    /// Hosts that will not answer for now (a rate limit, no login, offline), with the
    /// outcome every link of theirs gets meanwhile, so hovering more links asks nothing.
    blocked: HashMap<String, (FetchOutcome, Instant)>,
    /// Holds found here that the Review Queue's details are to hear about
    /// ([`Self::take_holds`]).
    shared: Vec<HostHold>,
}

/// A GitHub host that will not answer anyone for now, which the link cards and the Review
/// Queue's details tell each other ([`LinkPreviews::take_holds`] and [`LinkPreviews::hold`],
/// [`DetailCache::take_holds`] and [`DetailCache::hold`]), so neither asks a host the other
/// already found signed out or out of reach.
///
/// Only a failure about every request to the host is shared: no login for it, or no way to
/// reach it. A rate limit is not: the cards read GitHub's REST API and the details its GraphQL
/// API, whose budgets GitHub counts apart, so a spent one says nothing about the other. The
/// details tell the cards only of a host out of reach: they need a login and the cards do not,
/// since a public repository answers REST without one. Each
/// side holds a shared host for its own retry time after a failure without one
/// ([`RETRY_AFTER_FAILURE`], `DETAIL_RETRY_AFTER`), never longer, and never shortens a
/// hold it already has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostHold {
    /// The host, as `normalize_host` gives it.
    pub host: String,
    pub kind: ProviderErrorKind,
}

impl HostHold {
    /// The hold of a failure of `kind` on `host`, when such a failure is about every request
    /// to the host; `None` otherwise.
    pub fn of(host: &str, kind: ProviderErrorKind) -> Option<Self> {
        matches!(
            kind,
            ProviderErrorKind::Unauthenticated
                | ProviderErrorKind::NotConfigured
                | ProviderErrorKind::Unreachable
        )
        .then(|| Self {
            host: normalize_host(host),
            kind,
        })
    }

    /// What is said about a request this hold kept from being made.
    pub fn sentence(&self) -> String {
        match self.kind {
            ProviderErrorKind::Unreachable => {
                format!("{} could not be reached: offline?", self.host)
            }
            _ => format!("Not signed in to {}.", self.host),
        }
    }

    /// The key of `blocked` for this host.
    fn blocked_key(&self) -> String {
        format!("github:{}", self.host)
    }
}

/// The host a link's details are asked of, which a failure that is about the host holds back.
fn asked_host(target: &LinkTarget) -> Option<String> {
    match &target.route {
        TargetRoute::GitHub { host, .. } => Some(format!("github:{}", normalize_host(host))),
        TargetRoute::Jira { .. } => Some("jira".to_string()),
        TargetRoute::LinkOnly => None,
    }
}

/// Whether a failure is about the host rather than the one link.
fn ends_host(outcome: &FetchOutcome) -> bool {
    matches!(
        outcome,
        FetchOutcome::Failed {
            kind: ProviderErrorKind::RateLimited
                | ProviderErrorKind::Unauthenticated
                | ProviderErrorKind::NotConfigured
                | ProviderErrorKind::Unreachable
                | ProviderErrorKind::Unsupported,
            ..
        }
    )
}

impl LinkPreviews {
    /// The pointer rests on `target` from `now` on (`None`: on no link). Resting on the link
    /// it was on keeps its time; `local` is what the app holds about it ([`local_card`]).
    /// Returns whether the card shown may have changed.
    pub fn hover(
        &mut self,
        target: Option<LinkTarget>,
        local: Option<CardDetails>,
        now: Instant,
    ) -> bool {
        match (target, &mut self.hover) {
            (Some(target), Some(hover)) if hover.target.url == target.url => {
                hover.local = local;
                false
            }
            (Some(target), _) => {
                self.hover = Some(Hover {
                    target,
                    since: now,
                    local,
                    waits: false,
                });
                true
            }
            (None, _) => self.hover.take().is_some(),
        }
    }

    /// The pointer rests from `now` on something that is no link, such as a row of a list, and
    /// whose card says what the app holds about it (`details`). Nothing is ever fetched for it,
    /// and the card waits for the dwell all the same: the pointer crosses rows on its way.
    pub fn rest_on(&mut self, target: LinkTarget, details: CardDetails, now: Instant) {
        self.hover = Some(Hover {
            target,
            since: now,
            local: Some(details),
            waits: true,
        });
    }

    /// Shows the card of `target` at once, without the dwell: the reader asked for it.
    pub fn peek(&mut self, target: LinkTarget, local: Option<CardDetails>, now: Instant) {
        let since = now.checked_sub(DWELL).unwrap_or(now);
        self.hover = Some(Hover {
            target,
            since,
            local,
            waits: false,
        });
    }

    /// Hides the card (`Esc`, a scroll, the pointer gone).
    pub fn dismiss(&mut self) -> bool {
        self.hover.take().is_some()
    }

    /// The link the card is for, while one is hovered (also during the dwell, before the
    /// card shows).
    pub fn hovered(&self) -> Option<&LinkTarget> {
        self.hover.as_ref().map(|h| &h.target)
    }

    /// Whether a card is on screen at `now`: what [`Self::card`] answers, without the
    /// clock. A key such as `Esc` takes a card down only while this holds.
    pub fn is_showing(&self, now: Instant) -> bool {
        self.hover.as_ref().is_some_and(|hover| {
            now.saturating_duration_since(hover.since) >= DWELL
                || !hover.waits
                    && (hover.local.is_some() || self.cache.contains_key(&hover.target.url))
        })
    }

    /// Forgets every kept outcome: another review, or other settings.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.order.clear();
        self.blocked.clear();
        self.shared.clear();
    }

    /// The holds of hosts found here since the last call, for the Review Queue's details.
    pub fn take_holds(&mut self) -> Vec<HostHold> {
        std::mem::take(&mut self.shared)
    }

    /// Holds back the links of a host the Review Queue's details found signed out or out of
    /// reach, for [`RETRY_AFTER_FAILURE`] from `now`; a longer hold already kept stays.
    pub fn hold(&mut self, hold: &HostHold, now: Instant) {
        if HostHold::of(&hold.host, hold.kind).is_none() {
            return;
        }
        let until = now + RETRY_AFTER_FAILURE;
        let key = hold.blocked_key();
        if self
            .blocked
            .get(&key)
            .is_some_and(|(_, held)| *held >= until)
        {
            return;
        }
        let outcome = FetchOutcome::Failed {
            kind: hold.kind,
            retry_at: None,
        };
        self.blocked.retain(|_, (_, held)| *held > now);
        self.blocked.insert(key, (outcome, until));
    }

    /// The link whose details are to be fetched now: hovered past the dwell, held nowhere,
    /// not kept, and not asked for already. It is marked asked. `None` for a link no
    /// provider answers for, whose card is a fallback at once.
    pub fn due(&mut self, now: Instant) -> Option<LinkTarget> {
        let hover = self.hover.as_ref()?;
        if hover.local.is_some() || now.saturating_duration_since(hover.since) < DWELL {
            return None;
        }
        let url = hover.target.url.clone();
        match self.cache.get(&url) {
            Some(Cached::Asked { .. }) => return None,
            Some(Cached::Done { until, .. }) if *until > now => return None,
            _ => {}
        }
        if hover.target.route == TargetRoute::LinkOnly {
            self.keep(url, FetchOutcome::NoProvider, now, None);
            return None;
        }
        let host = asked_host(&hover.target);
        if let Some((outcome, until)) = host.as_ref().and_then(|h| self.blocked.get(h))
            && *until > now
        {
            let cached = Cached::Done {
                outcome: outcome.clone(),
                until: *until,
            };
            self.insert(url, cached);
            return None;
        }
        let target = hover.target.clone();
        self.insert(url, Cached::Asked { host });
        Some(target)
    }

    /// How long until [`Self::due`] has something, for a frontend that waits: `None` while
    /// nothing will come due without another hover.
    pub fn next_wake(&self, now: Instant) -> Option<Duration> {
        let hover = self.hover.as_ref()?;
        if hover.local.is_some() {
            let left = DWELL.saturating_sub(now.saturating_duration_since(hover.since));
            return (hover.waits && !left.is_zero()).then_some(left);
        }
        match self.cache.get(&hover.target.url) {
            Some(Cached::Asked { .. }) => None,
            // A kept outcome runs out while the pointer still rests there: ask again then.
            Some(Cached::Done { until, .. }) => Some(until.saturating_duration_since(now)),
            None => Some(DWELL.saturating_sub(now.saturating_duration_since(hover.since))),
        }
    }

    /// Keeps the outcome of a fetch of `url`. Returns whether the card shown changed.
    pub fn answer(&mut self, url: &str, outcome: FetchOutcome, now: Instant) -> bool {
        self.keep(url.to_string(), outcome, now, Some(Utc::now()));
        self.hover.as_ref().is_some_and(|h| h.target.url == url)
    }

    /// [`Self::answer`] with the present of a fixed clock, for a rate limit's time.
    pub fn answer_at(
        &mut self,
        url: &str,
        outcome: FetchOutcome,
        now: Instant,
        wall: DateTime<Utc>,
    ) -> bool {
        self.keep(url.to_string(), outcome, now, Some(wall));
        self.hover.as_ref().is_some_and(|h| h.target.url == url)
    }

    fn keep(
        &mut self,
        url: String,
        outcome: FetchOutcome,
        now: Instant,
        wall: Option<DateTime<Utc>>,
    ) {
        let keep_for = match &outcome {
            FetchOutcome::Found(_) => KEEP_FOUND,
            FetchOutcome::NotFound | FetchOutcome::NoProvider => RETRY_AFTER_NOT_FOUND,
            FetchOutcome::Failed { retry_at, .. } => retry_at
                .zip(wall)
                .and_then(|(at, wall)| (at - wall).to_std().ok())
                .map(|d| d.min(Duration::from_secs(3600)))
                .unwrap_or(RETRY_AFTER_FAILURE),
        };
        let until = now + keep_for;
        if ends_host(&outcome)
            && let Some(Cached::Asked { host: Some(host) }) = self.cache.get(&url)
        {
            if let (Some(github), FetchOutcome::Failed { kind, .. }) =
                (host.strip_prefix("github:"), &outcome)
                && let Some(hold) = HostHold::of(github, *kind)
            {
                self.shared.push(hold);
            }
            self.blocked.insert(host.clone(), (outcome.clone(), until));
            self.blocked.retain(|_, (_, until)| *until > now);
        }
        self.insert(url, Cached::Done { outcome, until });
    }

    fn insert(&mut self, url: String, cached: Cached) {
        if self.cache.insert(url.clone(), cached).is_none() {
            self.order.push_back(url);
            while self.order.len() > MAX_CACHED {
                if let Some(old) = self.order.pop_front() {
                    self.cache.remove(&old);
                }
            }
        }
    }

    /// The card to draw now, `None` while there is none: no link hovered, or one with nothing
    /// known about it that has not been rested on for [`DWELL`] yet.
    pub fn card(&self, now: Instant, clock: &Clock) -> Option<PreviewCard> {
        let hover = self.hover.as_ref()?;
        if hover.waits && now.saturating_duration_since(hover.since) < DWELL {
            return None;
        }
        let body = if let Some(local) = &hover.local {
            CardBody::Ready(local.clone())
        } else {
            match self.cache.get(&hover.target.url) {
                Some(Cached::Done { outcome, .. }) => match outcome {
                    FetchOutcome::Found(details) => CardBody::Ready((**details).clone()),
                    other => CardBody::Fallback(other.sentence(&hover.target, clock)),
                },
                Some(Cached::Asked { .. }) => CardBody::Loading,
                None if now.saturating_duration_since(hover.since) < DWELL => return None,
                None => CardBody::Loading,
            }
        };
        Some(PreviewCard {
            target: hover.target.clone(),
            body,
        })
    }
}

impl crate::ReviewWorkspace {
    /// What a [`LinkCardFetch`] of this review needs: the settings, the review database to
    /// read issues a sync fetched from, the repository (which no MCP server is started in)
    /// and the review's own GitHub repository, `github` as the review's links know it. Reads
    /// nothing.
    pub fn link_fetch_setup(
        &self,
        config: &AppConfig,
        github: Option<&GitHubRepoRef>,
    ) -> FetchSetup {
        FetchSetup {
            config: config.clone(),
            db_path: Some(ReviewStore::default_db_path(self.git.git_common_dir())),
            repository: Some(self.git.workdir().to_path_buf()),
            github: github.cloned(),
        }
    }
}

impl FetchSetup {
    /// What a fetch needs with no review open (the details on Home): the
    /// settings alone. No review database is read and no MCP server is started.
    pub fn without_review(config: &AppConfig) -> Self {
        Self {
            config: config.clone(),
            db_path: None,
            repository: None,
            github: None,
        }
    }
}

/// The address of the review database of the repository whose Git directory is `common_dir`.
pub fn db_path(common_dir: &Path) -> PathBuf {
    ReviewStore::default_db_path(common_dir)
}

/// Canned cards for headless scenes and tests: a pull request with everything known, an
/// issue, one loading and one whose host was offline.
#[doc(hidden)]
pub mod sample {
    use super::*;
    use crate::comment_time::sample_written_at;

    pub fn pull_request_target() -> LinkTarget {
        LinkTarget {
            url: "https://github.com/acme/platform/issues/12".into(),
            reference: "acme/platform#12".into(),
            kind: CardKind::IssueOrPullRequest,
            route: TargetRoute::GitHub {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "platform".into(),
                number: 12,
            },
        }
    }

    pub fn issue_target() -> LinkTarget {
        LinkTarget {
            url: "https://github.com/acme/widgets/issues/37".into(),
            reference: "acme/widgets#37".into(),
            kind: CardKind::IssueOrPullRequest,
            route: TargetRoute::GitHub {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "widgets".into(),
                number: 37,
            },
        }
    }

    pub fn jira_target() -> LinkTarget {
        LinkTarget {
            url: "https://jira.example.com/browse/PROJ-1180".into(),
            reference: "PROJ-1180".into(),
            kind: CardKind::Issue,
            route: TargetRoute::Jira {
                key: "PROJ-1180".into(),
            },
        }
    }

    pub fn pull_request_details() -> CardDetails {
        let mut d = CardDetails::from_host(
            Some(CardKind::PullRequest),
            Some(CardState::Open),
            "Share the session refresh with the gateway",
            Some("maintainer"),
            &["reviewer".to_string()],
            &["auth".to_string(), "backend".to_string()],
            Some(sample_written_at() - chrono::Duration::minutes(45)),
            "Moves the **refresh** into `platform::session`, so the gateway and the \
             widgets service refresh a cookie the same way. <img src=x onerror=alert(1)>",
        )
        .with_branches("main", "feature/shared-refresh");
        d.size = Some(DiffSize {
            additions: 182,
            deletions: 40,
            changed_files: 6,
        });
        d.ci = Some(CiRollup::Passing);
        d
    }

    pub fn issue_details() -> CardDetails {
        CardDetails::from_host(
            Some(CardKind::Issue),
            Some(CardState::Open),
            "Redirect loop on an expired session",
            Some("author"),
            &[],
            &["bug".to_string()],
            Some(sample_written_at() - chrono::Duration::hours(26)),
            "Signing in with an expired cookie sends the browser back to `/login` forever.",
        )
    }

    /// A card in each state, as the scenes show them.
    pub fn previews(which: SampleCard) -> (LinkPreviews, Instant) {
        let start = Instant::now();
        let now = start + DWELL + Duration::from_millis(1);
        let mut previews = LinkPreviews::default();
        match which {
            SampleCard::PullRequest => {
                previews.hover(Some(pull_request_target()), None, start);
                let _ = previews.due(now);
                previews.answer_at(
                    &pull_request_target().url,
                    FetchOutcome::Found(Box::new(pull_request_details())),
                    now,
                    sample_written_at(),
                );
            }
            SampleCard::Issue => {
                previews.hover(Some(issue_target()), Some(issue_details()), start);
            }
            SampleCard::Loading => {
                previews.hover(Some(pull_request_target()), None, start);
                let _ = previews.due(now);
            }
            SampleCard::Offline => {
                previews.hover(Some(jira_target()), None, start);
                let _ = previews.due(now);
                previews.answer_at(
                    &jira_target().url,
                    FetchOutcome::Failed {
                        kind: ProviderErrorKind::Unreachable,
                        retry_at: None,
                    },
                    now,
                    sample_written_at(),
                );
            }
        }
        (previews, now)
    }

    /// Which card a scene shows.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SampleCard {
        PullRequest,
        Issue,
        Loading,
        Offline,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autolinks::Autolink;
    use crate::comment_time::sample_clock;

    fn resolver() -> LinkResolver {
        LinkResolver::new(
            vec![
                Autolink {
                    key_prefix: "PROJ-".into(),
                    url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
                    is_alphanumeric: false,
                },
                Autolink {
                    key_prefix: "TICKET-".into(),
                    url_template: "https://tickets.example.org/t/<num>".into(),
                    is_alphanumeric: true,
                },
            ],
            Some(GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "widgets".into(),
            }),
        )
    }

    fn target(url: &str) -> Option<LinkTarget> {
        LinkTarget::from_url(url, &resolver(), Some("jira.example.com"), None)
    }

    #[test]
    fn github_addresses_read_as_issues_and_pull_requests() {
        let pr = target("https://github.com/acme/platform/pull/12#issuecomment-1").unwrap();
        assert_eq!(pr.reference, "acme/platform#12");
        assert_eq!(pr.kind, CardKind::PullRequest);
        let issue = target("https://github.com/acme/widgets/issues/37").unwrap();
        assert_eq!(issue.reference, "acme/widgets#37");
        assert_eq!(issue.kind, CardKind::IssueOrPullRequest);
        assert!(matches!(
            issue.route,
            TargetRoute::GitHub { number: 37, .. }
        ));
        // Not an issue or a pull request, or not GitHub's.
        assert_eq!(
            target("https://github.com/acme/widgets/blob/main/README.md"),
            None
        );
        assert_eq!(target("https://github.com/acme/widgets/issues/0"), None);
        assert_eq!(target("https://example.com/acme/widgets/issues/3"), None);
        assert_eq!(target("javascript:alert(1)"), None);
        assert_eq!(target("https://github.com/acme/widgets/issues/3x"), None);
    }

    #[test]
    fn a_pattern_address_reads_as_its_key_and_goes_to_its_tracker() {
        let jira = target("https://jira.example.com/browse/PROJ-1180").unwrap();
        assert_eq!(jira.reference, "PROJ-1180");
        assert_eq!(
            jira.route,
            TargetRoute::Jira {
                key: "PROJ-1180".into()
            }
        );
        let custom = target("https://tickets.example.org/t/A12").unwrap();
        assert_eq!(custom.reference, "TICKET-A12");
        assert_eq!(custom.route, TargetRoute::LinkOnly);
        // A browse page of the Jira site without a pattern, as a fetched issue remembers it.
        let heuristic = target("https://jira.example.com/browse/OPS-7").unwrap();
        assert_eq!(heuristic.reference, "OPS-7");
        assert!(matches!(heuristic.route, TargetRoute::Jira { .. }));
        assert_eq!(target("https://example.com/docs/page"), None);
    }

    #[test]
    fn host_text_is_one_bounded_line_without_controls() {
        assert_eq!(card_line("  Fix\tthe\n\nbug  ", 40), "Fix the bug");
        assert_eq!(
            card_line("a\u{202E}evil\u{2066}x\u{200B}y", 40),
            "a evil x y"
        );
        assert_eq!(card_line("abcdefghij", 5), "abcd…");
        // Selectors that say how a character is drawn, and the tags a flag is made of.
        let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
        for whole in [
            "辻\u{E0100}さん",
            "葛\u{FE00}城",
            "ᠭ\u{180B}ᠠ",
            "❤\u{FE0F}",
            england,
        ] {
            assert_eq!(card_line(whole, 40), whole);
        }
        assert_eq!(card_line("\u{1b}[31mred", 40), "[31mred");
    }

    #[test]
    fn an_excerpt_is_plain_text_without_html_or_code_blocks() {
        let md = "## Heading\n\nSome **bold** and `code`.\n\n<script>alert(1)</script>\n\n\
                  ```\nfn hidden() {}\n```\n\n![img](x.png) After <b>tag</b>.";
        assert_eq!(excerpt(md, 200), "Heading Some bold and code. After tag.");
        let long = "word ".repeat(500);
        assert!(excerpt(&long, 50).chars().count() <= 50);
        // Hostile input stays bounded and quick.
        let hostile = "[".repeat(200_000);
        let started = Instant::now();
        assert!(excerpt(&hostile, 280).chars().count() <= 280);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn local_details_come_from_the_context_and_the_queue_without_a_request() {
        let context = crate::providers::sample_review_context();
        let own = target("https://github.com/acme/widgets/pull/42").unwrap();
        let details = local_card(&own, &context, None, None).unwrap();
        assert_eq!(details.title, "PROJ-1234: Fix login redirect loop");
        assert_eq!(details.ci, Some(CiRollup::Passing));
        assert_eq!(
            details.branches,
            Some(("main".into(), "feature/proj-1234-fix-login".into()))
        );
        let issue = target("https://github.com/acme/widgets/issues/37").unwrap();
        let details = local_card(&issue, &context, None, None).unwrap();
        assert_eq!(details.title, "Redirect loop on an expired session");
        assert_eq!(details.state, Some(CardState::Open));
        let unknown = target("https://github.com/acme/platform/pull/12").unwrap();
        assert_eq!(local_card(&unknown, &context, None, None), None);

        let queue = crate::review_queue::sample::sample_queue(
            crate::review_queue::sample::SampleQueue::Rows,
        );
        let row = queue
            .all_rows()
            .next()
            .expect("the sample queue has rows")
            .clone();
        let url = format!(
            "https://{}/{}/pull/{}",
            row.item.key.host, row.item.key.repo_path, row.item.key.number
        );
        let listed = target(&url).unwrap();
        let details = local_card(&listed, &context, Some(&queue), None).unwrap();
        assert_eq!(details.title, card_line(&row.item.title, MAX_TITLE_CHARS));
        assert_eq!(
            details.author.as_deref(),
            Some(row.item.author.login.as_str())
        );
    }

    #[test]
    fn a_link_is_fetched_once_after_the_dwell_and_its_outcome_is_kept() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let pr = target("https://github.com/acme/platform/pull/12").unwrap();
        let clock = sample_clock();
        assert!(previews.hover(Some(pr.clone()), None, start));
        // Before the dwell: no card, nothing to fetch.
        assert_eq!(previews.card(start, &clock), None);
        assert_eq!(previews.due(start + Duration::from_millis(100)), None);
        assert_eq!(
            previews.next_wake(start + Duration::from_millis(100)),
            Some(DWELL - Duration::from_millis(100))
        );
        let later = start + DWELL;
        assert_eq!(previews.due(later), Some(pr.clone()));
        // Asked once only.
        assert_eq!(previews.due(later), None);
        assert_eq!(
            previews.card(later, &clock).unwrap().body,
            CardBody::Loading
        );
        assert!(previews.answer(
            &pr.url,
            FetchOutcome::Found(Box::new(sample::pull_request_details())),
            later
        ));
        let card = previews.card(later, &clock).unwrap();
        assert_eq!(card.title(), "Share the session refresh with the gateway");
        // Leaving and coming back shows the kept details and asks nothing.
        previews.hover(None, None, later);
        assert_eq!(previews.card(later, &clock), None);
        previews.hover(Some(pr.clone()), None, later);
        assert_eq!(previews.due(later + DWELL), None);
        assert!(matches!(
            previews.card(later + DWELL, &clock).unwrap().body,
            CardBody::Ready(_)
        ));
    }

    #[test]
    fn a_failure_is_kept_until_the_host_takes_requests_again() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let clock = sample_clock();
        let pr = target("https://github.com/acme/platform/pull/12").unwrap();
        previews.peek(pr.clone(), None, start);
        assert_eq!(previews.due(start), Some(pr.clone()));
        let wall = clock.now();
        previews.answer_at(
            &pr.url,
            FetchOutcome::Failed {
                kind: ProviderErrorKind::RateLimited,
                retry_at: Some(wall + chrono::Duration::minutes(5)),
            },
            start,
            wall,
        );
        let card = previews.card(start, &clock).unwrap();
        assert_eq!(
            card.note(),
            Some("GitHub's request limit is used up until 11:05.")
        );
        assert_eq!(previews.due(start + Duration::from_secs(60)), None);
        assert_eq!(previews.due(start + Duration::from_secs(301)), Some(pr));
    }

    #[test]
    fn a_link_no_provider_knows_is_a_fallback_without_a_request() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let custom = target("https://tickets.example.org/t/A12").unwrap();
        previews.peek(custom, None, start);
        assert_eq!(previews.due(start), None);
        let card = previews.card(start, &sample_clock()).unwrap();
        assert_eq!(
            card.note(),
            Some("No provider fetches details from tickets.example.org.")
        );
        assert_eq!(card.heading(), "Issue · TICKET-A12");
    }

    #[test]
    fn local_details_show_at_once_and_are_never_fetched() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let issue = target("https://github.com/acme/widgets/issues/37").unwrap();
        previews.hover(Some(issue), Some(sample::issue_details()), start);
        assert!(previews.card(start, &sample_clock()).is_some());
        assert_eq!(previews.due(start + DWELL * 2), None);
        assert_eq!(previews.next_wake(start), None);
    }

    #[test]
    fn what_is_known_about_a_row_waits_for_the_dwell_and_is_never_fetched() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let clock = sample_clock();
        let row = sample::pull_request_target();
        previews.rest_on(row.clone(), sample::pull_request_details(), start);
        let early = start + DWELL / 2;
        assert_eq!(previews.card(early, &clock), None);
        assert!(!previews.is_showing(early));
        assert_eq!(previews.next_wake(early), Some(DWELL - DWELL / 2));
        let late = start + DWELL;
        assert!(previews.is_showing(late));
        assert!(previews.card(late, &clock).is_some());
        assert_eq!(previews.next_wake(late), None);
        assert_eq!(previews.due(late + DWELL), None);

        // An outcome kept for a link to the same pull request does not shorten the wait.
        previews.answer(&row.url, FetchOutcome::NotFound, late);
        previews.rest_on(row, sample::pull_request_details(), late);
        assert_eq!(previews.card(late, &clock), None);
        assert!(!previews.is_showing(late));
    }

    #[test]
    fn the_card_reads_the_same_in_both_apps() {
        let (previews, now) = sample::previews(sample::SampleCard::PullRequest);
        let card = previews.card(now, &sample_clock()).unwrap();
        assert_eq!(
            card.text(&sample_clock()),
            "Pull request · acme/platform#12\n\
             Open\n\
             Share the session refresh with the gateway\n\
             by maintainer · assigned to reviewer\n\
             main ← feature/shared-refresh\n\
             +182 −40 · 6 files · CI passing\n\
             labels: auth, backend\n\
             updated 2h ago\n\
             Moves the refresh into platform::session, so the gateway and the widgets service \
             refresh a cookie the same way.\n\
             https://github.com/acme/platform/issues/12"
        );
    }

    #[test]
    fn the_cache_is_bounded() {
        let mut previews = LinkPreviews::default();
        let now = Instant::now();
        for n in 0..(MAX_CACHED + 10) {
            previews.answer(
                &format!("https://github.com/a/b/issues/{n}"),
                FetchOutcome::NotFound,
                now,
            );
        }
        assert_eq!(previews.cache.len(), MAX_CACHED);
    }

    #[test]
    fn a_token_goes_only_to_the_configured_host_or_a_login_gh_keeps_for_that_host() {
        let unset = GitHubConfig::default();
        let configured = |_: &str, _: &GitHubConfig| Some("home-token".to_string());
        let no_login = |_: &str, _: &GitHubConfig| None;
        // github.com is the home host while `[github] host` is unset.
        assert_eq!(
            link_token("GitHub.com", &unset, configured, no_login),
            Ok(Some("home-token".into()))
        );
        // A host a link names gets no configured token: without a stored login it is not
        // asked at all.
        let refused = link_token(
            "github.evil.example",
            &unset,
            |_, _| panic!("the configured token is never looked up for another host"),
            no_login,
        );
        assert_eq!(
            refused,
            Err(FetchOutcome::Failed {
                kind: ProviderErrorKind::Unauthenticated,
                retry_at: None
            })
        );
        let stored = |host: &str, _: &GitHubConfig| Some(format!("login-of-{host}"));
        assert_eq!(
            link_token("ghe.corp", &unset, configured, stored),
            Ok(Some("login-of-ghe.corp".into()))
        );
        // With an enterprise host configured, github.com is the other host.
        let enterprise = GitHubConfig {
            host: Some("ghe.corp".into()),
            ..GitHubConfig::default()
        };
        assert!(link_token("github.com", &enterprise, configured, no_login).is_err());
        assert_eq!(
            link_token("ghe.corp", &enterprise, configured, no_login),
            Ok(Some("home-token".into()))
        );
    }

    #[test]
    fn a_browse_page_is_jira_only_on_the_configured_site() {
        let on_other = target("https://evil.example/browse/SEC-1").unwrap();
        assert_eq!(on_other.route, TargetRoute::LinkOnly);
        let no_site =
            LinkTarget::from_url("https://evil.example/browse/SEC-1", &resolver(), None, None)
                .unwrap();
        assert_eq!(no_site.route, TargetRoute::LinkOnly);
    }

    #[test]
    fn the_address_line_is_one_bounded_line_without_controls() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let long = format!(
            "https://github.com/acme/widgets/issues/37#\u{202E}gnp.{}",
            "x".repeat(4000)
        );
        let issue = target(&long).unwrap();
        previews.hover(Some(issue), Some(sample::issue_details()), start);
        let url = previews.card(start, &sample_clock()).unwrap().url();
        assert!(!url.contains('\u{202E}'));
        assert_eq!(url.chars().count(), MAX_URL_CHARS);
        assert!(url.ends_with('…'));
    }

    #[test]
    fn a_host_that_will_not_answer_is_not_asked_for_other_links_until_it_will() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let clock = sample_clock();
        let wall = clock.now();
        let first = target("https://github.com/acme/platform/pull/12").unwrap();
        previews.peek(first.clone(), None, start);
        assert_eq!(previews.due(start), Some(first.clone()));
        previews.answer_at(
            &first.url,
            FetchOutcome::Failed {
                kind: ProviderErrorKind::RateLimited,
                retry_at: Some(wall + chrono::Duration::minutes(5)),
            },
            start,
            wall,
        );
        let second = target("https://github.com/acme/widgets/issues/40").unwrap();
        previews.peek(second.clone(), None, start);
        assert_eq!(previews.due(start), None);
        assert_eq!(
            previews.card(start, &clock).unwrap().note(),
            Some("GitHub's request limit is used up until 11:05.")
        );
        // A tracker on another host is still asked.
        let jira = target("https://jira.example.com/browse/PROJ-1180").unwrap();
        previews.peek(jira.clone(), None, start);
        assert_eq!(previews.due(start), Some(jira));
        // Once the limit is over, the host is asked again.
        previews.peek(second.clone(), None, start);
        assert_eq!(previews.due(start + Duration::from_secs(301)), Some(second));
    }

    #[test]
    fn a_host_signed_out_or_out_of_reach_is_shared_with_the_details_and_a_rate_limit_is_not() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let wall = sample_clock().now();
        let first = target("https://github.com/acme/platform/pull/12").unwrap();
        previews.peek(first.clone(), None, start);
        assert_eq!(previews.due(start), Some(first.clone()));
        previews.answer_at(
            &first.url,
            FetchOutcome::Failed {
                kind: ProviderErrorKind::RateLimited,
                retry_at: Some(wall + chrono::Duration::minutes(5)),
            },
            start,
            wall,
        );
        assert_eq!(
            previews.take_holds(),
            Vec::new(),
            "REST's budget is not GraphQL's"
        );

        let mut previews = LinkPreviews::default();
        previews.peek(first.clone(), None, start);
        assert_eq!(previews.due(start), Some(first.clone()));
        previews.answer(
            &first.url,
            FetchOutcome::Failed {
                kind: ProviderErrorKind::Unreachable,
                retry_at: None,
            },
            start,
        );
        assert_eq!(
            previews.take_holds(),
            vec![HostHold {
                host: "github.com".to_string(),
                kind: ProviderErrorKind::Unreachable,
            }]
        );
        assert_eq!(previews.take_holds(), Vec::new(), "said once");

        // A Jira failure is not GitHub's.
        let jira = target("https://jira.example.com/browse/PROJ-1180").unwrap();
        previews.peek(jira.clone(), None, start);
        assert_eq!(previews.due(start), Some(jira.clone()));
        previews.answer(
            &jira.url,
            FetchOutcome::Failed {
                kind: ProviderErrorKind::Unauthenticated,
                retry_at: None,
            },
            start,
        );
        assert_eq!(previews.take_holds(), Vec::new());
    }

    #[test]
    fn a_hold_the_details_found_keeps_that_host_s_links_for_the_retry_time_only() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let clock = sample_clock();
        let signed_out = HostHold::of("github.com", ProviderErrorKind::Unauthenticated).unwrap();
        previews.hold(&signed_out, start);
        assert_eq!(previews.take_holds(), Vec::new(), "never told back");
        let pr = target("https://github.com/acme/platform/pull/12").unwrap();
        previews.peek(pr.clone(), None, start);
        assert_eq!(previews.due(start), None);
        assert_eq!(
            previews.card(start, &clock).unwrap().note(),
            Some("Not signed in to GitHub.")
        );
        // Another host is asked.
        let other = LinkTarget::from_url(
            "https://ghe.acme.test/acme/app/pull/3",
            &resolver(),
            None,
            Some("ghe.acme.test"),
        )
        .unwrap();
        previews.peek(other.clone(), None, start);
        assert_eq!(previews.due(start), Some(other));
        let issue = target("https://github.com/acme/widgets/issues/40").unwrap();
        previews.peek(issue.clone(), None, start);
        assert_eq!(previews.due(start + RETRY_AFTER_FAILURE), Some(issue));

        // A rate limit of GraphQL's leaves REST alone.
        let mut previews = LinkPreviews::default();
        let limited = HostHold {
            host: "github.com".to_string(),
            kind: ProviderErrorKind::RateLimited,
        };
        previews.hold(&limited, start);
        previews.peek(pr.clone(), None, start);
        assert_eq!(previews.due(start), Some(pr.clone()));

        // A longer hold already kept stays.
        let mut previews = LinkPreviews::default();
        let wall = clock.now();
        previews.peek(pr.clone(), None, start);
        assert_eq!(previews.due(start), Some(pr.clone()));
        previews.answer_at(
            &pr.url,
            FetchOutcome::Failed {
                kind: ProviderErrorKind::RateLimited,
                retry_at: Some(wall + chrono::Duration::minutes(10)),
            },
            start,
            wall,
        );
        previews.hold(&signed_out, start);
        let issue = target("https://github.com/acme/widgets/issues/41").unwrap();
        previews.peek(issue.clone(), None, start);
        assert_eq!(previews.due(start + RETRY_AFTER_FAILURE), None);
        assert_eq!(
            previews.card(start, &clock).unwrap().note(),
            Some("GitHub's request limit is used up until 11:10.")
        );
    }

    #[test]
    fn the_details_the_review_queue_read_make_a_richer_card_than_its_row() {
        let context = ExternalReviewContext::default();
        let queue = crate::review_queue::sample::sample_queue(
            crate::review_queue::sample::SampleQueue::Rows,
        );
        let rows: Vec<_> = queue.all_rows().cloned().collect();
        let details = crate::review_queue::sample::sample_details(&rows, false);
        let row = rows
            .iter()
            .find(|r| r.item.key.repo_path == "acme/app" && r.item.key.number == 412)
            .expect("the sample queue lists acme/app#412");
        let url = format!(
            "https://{}/{}/pull/{}",
            row.item.key.host, row.item.key.repo_path, row.item.key.number
        );
        let listed = target(&url).unwrap();
        let card = local_card(&listed, &context, Some(&queue), Some(&details)).unwrap();
        let read = details.detail(&row.item.key).unwrap();
        assert!(
            !card.excerpt.is_empty(),
            "the description the row does not have"
        );
        assert_eq!(
            card.branches,
            Some((
                card_line(&read.detail.base_ref, MAX_NAME_CHARS),
                card_line(&read.detail.head_ref, MAX_NAME_CHARS)
            ))
        );
        assert_eq!(
            card.author.as_deref(),
            Some(row.item.author.login.as_str()),
            "the row's"
        );
        // Without the details, the row's card.
        let plain = local_card(&listed, &context, Some(&queue), None).unwrap();
        assert!(plain.excerpt.is_empty());
    }

    #[test]
    fn with_no_review_open_no_mcp_server_is_started_for_a_jira_link() {
        let mut config = AppConfig::default();
        config.atlassian.backend = AtlassianBackend::Mcp;
        config.atlassian.base_url = Some("https://jira.example.com".to_string());
        config.mcp_servers.insert(
            "atlassian".to_string(),
            crate::config::McpServerConfig::Stdio {
                command: "/bin/false".to_string(),
                args: Vec::new(),
                env: Default::default(),
            },
        );
        let jira = target("https://jira.example.com/browse/PROJ-1180").unwrap();
        assert_eq!(
            fetch_details(&jira, &FetchSetup::without_review(&config)),
            FetchOutcome::NoProvider
        );
    }

    #[test]
    fn a_kept_outcome_that_runs_out_under_the_pointer_wakes_the_app_to_ask_again() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let pr = target("https://github.com/acme/platform/pull/12").unwrap();
        previews.peek(pr.clone(), None, start);
        assert_eq!(previews.due(start), Some(pr.clone()));
        assert_eq!(previews.next_wake(start), None);
        previews.answer(&pr.url, FetchOutcome::NotFound, start);
        assert_eq!(
            previews.next_wake(start + Duration::from_secs(1)),
            Some(RETRY_AFTER_NOT_FOUND - Duration::from_secs(1))
        );
        assert_eq!(
            previews.due(start + RETRY_AFTER_NOT_FOUND),
            Some(pr.clone())
        );
    }

    #[test]
    fn a_card_counts_as_shown_only_once_it_is_drawn() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let pr = target("https://github.com/acme/platform/pull/12").unwrap();
        previews.hover(Some(pr), None, start);
        assert!(previews.hovered().is_some());
        assert!(!previews.is_showing(start));
        assert!(previews.is_showing(start + DWELL));
    }

    #[test]
    fn fetches_run_off_the_calling_thread_and_report_their_outcome_once() {
        let mut fetches = LinkCardFetches::default();
        let (release, gate) = mpsc::channel::<()>();
        fetches.push(LinkCardFetch::run("https://a/1".into(), move || {
            let _ = gate.recv();
            FetchOutcome::NotFound
        }));
        for n in 2..=LinkCardFetches::MAX_RUNNING {
            fetches.push(LinkCardFetch::run(format!("https://a/{n}"), || {
                FetchOutcome::NoProvider
            }));
        }
        assert!(fetches.is_full());
        // The held fetch is still on its way; the others answer.
        let mut done = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while done.len() < LinkCardFetches::MAX_RUNNING - 1 && Instant::now() < deadline {
            done.extend(fetches.poll());
            thread::yield_now();
        }
        assert_eq!(done.len(), LinkCardFetches::MAX_RUNNING - 1);
        assert!(!fetches.is_full() && !fetches.is_empty());
        release.send(()).unwrap();
        let mut last = Vec::new();
        while last.is_empty() && Instant::now() < deadline {
            last = fetches.poll();
            thread::yield_now();
        }
        assert_eq!(
            last,
            vec![("https://a/1".to_string(), FetchOutcome::NotFound)]
        );
        assert!(fetches.is_empty());
        // A fetch whose thread ended without an answer reads as a failure, not a hang.
        let gone = LinkCardFetch::run("https://a/x".into(), || panic!("lost"));
        let mut outcome = None;
        while outcome.is_none() && Instant::now() < deadline {
            outcome = gone.poll();
            thread::yield_now();
        }
        assert!(matches!(outcome, Some(FetchOutcome::Failed { .. })));
    }

    #[test]
    fn a_host_is_read_only_when_it_is_a_plain_host_name() {
        assert_eq!(url_host("https://GitHub.com/a"), Some("github.com".into()));
        assert_eq!(url_host("https://ghe.corp:8443/a"), Some("ghe.corp".into()));
        // User information: a browser opens the host after the `@`.
        assert_eq!(url_host("https://github.com:x@evil.example/a"), None);
        assert_eq!(url_host("https://jira.example.com@evil.example/a"), None);
        assert_eq!(url_host("https://evil\u{202E}moc.buhtig/a"), None);
        assert_eq!(
            target("https://github.com:x@evil.example/acme/widgets/pull/42"),
            None
        );
        let spoof = target("https://jira.example.com:x@evil.example/browse/SEC-1").unwrap();
        assert_eq!(spoof.route, TargetRoute::LinkOnly);
        assert_eq!(target("https://github.com/../widgets/issues/3"), None);
    }

    #[test]
    fn the_host_named_in_a_fallback_is_plain_and_bounded() {
        let mut previews = LinkPreviews::default();
        let start = Instant::now();
        let bidi = target("https://evil\u{202E}moc.buhtig/browse/SEC-1").unwrap();
        previews.peek(bidi, None, start);
        assert_eq!(previews.due(start), None);
        let note = previews
            .card(start, &sample_clock())
            .unwrap()
            .note()
            .unwrap()
            .to_string();
        assert_eq!(note, "No provider fetches details from the tracker.");
        let long = format!("https://{}.example/browse/SEC-1", "a".repeat(200));
        let long = target(&long).unwrap();
        assert!(long.host().chars().count() <= MAX_NAME_CHARS);
    }

    #[test]
    fn the_review_s_own_details_are_not_shown_for_the_same_name_on_another_host() {
        let github = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "widgets".into(),
        };
        let foreign = target("https://github.evil.example/acme/widgets/issues/37").unwrap();
        assert_eq!(
            local_issue_key(&foreign, Some(&github)).as_deref(),
            Some("acme/widgets#37")
        );
        let own = target("https://github.com/acme/widgets/issues/37").unwrap();
        assert_eq!(local_issue_key(&own, Some(&github)).as_deref(), Some("#37"));
    }

    #[test]
    fn a_browse_page_of_another_host_never_shows_the_review_s_issue() {
        let context = crate::providers::sample_review_context();
        let foreign = target("https://evil.example/browse/PROJ-1234").unwrap();
        assert_eq!(foreign.route, TargetRoute::LinkOnly);
        assert!(context.issues.iter().any(|i| i.display_key == "PROJ-1234"));
        assert_eq!(local_card(&foreign, &context, None, None), None);
    }

    #[test]
    fn a_path_is_read_only_after_the_authority() {
        assert_eq!(target("https://github.com?x=/acme/widgets/issues/3"), None);
        assert_eq!(target("https://jira.example.com#/browse/SEC-1"), None);
        assert!(target("https://github.com/acme/widgets/issues/3?x=1").is_some());
    }

    #[test]
    fn a_fetch_that_panics_still_wakes_the_frontend() {
        let (woke, waited) = mpsc::channel();
        let fetch = LinkCardFetch::run_then(
            "https://a/1".into(),
            || panic!("lost"),
            move || {
                let _ = woke.send(());
            },
        );
        waited.recv_timeout(Duration::from_secs(5)).expect("woken");
        assert!(matches!(fetch.poll(), Some(FetchOutcome::Failed { .. })));
    }
}
