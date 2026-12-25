//! GitHub Pull Request provider implementations:
//! - [`GitHubRestProvider`]: default backend using `gh auth token` (with `GITHUB_TOKEN` /
//!   config `token_env` / macOS Keychain fallback) against GitHub.com and GitHub Enterprise Server.
//! - [`GitHubMcpProvider`]: opt-in backend talking to a configured GitHub MCP server via
//!   [`crate::mcp_client::McpClient`].
//!
//! Enforces `AGENTS.md` Core Invariant #7: write methods (`publish_review`, `reply_to_thread`,
//! `set_thread_resolved`) are only invoked after explicit human confirmation in the UI/CLI.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Duration as TimeDelta, Local, NaiveDateTime, Offset, Utc};
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::autolinks::{self, Autolink};
use crate::config::{GitHubConfig, McpServerConfig, resolve_secret_spec};
use crate::error::{CoreError, Result};
use crate::issue_links::{LinkPatterns, MAX_HOST_PATTERNS};
use crate::issues::state as issues_state;
use crate::issues::{IssueId, IssueKind, SubIssueProgress, parse_tasks};
use crate::link_preview::{CardDetails, CardKind, CardState};
use crate::mcp_client::{McpClient, McpToolInfo};
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::providers::facts::{latest_verdicts, seconds_between};
use crate::providers::{
    ChecksRead, CiCheck, DiscussionCut, IssueInfo, IssueTrackerProvider, LinkPatternProvider,
    MAX_CONVERSATION_COMMENTS, MAX_REST_REVIEW_COMMENTS, MAX_REVIEW_SUMMARIES, MAX_REVIEW_THREADS,
    MAX_THREAD_COMMENTS, PrDiscussion, PrFacts, PrReviewSummary, PrReviewThread, PrThreadComment,
    PublishReviewRequest, PullRequestInfo, PullRequestLookup, PullRequestProvider, ReviewState,
    ReviewVerdict, ReviewerVerdict,
};
use crate::references::{clip_at_word, github_issue_number};
use crate::review_queue::DiffSize;
use crate::review_queue::text::clipped_line;
use crate::store::DiffSide;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// Nodes asked for per GraphQL page: GitHub's largest.
const GRAPHQL_PAGE: usize = 100;
/// Items asked for per REST page: GitHub's largest.
const REST_PAGE: usize = 100;
/// The most pages read of each of the two lists a commit's checks are in.
const MAX_CHECK_PAGES: usize = 10;
/// The most review comments read over REST, which lists them flat across all threads.
/// The most pages of one list read over REST without a GitHub login. GitHub allows an
/// anonymous client 60 requests an hour; opening a pull request takes a few besides these.
const ANONYMOUS_REST_PAGES: usize = 3;

/// The fields of a review comment read over GraphQL. Its diff hunk is read once per thread,
/// from the first comment (`firstComment` in [`THREADS_QUERY`]).
macro_rules! comment_fields {
    () => {
        "id url body createdAt author { login } pullRequestReview { databaseId }"
    };
}

const THREADS_QUERY: &str = concat!(
    "query($owner: String!, $repo: String!, $number: Int!, $first: Int!, $after: String) {
    repository(owner: $owner, name: $repo) { pullRequest(number: $number) {
        reviewThreads(first: $first, after: $after) {
            pageInfo { hasNextPage endCursor }
            nodes {
                id isResolved isOutdated path line originalLine diffSide
                viewerCanResolve viewerCanUnresolve
                firstComment: comments(first: 1) { nodes { diffHunk } }
                comments(first: 100) {
                    totalCount
                    pageInfo { hasNextPage endCursor }
                    nodes { ",
    comment_fields!(),
    " }
                }
            }
        }
    } }
}"
);

const THREAD_COMMENTS_QUERY: &str = concat!(
    "query($id: ID!, $first: Int!, $after: String) {
    node(id: $id) { ... on PullRequestReviewThread {
        comments(first: $first, after: $after) {
            pageInfo { hasNextPage endCursor }
            nodes { ",
    comment_fields!(),
    " }
        }
    } }
}"
);

const REVIEWS_QUERY: &str =
    "query($owner: String!, $repo: String!, $number: Int!, $first: Int!, $after: String) {
    repository(owner: $owner, name: $repo) { pullRequest(number: $number) {
        reviews(first: $first, after: $after) {
            pageInfo { hasNextPage endCursor }
            nodes { id url state body submittedAt author { login } }
        }
    } }
}";

/// Conversation comments are `IssueComment`s, which have no diff and no review.
const CONVERSATION_QUERY: &str =
    "query($owner: String!, $repo: String!, $number: Int!, $first: Int!, $after: String) {
    repository(owner: $owner, name: $repo) { pullRequest(number: $number) {
        comments(first: $first, after: $after) {
            pageInfo { hasNextPage endCursor }
            nodes { id url body createdAt author { login } }
        }
    } }
}";

const RATE_LIMIT_REMAINING: &str = "X-RateLimit-Remaining";
const RATE_LIMIT_RESET: &str = "X-RateLimit-Reset";
const RETRY_AFTER: &str = "Retry-After";

/// What the app says when GitHub refuses a request for want of a login.
pub(crate) const GITHUB_SIGN_IN: &str =
    "GitHub authentication required: run `gh auth login` or set GITHUB_TOKEN";

/// What a GitHub response means as a failure, independent of the request it answered: `None`
/// when it is not one. `has_token` says whether the request carried a login, which tells a
/// refused request from a signed-out one; `now` fixes the instant a `Retry-After` counts from.
fn classify_response(
    status: u16,
    headers: &HeaderMap,
    body: &str,
    has_token: bool,
    now: DateTime<Utc>,
) -> Option<(ProviderErrorKind, Option<DateTime<Utc>>)> {
    let parsed = serde_json::from_str::<Value>(body).ok();
    classify(status, headers, parsed.as_ref(), body, has_token, now)
}

/// [`classify_response`] on a body that was already parsed, so a caller reads an answer once.
fn classify(
    status: u16,
    headers: &HeaderMap,
    parsed: Option<&Value>,
    body: &str,
    has_token: bool,
    now: DateTime<Utc>,
) -> Option<(ProviderErrorKind, Option<DateTime<Utc>>)> {
    let rate_limited = || {
        Some((
            ProviderErrorKind::RateLimited,
            rate_limit_retry_at(headers, body, now),
        ))
    };

    if (200..300).contains(&status) {
        // A GraphQL answer is a 200 even when it failed: the kind is in its `errors`.
        return match parsed {
            Some(value) if has_graphql_rate_limit(value) => rate_limited(),
            Some(_) => None,
            None if body.trim().is_empty() => None,
            None => Some((ProviderErrorKind::Unreachable, None)),
        };
    }
    if status == 401 {
        return Some((ProviderErrorKind::Unauthenticated, None));
    }
    if status == 429 {
        return rate_limited();
    }
    if status == 403 {
        if headers.contains_key(RETRY_AFTER)
            || header_number(headers, RATE_LIMIT_REMAINING) == Some(0)
            || is_secondary_rate_limit(body)
        {
            return rate_limited();
        }
        return Some((
            if has_token {
                ProviderErrorKind::Forbidden
            } else {
                ProviderErrorKind::Unauthenticated
            },
            None,
        ));
    }
    if status == 404 {
        return Some((ProviderErrorKind::NotFound, None));
    }
    if (500..600).contains(&status) {
        return Some((ProviderErrorKind::Unreachable, None));
    }
    Some((ProviderErrorKind::Other, None))
}

/// When a rate-limited request may be sent again, by one order for every rate limit:
/// `Retry-After` first, then `X-RateLimit-Reset` once the allowance is spent, then the wait a
/// secondary limit asks for, else no time at all. Every header value is read without trusting
/// it: a malformed, negative or oversized one gives no time, never a panic.
fn rate_limit_retry_at(
    headers: &HeaderMap,
    body: &str,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    after_retry_after(headers, now)
        .or_else(|| reset_at(headers, now))
        .or_else(|| {
            is_secondary_rate_limit(body)
                .then(|| now.checked_add_signed(TimeDelta::seconds(60)))
                .flatten()
        })
}

/// Whether a GraphQL answer carries an error of `type: "RATE_LIMITED"`, which GitHub sends
/// with HTTP 200 like any other answer.
fn has_graphql_rate_limit(value: &Value) -> bool {
    value
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| {
            errors.iter().any(|error| {
                error
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("RATE_LIMITED"))
            })
        })
}

/// Whether a refused request says GitHub's secondary rate limit is what refused it.
fn is_secondary_rate_limit(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    body.contains("secondary rate limit") || body.contains("secondary-rate-limit")
}

fn header_number(headers: &HeaderMap, name: &str) -> Option<i64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// The instant `X-RateLimit-Reset` names, in epoch seconds, and only once the allowance is
/// spent: a reset with requests left says nothing about when requests are accepted again.
fn reset_at(headers: &HeaderMap, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if header_number(headers, RATE_LIMIT_REMAINING) != Some(0) {
        return None;
    }
    let seconds = header_number(headers, RATE_LIMIT_RESET)?;
    future(DateTime::from_timestamp(seconds, 0), now)
}

/// The instant a `Retry-After` names, in seconds from `now` or as an HTTP date.
fn after_retry_after(headers: &HeaderMap, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<i64>() {
        if seconds < 0 {
            return None;
        }
        return future(
            now.checked_add_signed(TimeDelta::try_seconds(seconds)?),
            now,
        );
    }
    future(
        DateTime::parse_from_rfc2822(value)
            .ok()
            .map(|at| at.with_timezone(&Utc)),
        now,
    )
}

/// How far ahead a rate limit may name a time. A farther value is not to be trusted, and a
/// far year would be written without one.
const MAX_RATE_LIMIT_AHEAD_DAYS: i64 = 30;

/// Said when a rate limit names no usable time.
const RATE_LIMIT_NO_TIME: &str = "GitHub's request limit is used up. Try again in a few minutes.";

/// `at` when it lies within the horizon ahead of `now`: a time that has passed, or one so far
/// ahead that its local date could not be named, says nothing about when to try again.
fn future(at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let horizon = now.checked_add_signed(TimeDelta::days(MAX_RATE_LIMIT_AHEAD_DAYS))?;
    at.filter(|at| *at > now && *at <= horizon)
}

/// What a rate-limited request tells the user: when it may be tried again, named in `tz`, or
/// that the limit is simply used up. It says nothing about whether anything was changed,
/// because the same sentence follows a read and a write. `now` fixes what counts as later
/// today, so a test can fix the instant and the zone.
fn rate_limit_message<Tz: chrono::TimeZone>(
    retry_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    tz: &Tz,
) -> String {
    let Some(at) = retry_at
        .filter(|at| *at > now)
        .and_then(|at| local_time(at, tz))
    else {
        return RATE_LIMIT_NO_TIME.to_string();
    };
    let Some(now) = local_time(now, tz) else {
        return RATE_LIMIT_NO_TIME.to_string();
    };
    let until = if at.date() == now.date() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%a %-d %b %H:%M").to_string()
    };
    format!("GitHub's request limit is used up until {until}. Try again then.")
}

/// `at` in `tz` as a local wall-clock time, or `None` when the offset takes it outside the
/// range `NaiveDateTime` can name. The conversion is checked, because a far instant plus a
/// positive offset would otherwise panic.
fn local_time<Tz: chrono::TimeZone>(at: DateTime<Utc>, tz: &Tz) -> Option<NaiveDateTime> {
    let offset = tz.offset_from_utc_datetime(&at.naive_utc());
    let seconds = i64::from(offset.fix().local_minus_utc());
    at.naive_utc()
        .checked_add_signed(TimeDelta::try_seconds(seconds)?)
}

/// The sentence a GitHub failure shows for a kind that GitHub itself reported. A rate limit is
/// never asked for here: it is built by [`rate_limit_message`].
fn failure_message(
    kind: ProviderErrorKind,
    method: &str,
    url: &str,
    status: u16,
    body: &str,
) -> String {
    match kind {
        ProviderErrorKind::Unauthenticated => GITHUB_SIGN_IN.to_string(),
        ProviderErrorKind::Forbidden => format!(
            "GitHub refused the request for {url} (HTTP {status}: {}). The GitHub token in \
             use is not allowed to do this: run `gh auth login`, or set GITHUB_TOKEN to a \
             token that has access.",
            github_error_message(body)
        ),
        ProviderErrorKind::NotFound => format!(
            "GitHub has nothing at {url} (HTTP {status}: {}).",
            github_error_message(body)
        ),
        ProviderErrorKind::Unreachable if (500..600).contains(&status) => format!(
            "GitHub API {method} {url} returned {status}: {}. It may be down or behind a \
             proxy; try again later.",
            truncate_error(body)
        ),
        ProviderErrorKind::Unreachable => not_its_api_sentence(method, url),
        _ => format!(
            "GitHub answered {method} {url} with HTTP {status}: {}.",
            truncate_error(body)
        ),
    }
}

/// The sentence for an answer that is not GitHub's API at all.
fn not_its_api_sentence(method: &str, url: &str) -> String {
    format!(
        "GitHub API {method} {url} answered with something that is not its API. It may be down \
         or behind a proxy; try again later."
    )
}

/// Parsed GitHub host + owner + repository tuple from a Git remote URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubRepoRef {
    pub host: String,
    pub owner: String,
    pub repo: String,
}

impl GitHubRepoRef {
    /// Returns the REST API base URL for this GitHub host (GitHub.com or GHES).
    pub fn rest_api_base(&self) -> String {
        if self.host.eq_ignore_ascii_case("github.com") {
            "https://api.github.com".to_string()
        } else {
            format!("https://{}/api/v3", self.host)
        }
    }

    /// This repository at the host requests go to: `[github] host` when it is set.
    pub(crate) fn at_configured_host(mut self, cfg: &GitHubConfig) -> Self {
        let set = cfg.host.as_deref().map(|h| h.trim().trim_end_matches('/'));
        if let Some(host) = set.filter(|h| !h.is_empty()) {
            self.host = host.to_ascii_lowercase();
        }
        self
    }

    /// Returns the GraphQL endpoint URL for this GitHub host (GitHub.com or GHES).
    pub fn graphql_url(&self) -> String {
        graphql_url_for_host(&self.host)
    }
}

/// Parses an SSH (`git@host:owner/repo.git`, `ssh://git@host/owner/repo.git`) or HTTPS
/// (`https://host/owner/repo.git`) Git remote URL into a [`GitHubRepoRef`].
pub fn parse_github_remote(url: &str) -> Option<GitHubRepoRef> {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let (host_part, path_part) = if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host_with_port = authority
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(authority);
        let host = host_with_port
            .split_once(':')
            .map(|(h, _)| h)
            .unwrap_or(host_with_port);
        (host, path)
    } else if let Some((left, path)) = trimmed.split_once(':') {
        // SCP-like SSH syntax: git@github.com:owner/repo.git
        let host = left.rsplit_once('@').map(|(_, h)| h).unwrap_or(left);
        (host, path)
    } else {
        return None;
    };

    if host_part.is_empty() || !host_part.contains('.') {
        return None;
    }

    let clean_path = path_part.trim_start_matches('/').trim_end_matches(".git");
    let mut segs = clean_path.split('/').filter(|s| !s.is_empty());
    let owner = segs.next()?.to_string();
    let repo = segs.next()?.to_string();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }

    Some(GitHubRepoRef {
        host: host_part.to_ascii_lowercase(),
        owner,
        repo,
    })
}

/// The GraphQL endpoint of a GitHub host: GitHub.com's own, or the one of a GitHub Enterprise
/// Server at `host`.
pub(crate) fn graphql_url_for_host(host: &str) -> String {
    if host.eq_ignore_ascii_case("github.com") {
        "https://api.github.com/graphql".to_string()
    } else {
        format!("https://{host}/api/graphql")
    }
}

/// What every client of GitHub's API shares, tied to a host but to no repository: the HTTP
/// client, the headers, the login, the error classifier and the sentences of a failure. The
/// per-repository [`GitHubRestProvider`] and the host-scoped Review Queue provider each hold
/// one.
pub(crate) struct GitHubHttp {
    client: Client,
    host: String,
    graphql_url: String,
    token: Option<String>,
}

impl GitHubHttp {
    pub(crate) fn new(host: String, graphql_url: String, token: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .user_agent(format!("glintdiff/{}", crate::APP_VERSION))
            .build()
            .map_err(|e| CoreError::Http(format!("build GitHub HTTP client: {e}")))?;
        Ok(Self {
            client,
            host,
            graphql_url,
            token,
        })
    }

    /// The host failures are reported for.
    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    /// Whether requests carry a login.
    pub(crate) fn has_token(&self) -> bool {
        self.token.is_some()
    }

    fn headers(&self) -> Result<HeaderMap> {
        let mut map = HeaderMap::new();
        map.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        map.insert(
            "X-GitHub-Api-Version",
            HeaderValue::from_static("2022-11-28"),
        );
        if let Some(ref tok) = self.token {
            let val = HeaderValue::from_str(&format!("Bearer {tok}"))
                .map_err(|e| CoreError::Config(format!("invalid GitHub token header: {e}")))?;
            map.insert(AUTHORIZATION, val);
        }
        Ok(map)
    }

    /// A typed provider failure, with the sentence the user sees.
    pub(crate) fn failure(
        &self,
        kind: ProviderErrorKind,
        retry_at: Option<DateTime<Utc>>,
        message: String,
    ) -> CoreError {
        CoreError::ProviderRequest(ProviderError {
            provider: "github".to_string(),
            host: Some(self.host.clone()),
            kind,
            retry_at,
            message,
        })
    }

    pub(crate) fn unauthenticated(&self) -> CoreError {
        self.failure(
            ProviderErrorKind::Unauthenticated,
            None,
            GITHUB_SIGN_IN.to_string(),
        )
    }

    pub(crate) fn rate_limit_error(
        &self,
        retry_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> CoreError {
        let message = rate_limit_message(retry_at, now, &Local);
        self.failure(ProviderErrorKind::RateLimited, retry_at, message)
    }

    /// The failure a successful answer is, or `None` when it answered the request. A GraphQL
    /// answer is a 200 even when it carries a `RATE_LIMITED` error; no other 2xx answer is a
    /// failure.
    fn success_failure(
        &self,
        status: u16,
        headers: &HeaderMap,
        parsed: &Value,
        body: &str,
    ) -> Option<CoreError> {
        let now = Utc::now();
        let (_, retry_at) = classify(
            status,
            headers,
            Some(parsed),
            body,
            self.token.is_some(),
            now,
        )?;
        Some(self.rate_limit_error(retry_at, now))
    }

    /// The kind of a response that is known not to have succeeded: every status outside 2xx
    /// has one.
    pub(crate) fn refusal(
        &self,
        status: u16,
        headers: &HeaderMap,
        body: &str,
        now: DateTime<Utc>,
    ) -> (ProviderErrorKind, Option<DateTime<Utc>>) {
        classify_response(status, headers, body, self.token.is_some(), now)
            .unwrap_or((ProviderErrorKind::Other, None))
    }

    /// The failure a response that did not succeed is, with the sentence for its kind.
    pub(crate) fn refusal_failure(
        &self,
        method: &str,
        url: &str,
        status: u16,
        headers: &HeaderMap,
        body: &str,
    ) -> CoreError {
        let now = Utc::now();
        let (kind, retry_at) = self.refusal(status, headers, body, now);
        if kind == ProviderErrorKind::RateLimited {
            return self.rate_limit_error(retry_at, now);
        }
        self.failure(
            kind,
            retry_at,
            failure_message(kind, method, url, status, body),
        )
    }

    /// A failure to send the request: no connection, or no answer in time. A write that may
    /// have been taken must not say it was not sent.
    fn send_failure(
        &self,
        method: &str,
        url: &str,
        error: &reqwest::Error,
        is_write: bool,
    ) -> CoreError {
        let what = if error.is_timeout() {
            "the request timed out"
        } else if error.is_connect() {
            "the connection failed"
        } else {
            "the request did not get an answer"
        };
        let message = if !is_write || error.is_connect() {
            format!(
                "GitHub could not be reached: {what} for {method} {url}. Check your connection \
                 and try again."
            )
        } else {
            format!(
                "GitHub could not be reached: {what} for {method} {url}. It is not known \
                 whether GitHub took the request: look at the pull request before sending it \
                 again."
            )
        };
        self.failure(ProviderErrorKind::Unreachable, None, message)
    }

    /// A failure to read the answer of a request whose status already arrived.
    fn read_failure(&self, method: &str, url: &str, is_write: bool) -> CoreError {
        let message = if !is_write {
            format!("GitHub answered {method} {url}, but its answer could not be read. Try again.")
        } else {
            format!(
                "GitHub answered {method} {url}, but its answer could not be read. It is not \
                 known whether GitHub took the request: look at the pull request before \
                 sending it again."
            )
        };
        self.failure(ProviderErrorKind::Unreachable, None, message)
    }

    pub(crate) fn not_its_api(&self, method: &str, url: &str) -> CoreError {
        self.failure(
            ProviderErrorKind::Unreachable,
            None,
            not_its_api_sentence(method, url),
        )
    }

    pub(crate) fn get_json(&self, url: &str) -> Result<Value> {
        let (status, headers, text) = self.get_text(url)?;
        if !(200..300).contains(&status) {
            return Err(self.refusal_failure("GET", url, status, &headers, &text));
        }
        let parsed: Value =
            serde_json::from_str(&text).map_err(|_| self.not_its_api("GET", url))?;
        if let Some(error) = self.success_failure(status, &headers, &parsed, &text) {
            return Err(error);
        }
        Ok(parsed)
    }

    pub(crate) fn post_json(&self, url: &str, body: &Value, is_write: bool) -> Result<Value> {
        if self.token.is_none() {
            return Err(self.unauthenticated());
        }
        let resp = self
            .client
            .post(url)
            .headers(self.headers()?)
            .json(body)
            .send()
            .map_err(|e| self.send_failure("POST", url, &e, is_write))?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let text = resp
            .text()
            .map_err(|_| self.read_failure("POST", url, is_write))?;
        if !(200..300).contains(&status) {
            return Err(self.refusal_failure("POST", url, status, &headers, &text));
        }
        if text.trim().is_empty() {
            return Ok(json!({}));
        }
        let parsed: Value =
            serde_json::from_str(&text).map_err(|_| self.not_its_api("POST", url))?;
        if let Some(error) = self.success_failure(status, &headers, &parsed, &text) {
            return Err(error);
        }
        Ok(parsed)
    }

    /// GETs `url` and returns the status, the headers and the body, whatever the status is.
    pub(crate) fn get_text(&self, url: &str) -> Result<(u16, HeaderMap, String)> {
        let resp = self
            .client
            .get(url)
            .headers(self.headers()?)
            .send()
            .map_err(|e| self.send_failure("GET", url, &e, false))?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let text = resp
            .text()
            .map_err(|_| self.read_failure("GET", url, false))?;
        Ok((status, headers, text))
    }

    /// Sends a GraphQL query and returns GitHub's whole answer, `errors` included: a refused
    /// request and a rate limit are failures, an answer that carries other errors is not.
    pub(crate) fn graphql_answer(&self, query: &str, variables: &Value) -> Result<Value> {
        // A mutation's answer may never arrive even though GitHub took it; a read's cannot
        // change anything, so the two are worded differently when the request fails.
        let is_write = query.trim_start().starts_with("mutation");
        self.post_json(
            &self.graphql_url,
            &json!({ "query": query, "variables": variables }),
            is_write,
        )
    }

    /// Runs a GraphQL query, failing on an answer that carries errors.
    pub(crate) fn graphql(&self, query: &str, variables: &Value) -> Result<Value> {
        let resp = self.graphql_answer(query, variables)?;
        if let Some(errors) = resp.get("errors") {
            return Err(CoreError::Provider(format!(
                "GitHub GraphQL query returned errors: {}",
                truncate_error(&errors.to_string())
            )));
        }
        Ok(resp)
    }
}

/// Reads the nodes of the connection at `connection` (a JSON pointer into an answer of `run`)
/// page by page, `page` nodes at a time, and keeps what `take` makes of each, at most `cap` of
/// them: a node `take` turns down does not count against the cap. Returns them with whether
/// there were more. A page that says there are more but brings nothing new (no nodes, or the
/// cursor of the page before) ends the reading as a cut rather than asking for it again.
///
/// Once a node has been turned down, pages are asked for whole rather than only as large as
/// the cap still needs, and no more than `cap + page` nodes are read in all: what is left
/// over then is a cut, so nodes that are turned down never make the reading run on.
pub(crate) fn graphql_pages<T>(
    mut run: impl FnMut(&Value) -> Result<Value>,
    mut variables: Value,
    connection: &str,
    cap: usize,
    page: usize,
    mut take: impl FnMut(Value) -> Option<T>,
) -> Result<(Vec<T>, bool)> {
    let mut nodes = Vec::new();
    let mut cursors: Vec<String> = Vec::new();
    let mut read = 0usize;
    let mut turned_down = false;
    loop {
        let first = if turned_down {
            page
        } else {
            cap.saturating_sub(nodes.len()).clamp(1, page)
        };
        variables["first"] = json!(first);
        let resp = run(&variables)?;
        let conn = resp.pointer(connection).ok_or_else(|| {
            CoreError::Provider(format!("missing {connection} in GraphQL response"))
        })?;
        let batch = conn
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let empty = batch.is_empty();
        let (count, kept_before) = (batch.len(), nodes.len());
        read += count;
        nodes.extend(batch.into_iter().filter_map(&mut take));
        turned_down |= nodes.len() - kept_before < count;
        let more = conn
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if nodes.len() >= cap {
            let cut = more || nodes.len() > cap;
            nodes.truncate(cap);
            return Ok((nodes, cut));
        }
        if !more {
            return Ok((nodes, false));
        }
        if read >= cap.saturating_add(page) {
            return Ok((nodes, true));
        }
        let cursor = conn.pointer("/pageInfo/endCursor").and_then(Value::as_str);
        match cursor {
            Some(cursor) if !empty && !cursors.iter().any(|c| c == cursor) => {
                cursors.push(cursor.to_string());
                variables["after"] = json!(cursor);
            }
            // More, but nothing to go on: what was read is all there is to have.
            _ => return Ok((nodes, true)),
        }
    }
}

/// GitHub's autolink references as the link patterns of a repository.
pub(crate) struct GitHubLinkPatterns {
    pub(crate) provider: GitHubRestProvider,
    pub(crate) shown_as: String,
}

/// Why GitHub shows no autolink references of a repository to the login in use. Each is an
/// answer and no failure; [`Self::reason`] says no more than GitHub did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NoAutolinks {
    /// There is no login to ask with.
    NoLogin,
    /// An organization's single sign-on, which the login is not authorized for.
    SingleSignOn,
    /// The token lacks the permission, whoever it belongs to.
    TokenPermission,
    /// GitHub says that it takes admin rights. It says so to an admin too when the token in use
    /// lacks the scope for it.
    NotAdmin,
    /// Refused for another reason, which is GitHub's own.
    Refused(String),
    /// GitHub says the same of a repository that is not there and of one without access.
    NotFound,
}

/// The most characters of GitHub's own message that are shown.
const MAX_REFUSAL_CHARS: usize = 200;

impl NoAutolinks {
    /// What a 403 or 404 for the autolink references means.
    fn of(status: u16, headers: &HeaderMap, body: &str) -> Self {
        let message = clipped_line(&github_error_message(body), MAX_REFUSAL_CHARS);
        let says = |words: &str| message.to_ascii_lowercase().contains(words);
        let sso = headers
            .get("x-github-sso")
            .and_then(|sso| sso.to_str().ok());
        if sso.is_some_and(|sso| sso.starts_with("required")) || says("saml enforcement") {
            Self::SingleSignOn
        } else if status == 404 {
            Self::NotFound
        } else if says("resource not accessible by") {
            Self::TokenPermission
        } else if says("admin rights") {
            Self::NotAdmin
        } else {
            Self::Refused(message)
        }
    }

    /// The reason in words, for the autolink references of `repository`: a sentence without its
    /// full stop.
    pub(crate) fn reason(&self, repository: &str) -> String {
        match self {
            Self::NoLogin => format!(
                "GitHub shows its autolink references only to someone with admin access to \
                 {repository}, and there is no login to ask with: run `gh auth login` or set \
                 GITHUB_TOKEN"
            ),
            Self::SingleSignOn => format!(
                "The organization of {repository} uses single sign-on, and the GitHub login in \
                 use is not authorized for it, so GitHub does not show its autolink references"
            ),
            Self::TokenPermission => format!(
                "The GitHub token in use is not allowed to read the autolink references of \
                 {repository}: it needs read access to the repository's administration"
            ),
            Self::NotAdmin => format!(
                "GitHub did not show its autolink references: that takes admin access to \
                 {repository} and a login that is allowed to use it"
            ),
            Self::Refused(message) => format!(
                "GitHub refused to show the autolink references of {repository}: {}",
                message.trim_end_matches('.')
            ),
            Self::NotFound => format!(
                "GitHub shows no autolink references of {repository}: it was not found, or the \
                 login in use has no admin access to it"
            ),
        }
    }
}

impl LinkPatternProvider for GitHubLinkPatterns {
    fn host_name(&self) -> &'static str {
        "GitHub"
    }

    fn repository(&self) -> String {
        self.shown_as.clone()
    }

    fn fetch_link_patterns(&self) -> Result<LinkPatterns> {
        let read = match self.provider.http.token {
            Some(_) => self.provider.autolinks()?,
            // Nobody is an admin without a login, so there is nothing to ask.
            None => Err(NoAutolinks::NoLogin),
        };
        Ok(match read {
            Ok((links, cut)) => LinkPatterns::Read { links, cut },
            Err(why) => LinkPatterns::NotShown(format!("{}.", why.reason(&self.shown_as))),
        })
    }
}

/// GitHub reached through an MCP server, which has no tool for them.
pub(crate) struct GitHubMcpLinkPatterns {
    pub(crate) shown_as: String,
}

impl LinkPatternProvider for GitHubMcpLinkPatterns {
    fn host_name(&self) -> &'static str {
        "GitHub"
    }

    fn repository(&self) -> String {
        self.shown_as.clone()
    }

    fn fetch_link_patterns(&self) -> Result<LinkPatterns> {
        Ok(LinkPatterns::NotShown(
            "GitHub is reached through an MCP server, which does not give its autolink \
             references."
                .to_string(),
        ))
    }
}

/// Default GitHub provider backed by `gh auth token` / `GITHUB_TOKEN` + GitHub REST/GraphQL API.
pub struct GitHubRestProvider {
    http: GitHubHttp,
    repo: GitHubRepoRef,
    api_base_url: String,
}

impl GitHubRestProvider {
    /// Creates a provider from the discovered remote repo and user [`GitHubConfig`].
    pub fn from_config(repo: GitHubRepoRef, cfg: &GitHubConfig) -> Result<Self> {
        let repo = repo.at_configured_host(cfg);
        let token = resolve_github_token(&repo.host, cfg);
        let api_base_url = repo.rest_api_base();
        let graphql_url = repo.graphql_url();
        Self::with_endpoints(repo, api_base_url, graphql_url, token)
    }

    /// Creates a provider targeting explicit REST and GraphQL endpoints (useful for tests/GHES).
    pub fn with_endpoints(
        repo: GitHubRepoRef,
        api_base_url: String,
        graphql_url: String,
        token: Option<String>,
    ) -> Result<Self> {
        let http = GitHubHttp::new(repo.host.clone(), graphql_url, token)?;
        Ok(Self {
            http,
            repo,
            api_base_url: api_base_url.trim_end_matches('/').to_string(),
        })
    }

    /// Runs a GraphQL query, failing on an answer that carries errors.
    fn graphql(&self, query: &str, variables: &Value) -> Result<Value> {
        self.http.graphql(query, variables)
    }

    /// [`graphql_pages`] at GitHub's largest page.
    fn graphql_pages(
        &self,
        query: &str,
        variables: Value,
        connection: &str,
        cap: usize,
    ) -> Result<(Vec<Value>, bool)> {
        graphql_pages(
            |variables| self.graphql(query, variables),
            variables,
            connection,
            cap,
            GRAPHQL_PAGE,
            Some,
        )
    }

    /// Reads the repository's autolink references (its "Autolink references" setting). GitHub
    /// only shows them to someone with admin access to the repository.
    pub fn fetch_autolinks(&self) -> Result<Vec<Autolink>> {
        let why = match self.autolinks()? {
            Ok((links, _)) => return Ok(links),
            Err(why) => why,
        };
        let slug = format!("{}/{}", self.repo.owner, self.repo.repo);
        Err(CoreError::AutolinkImport {
            reason: why.reason(&slug),
            cli_hint: format!(
                "ask an admin to run `gh api repos/{slug}/autolinks > autolinks.json` and \
                 import that file with `glintdiff autolink import autolinks.json`, or add \
                 them with `glintdiff autolink add`"
            ),
        })
    }

    /// The repository's autolink references, and whether there are more than are read; or why
    /// GitHub does not show them. A list in pages is read by their numbers, never by an address
    /// the answer gives: the login goes to the configured host alone.
    fn autolinks(&self) -> Result<std::result::Result<(Vec<Autolink>, bool), NoAutolinks>> {
        let slug = format!("{}/{}", self.repo.owner, self.repo.repo);
        let first = format!("{}/repos/{slug}/autolinks?per_page=100", self.api_base_url);
        let mut links = Vec::new();
        let mut page = 0;
        loop {
            page += 1;
            let url = match page {
                1 => first.clone(),
                _ => format!("{first}&page={page}"),
            };
            let (status, headers, text) = self.http.get_text(&url)?;
            if (200..300).contains(&status) {
                let read = autolinks::parse_github_json(&text)?;
                let more = !read.is_empty()
                    && headers
                        .get("link")
                        .and_then(|link| link.to_str().ok())
                        .is_some_and(|link| link.contains("rel=\"next\""));
                links.extend(read);
                let full = links.len() >= MAX_HOST_PATTERNS;
                if !more || full {
                    let cut = more || links.len() > MAX_HOST_PATTERNS;
                    links.truncate(MAX_HOST_PATTERNS);
                    return Ok(Ok((links, cut)));
                }
                continue;
            }
            if status == 401 {
                return Err(self.http.unauthenticated());
            }
            let now = Utc::now();
            let (kind, retry_at) = self.http.refusal(status, &headers, &text, now);
            if kind == ProviderErrorKind::RateLimited {
                return Err(self.http.rate_limit_error(retry_at, now));
            }
            if matches!(status, 403 | 404) {
                return Ok(Err(NoAutolinks::of(status, &headers, &text)));
            }
            let message = failure_message(kind, "GET", &url, status, &text);
            return Err(self.http.failure(kind, retry_at, message));
        }
    }

    /// Reads issue or pull request `number` of the repository. GitHub answers for both under
    /// `/issues/N`; `None` when there is no such number.
    pub fn fetch_issue_or_pull_request(&self, number: u64) -> Result<Option<IssueInfo>> {
        let url = format!(
            "{}/repos/{}/{}/issues/{number}",
            self.api_base_url, self.repo.owner, self.repo.repo
        );
        let (status, headers, text) = self.http.get_text(&url)?;
        if (200..300).contains(&status) {
            let val: Value =
                serde_json::from_str(&text).map_err(|_| self.http.not_its_api("GET", &url))?;
            return Ok(Some(normalize_github_issue(&val, number, &self.repo)));
        }
        if matches!(status, 404 | 410) {
            return Ok(None);
        }
        Err(self
            .http
            .refusal_failure("GET", &url, status, &headers, &text))
    }

    /// The details of issue or pull request `number` for a preview card: one request for an
    /// issue, a second for a pull request's branches and size, whose failure only leaves
    /// those out. `Ok(None)` when the repository has no such number.
    pub fn fetch_link_card(&self, number: u64) -> Result<Option<CardDetails>> {
        let url = format!(
            "{}/repos/{}/{}/issues/{number}",
            self.api_base_url, self.repo.owner, self.repo.repo
        );
        let (status, headers, text) = self.http.get_text(&url)?;
        if matches!(status, 404 | 410) {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(self
                .http
                .refusal_failure("GET", &url, status, &headers, &text));
        }
        let val: Value =
            serde_json::from_str(&text).map_err(|_| self.http.not_its_api("GET", &url))?;
        let text_at = |v: &Value, pointer: &str| {
            v.pointer(pointer)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let names = |key: &str, field: &str| -> Vec<String> {
            val.get(key)
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|v| v.get(field).and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let is_pull = val.get("pull_request").is_some_and(|v| !v.is_null());
        let merged = val
            .pointer("/pull_request/merged_at")
            .is_some_and(|v| !v.is_null());
        let draft = val.get("draft").and_then(Value::as_bool).unwrap_or(false);
        let state = text_at(&val, "/state").to_ascii_lowercase();
        let state = match (is_pull, merged, draft, state.as_str()) {
            (true, true, _, _) => Some(CardState::Merged),
            (true, false, true, "open") => Some(CardState::Draft),
            _ => CardState::from_word(&state),
        };
        let updated_at = val
            .get("updated_at")
            .and_then(Value::as_str)
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc));
        let author = text_at(&val, "/user/login");
        let mut details = CardDetails::from_host(
            Some(if is_pull {
                CardKind::PullRequest
            } else {
                CardKind::Issue
            }),
            state,
            &text_at(&val, "/title"),
            Some(author.as_str()),
            &names("assignees", "login"),
            &names("labels", "name"),
            updated_at,
            &text_at(&val, "/body"),
        );
        if is_pull {
            let pull_url = format!(
                "{}/repos/{}/{}/pulls/{number}",
                self.api_base_url, self.repo.owner, self.repo.repo
            );
            if let Ok(pull) = self.http.get_json(&pull_url) {
                details = details
                    .with_branches(&text_at(&pull, "/base/ref"), &text_at(&pull, "/head/ref"));
                let count = |key: &str| {
                    pull.get(key)
                        .and_then(Value::as_u64)
                        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                };
                if let (Some(additions), Some(deletions), Some(changed_files)) = (
                    count("additions"),
                    count("deletions"),
                    count("changed_files"),
                ) {
                    details.size = Some(DiffSize {
                        additions,
                        deletions,
                        changed_files,
                    });
                }
            }
        }
        Ok(Some(details))
    }

    /// The checks of a commit, and how much of them was read.
    fn fetch_checks(&self, head_sha: &str) -> (Vec<CiCheck>, ChecksRead) {
        let pages = self.rest_page_budget().min(MAX_CHECK_PAGES);
        read_checks(pages, |source, page| {
            let list = match source {
                CheckSource::Runs => "check-runs",
                CheckSource::Statuses => "status",
            };
            let url = format!(
                "{}/commits/{head_sha}/{list}?per_page={REST_PAGE}&page={page}",
                self.rest_base()
            );
            self.http.get_json(&url).ok()
        })
    }

    /// Completes a pull request that came as a payload: its checks and its discussion.
    fn complete(&self, pr: &mut PullRequestInfo, head_sha: Option<&str>) {
        let (checks, checks_read) = head_sha
            .map(|sha| self.fetch_checks(sha))
            .unwrap_or_default();
        let payload = std::mem::take(&mut pr.discussion.facts);
        (pr.threads, pr.discussion) = self.fetch_discussion(pr.number);
        pr.checks = checks;
        pr.discussion.facts.checks_read = checks_read;
        pr.discussion.facts = std::mem::take(&mut pr.discussion.facts).with_payload(payload);
    }

    /// Reads the review threads and the rest of a pull request's discussion, each up to its
    /// cap. Each part (threads, review summaries, conversation) is read on its own: GraphQL
    /// first when there is a token, because only it says which threads are resolved and who
    /// may resolve them, and REST when there is none or GraphQL fails. A part that cannot be
    /// read either way is marked unread ([`PrDiscussion::unread`]), and whoever caches the
    /// pull request keeps what an earlier fetch read of it. The discussion never keeps a pull
    /// request from opening.
    fn fetch_discussion(&self, pr_number: u64) -> (Vec<PrReviewThread>, PrDiscussion) {
        let graphql = self.http.has_token();
        let mut discussion = PrDiscussion::default();

        let threads = graphql
            .then(|| self.graphql_threads(pr_number))
            .and_then(Result::ok)
            .map(Ok)
            .unwrap_or_else(|| {
                let threads = self.rest_threads(pr_number)?;
                discussion.resolved_unknown = !threads.0.is_empty();
                Ok::<_, CoreError>(threads)
            });
        let threads = match threads {
            Ok((threads, cut)) => {
                discussion.cut = cut;
                threads
            }
            Err(_) => {
                discussion.unread.threads = true;
                Vec::new()
            }
        };

        let reviews = graphql
            .then(|| self.graphql_reviews(pr_number))
            .and_then(Result::ok)
            .map(Ok)
            .unwrap_or_else(|| self.rest_reviews(pr_number));
        match reviews {
            Ok((reviews, verdicts, cut)) => {
                discussion.reviews = reviews;
                discussion.facts.verdicts = Some(verdicts);
                discussion.cut.reviews = cut;
            }
            Err(_) => discussion.unread.reviews = true,
        }

        let conversation = graphql
            .then(|| self.graphql_conversation(pr_number))
            .and_then(Result::ok)
            .map(Ok)
            .unwrap_or_else(|| self.rest_conversation(pr_number));
        match conversation {
            Ok((conversation, cut)) => {
                discussion.conversation = conversation;
                discussion.cut.conversation = cut;
            }
            Err(_) => discussion.unread.conversation = true,
        }
        let cut = &mut discussion.cut;
        // Without a login, a list stops at the page budget long before its cap.
        cut.anonymous =
            !graphql && (cut.threads || cut.review_comments || cut.reviews || cut.conversation);
        (threads, discussion)
    }

    fn graphql_vars(&self, pr_number: u64) -> Value {
        json!({
            "owner": self.repo.owner,
            "repo": self.repo.repo,
            "number": pr_number,
        })
    }

    /// The review threads over GraphQL, with whether the thread cap cut them and how many
    /// threads the comment cap cut.
    fn graphql_threads(&self, pr_number: u64) -> Result<(Vec<PrReviewThread>, DiscussionCut)> {
        let (thread_nodes, threads_cut) = self.graphql_pages(
            THREADS_QUERY,
            self.graphql_vars(pr_number),
            "/data/repository/pullRequest/reviewThreads",
            MAX_REVIEW_THREADS,
        )?;
        let mut long_threads = 0;
        let mut threads = Vec::with_capacity(thread_nodes.len());
        for node in &thread_nodes {
            let mut thread = graphql_thread(node);
            let mut comment_nodes = node
                .pointer("/comments/nodes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let more = node
                .pointer("/comments/pageInfo/hasNextPage")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let cursor = node
                .pointer("/comments/pageInfo/endCursor")
                .and_then(Value::as_str);
            let mut long = comment_nodes.len() > MAX_THREAD_COMMENTS;
            if let (true, Some(cursor)) = (more, cursor)
                && comment_nodes.len() < MAX_THREAD_COMMENTS
            {
                let (rest, rest_cut) = self.graphql_pages(
                    THREAD_COMMENTS_QUERY,
                    json!({ "id": thread.id, "after": cursor }),
                    "/data/node/comments",
                    MAX_THREAD_COMMENTS - comment_nodes.len(),
                )?;
                comment_nodes.extend(rest);
                long = rest_cut;
            } else if more {
                long = true;
            }
            comment_nodes.truncate(MAX_THREAD_COMMENTS);
            if long {
                long_threads += 1;
            }
            thread.diff_hunk = node
                .pointer("/firstComment/nodes/0/diffHunk")
                .and_then(Value::as_str)
                .map(str::to_string);
            thread.comments = comment_nodes.iter().map(graphql_comment).collect();
            thread.total_comments = node
                .pointer("/comments/totalCount")
                .and_then(Value::as_u64)
                .map(|n| n as u32)
                .filter(|&n| n as usize > thread.comments.len());
            threads.push(thread);
        }
        let cut = DiscussionCut {
            threads: threads_cut,
            long_threads,
            ..DiscussionCut::default()
        };
        Ok((threads, cut))
    }

    fn graphql_reviews(&self, pr_number: u64) -> Result<ReadReviews> {
        let (nodes, cut) = self.graphql_pages(
            REVIEWS_QUERY,
            self.graphql_vars(pr_number),
            "/data/repository/pullRequest/reviews",
            MAX_REVIEW_SUMMARIES,
        )?;
        let (reviews, verdicts) = sort_reviews(nodes.iter().filter_map(|node| {
            submitted_review(
                node,
                node.pointer("/author/login"),
                node.get("submittedAt"),
                node.get("url"),
            )
        }));
        Ok((reviews, verdicts, cut))
    }

    fn graphql_conversation(&self, pr_number: u64) -> Result<(Vec<PrThreadComment>, bool)> {
        let (nodes, cut) = self.graphql_pages(
            CONVERSATION_QUERY,
            self.graphql_vars(pr_number),
            "/data/repository/pullRequest/comments",
            MAX_CONVERSATION_COMMENTS,
        )?;
        Ok((nodes.iter().map(graphql_comment).collect(), cut))
    }

    /// The most pages of one list read over REST: without a token, few, because GitHub allows
    /// an anonymous client only a small number of requests an hour.
    fn rest_page_budget(&self) -> usize {
        if self.http.has_token() {
            usize::MAX
        } else {
            ANONYMOUS_REST_PAGES
        }
    }

    /// Reads the pages of a REST list at `url` (which has no query string), at most `cap`
    /// items and [`Self::rest_page_budget`] pages. Returns them with whether a cap or the
    /// page budget stopped the reading. A page that fails fails the whole list.
    fn rest_pages(&self, url: &str, cap: usize) -> Result<(Vec<Value>, bool)> {
        let mut items = Vec::new();
        for page in 1..=self.rest_page_budget() {
            let batch = self
                .http
                .get_json(&format!("{url}?per_page={REST_PAGE}&page={page}"))?;
            let batch = batch.as_array().cloned().ok_or_else(|| {
                CoreError::Provider(format!("GitHub did not answer {url} with a list"))
            })?;
            let full = batch.len() >= REST_PAGE;
            items.extend(batch);
            if items.len() >= cap {
                let cut = items.len() > cap || full;
                items.truncate(cap);
                return Ok((items, cut));
            }
            if !full {
                return Ok((items, false));
            }
        }
        // The page budget ran out on a full page: there may be more.
        Ok((items, true))
    }

    fn rest_base(&self) -> String {
        format!(
            "{}/repos/{}/{}",
            self.api_base_url, self.repo.owner, self.repo.repo
        )
    }

    /// The review threads over REST, which lists their comments flat, oldest first: what is
    /// cut is the comments, of any thread, so a stop there is said as such.
    fn rest_threads(&self, pr_number: u64) -> Result<(Vec<PrReviewThread>, DiscussionCut)> {
        let (comments, comments_cut) = self.rest_pages(
            &format!("{}/pulls/{pr_number}/comments", self.rest_base()),
            MAX_REST_REVIEW_COMMENTS,
        )?;
        let mut threads = group_rest_pr_comments(&Value::Array(comments));
        let mut cut = DiscussionCut {
            review_comments: comments_cut,
            ..DiscussionCut::default()
        };
        if threads.len() > MAX_REVIEW_THREADS {
            threads.truncate(MAX_REVIEW_THREADS);
            cut.threads = true;
        }
        for thread in &mut threads {
            if thread.comments.len() > MAX_THREAD_COMMENTS {
                thread.total_comments = Some(thread.comments.len() as u32);
                thread.comments.truncate(MAX_THREAD_COMMENTS);
                cut.long_threads += 1;
            }
        }
        Ok((threads, cut))
    }

    fn rest_reviews(&self, pr_number: u64) -> Result<ReadReviews> {
        let (items, cut) = self.rest_pages(
            &format!("{}/pulls/{pr_number}/reviews", self.rest_base()),
            MAX_REVIEW_SUMMARIES,
        )?;
        let (reviews, verdicts) = sort_reviews(items.iter().filter_map(|item| {
            submitted_review(
                item,
                item.pointer("/user/login"),
                item.get("submitted_at"),
                item.get("html_url"),
            )
        }));
        Ok((reviews, verdicts, cut))
    }

    fn rest_conversation(&self, pr_number: u64) -> Result<(Vec<PrThreadComment>, bool)> {
        let (items, cut) = self.rest_pages(
            &format!("{}/issues/{pr_number}/comments", self.rest_base()),
            MAX_CONVERSATION_COMMENTS,
        )?;
        Ok((items.iter().map(rest_comment).collect(), cut))
    }
}

impl PullRequestProvider for GitHubRestProvider {
    fn provider_name(&self) -> &'static str {
        "github"
    }

    fn fetch_for_branch(&self, branch_name: &str) -> Result<Option<PullRequestInfo>> {
        let head_filter = format!("{}:{branch_name}", self.repo.owner);
        let open_url = format!(
            "{}/repos/{}/{}/pulls?head={}&state=open&per_page=1",
            self.api_base_url,
            self.repo.owner,
            self.repo.repo,
            url_encode_component(&head_filter)
        );
        let mut list = self.http.get_json(&open_url)?;
        let pr_val = match list.as_array().and_then(|a| a.first()).cloned() {
            Some(v) => v,
            None => {
                let all_url = format!(
                    "{}/repos/{}/{}/pulls?head={}&state=all&sort=updated&direction=desc&per_page=1",
                    self.api_base_url,
                    self.repo.owner,
                    self.repo.repo,
                    url_encode_component(&head_filter)
                );
                list = self.http.get_json(&all_url)?;
                match list.as_array().and_then(|a| a.first()).cloned() {
                    Some(v) => v,
                    None => return Ok(None),
                }
            }
        };

        // A list does not say how large a pull request is or whether it still merges; the pull
        // request itself does. Without that answer the list's is used, and both stay unknown.
        let number = pr_val.get("number").and_then(Value::as_u64);
        let whole = number.and_then(|number| {
            let url = format!(
                "{}/repos/{}/{}/pulls/{number}",
                self.api_base_url, self.repo.owner, self.repo.repo
            );
            let whole = self.http.get_json(&url).ok()?;
            (whole.get("number").and_then(Value::as_u64) == Some(number)).then_some(whole)
        });
        let pr_val = whole.unwrap_or(pr_val);

        let mut pr = normalize_github_pr(&pr_val, self.provider_name())?;
        self.complete(&mut pr, pr_val.pointer("/head/sha").and_then(Value::as_str));
        Ok(Some(pr))
    }

    fn fetch_by_number(&self, number: u64) -> Result<Option<PullRequestLookup>> {
        let url = format!(
            "{}/repos/{}/{}/pulls/{number}",
            self.api_base_url, self.repo.owner, self.repo.repo
        );
        let (status, headers, text) = self.http.get_text(&url)?;
        if !(200..300).contains(&status) {
            // GitHub also answers 404 for a private repository the token cannot read.
            if status == 404 {
                return Ok(None);
            }
            let now = Utc::now();
            let (kind, retry_at) = self.http.refusal(status, &headers, &text, now);
            if kind == ProviderErrorKind::RateLimited {
                return Err(self.http.rate_limit_error(retry_at, now));
            }
            if matches!(status, 401 | 403) {
                let signed_in = if self.http.has_token() {
                    "The GitHub token in use is not allowed to read it"
                } else {
                    "No GitHub login was found"
                };
                let message = format!(
                    "GitHub refused the request for PR #{number} of {}/{} (HTTP {status}: {}). \
                     {signed_in}: run `gh auth login`, or set GITHUB_TOKEN to a token that can \
                     read the repository.",
                    self.repo.owner,
                    self.repo.repo,
                    github_error_message(&text)
                );
                return Err(self.http.failure(kind, None, message));
            }
            let message = failure_message(kind, "GET", &url, status, &text);
            return Err(self.http.failure(kind, retry_at, message));
        }
        let pr_val: Value =
            serde_json::from_str(&text).map_err(|_| self.http.not_its_api("GET", &url))?;
        let mut lookup = lookup_from_payload(&pr_val, self.provider_name())?;
        self.complete(&mut lookup.info, lookup.head_sha.as_deref());
        Ok(Some(lookup))
    }

    fn publish_review(&self, request: &PublishReviewRequest) -> Result<String> {
        let event = match request.verdict {
            ReviewVerdict::Comment => "COMMENT",
            ReviewVerdict::Approve => "APPROVE",
            ReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        };
        let mut payload = json!({
            "event": event,
            "body": request.summary_body,
        });
        if let Some(commit) = &request.commit_id {
            payload["commit_id"] = json!(commit);
        }
        if !request.comments.is_empty() {
            let comments: Vec<Value> = request
                .comments
                .iter()
                .map(|c| {
                    json!({
                        "path": c.path,
                        "line": c.line,
                        "side": match c.side {
                            DiffSide::Old => "LEFT",
                            DiffSide::New => "RIGHT",
                        },
                        "body": c.body,
                    })
                })
                .collect();
            payload["comments"] = Value::Array(comments);
        }

        let url = format!(
            "{}/repos/{}/{}/pulls/{}/reviews",
            self.api_base_url, self.repo.owner, self.repo.repo, request.pr_number
        );
        let resp = self.http.post_json(&url, &payload, true)?;
        let out = resp
            .get("html_url")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or_else(|| {
                resp.get("id")
                    .and_then(Value::as_u64)
                    .map(|id| format!("review #{id}"))
            })
            .unwrap_or_else(|| format!("published review on PR #{}", request.pr_number));
        Ok(out)
    }

    fn reply_to_thread(&self, pr_number: u64, thread_id: &str, body: &str) -> Result<String> {
        if thread_id.parse::<u64>().is_ok() {
            let url = format!(
                "{}/repos/{}/{}/pulls/{pr_number}/comments/{thread_id}/replies",
                self.api_base_url, self.repo.owner, self.repo.repo
            );
            let resp = self.http.post_json(&url, &json!({ "body": body }), true)?;
            return Ok(resp
                .get("html_url")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("replied to thread {thread_id}")));
        }

        let mutation = r#"
            mutation($threadId: ID!, $body: String!) {
                addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body }) {
                    comment { id url }
                }
            }
        "#;
        let resp = self.graphql(mutation, &json!({ "threadId": thread_id, "body": body }))?;
        let comment = resp.pointer("/data/addPullRequestReviewThreadReply/comment");
        if comment
            .and_then(|c| c.get("id"))
            .and_then(Value::as_str)
            .is_none()
        {
            return Err(CoreError::Provider(
                "GitHub's answer to the reply did not name the comment it made".to_string(),
            ));
        }
        Ok(comment
            .and_then(|c| c.get("url"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("replied to thread {thread_id}")))
    }

    fn set_thread_resolved(&self, thread_id: &str, resolved: bool) -> Result<String> {
        // The REST API has no way to resolve a thread, and a thread read over REST carries
        // the id of its first comment instead of the thread's.
        if thread_id.parse::<u64>().is_ok() {
            return Err(CoreError::Provider(
                "GitHub resolves a thread only by its GraphQL id: sync with a GitHub login \
                 (gh or GITHUB_TOKEN) first"
                    .to_string(),
            ));
        }
        let field = if resolved {
            "resolveReviewThread"
        } else {
            "unresolveReviewThread"
        };
        let mutation = format!(
            "mutation($threadId: ID!) {{ {field}(input: {{ threadId: $threadId }}) \
             {{ thread {{ id isResolved }} }} }}"
        );
        let resp = self.graphql(&mutation, &json!({ "threadId": thread_id }))?;
        match resp
            .pointer(&format!("/data/{field}/thread/isResolved"))
            .and_then(Value::as_bool)
        {
            Some(now) if now == resolved => Ok(if resolved {
                "resolved the thread".to_string()
            } else {
                "reopened the thread".to_string()
            }),
            Some(_) => Err(CoreError::Provider(format!(
                "GitHub answered {field} but the thread did not change"
            ))),
            None => Err(CoreError::Provider(format!(
                "GitHub's answer to {field} did not say what the thread is now"
            ))),
        }
    }
}

/// Issue details for `#N` references of the repository's own GitHub remote, read through the
/// REST provider and its credentials.
pub struct GitHubIssueProvider(pub GitHubRestProvider);

impl IssueTrackerProvider for GitHubIssueProvider {
    fn provider_name(&self) -> &'static str {
        "github"
    }

    /// `issue_key` is a `#N` reference; any other key is not GitHub's to answer.
    fn fetch_issue(&self, issue_key: &str) -> Result<Option<IssueInfo>> {
        match github_issue_number(issue_key) {
            Some(number) => self.0.fetch_issue_or_pull_request(number),
            None => Ok(None),
        }
    }
}

/// Opt-in GitHub provider communicating with a configured GitHub MCP server.
pub struct GitHubMcpProvider {
    repo: GitHubRepoRef,
    server_config: McpServerConfig,
    /// The repository under review, which a stdio server is never started in.
    repository: PathBuf,
}

impl GitHubMcpProvider {
    pub fn new(repo: GitHubRepoRef, server_config: McpServerConfig, repository: &Path) -> Self {
        Self {
            repo,
            server_config,
            repository: repository.to_path_buf(),
        }
    }

    /// The arguments every pull request tool takes, in both spellings servers use.
    fn pull_request_args(&self, number: u64, method: &str) -> Value {
        json!({
            "owner": self.repo.owner,
            "repo": self.repo.repo,
            "pullNumber": number,
            "pull_number": number,
            "method": method,
            "perPage": 100
        })
    }

    /// Adds a pull request's checks and review threads, as far as the server offers them.
    ///
    /// Current GitHub MCP servers have one `pull_request_read` tool with a `method` argument;
    /// older ones have a tool per method. A call that fails marks the threads unread, so what an
    /// earlier sync read of them is kept; checks it cannot read are marked so too.
    fn add_checks_and_threads(
        &self,
        client: &mut McpClient,
        tools: &[McpToolInfo],
        pr: &mut PullRequestInfo,
    ) {
        let number = pr.number;
        if let Some(read) = Self::find_tool(tools, &["pull_request_read"]) {
            (pr.checks, pr.discussion.facts.checks_read) =
                read_checks(MAX_CHECK_PAGES, |source, page| {
                    let method = match source {
                        CheckSource::Runs => "get_check_runs",
                        CheckSource::Statuses => "get_status",
                    };
                    let mut args = self.pull_request_args(number, method);
                    args["page"] = json!(page);
                    client.call_tool(read, args).ok()?.parse_json_value().ok()
                });
            let answer = client
                .call_tool(read, self.pull_request_args(number, "get_review_comments"))
                .ok()
                .and_then(|res| res.parse_json_value().ok());
            match answer {
                Some(val) => {
                    let (threads, more) = parse_mcp_review_threads(&val);
                    pr.discussion.cut.long_threads = threads
                        .iter()
                        .filter(|t| t.total_comments.is_some())
                        .count() as u32;
                    pr.threads = threads;
                    pr.discussion.cut.mcp_threads = more;
                    pr.discussion.resolved_unknown =
                        val.get("review_threads").is_none() && !pr.threads.is_empty();
                }
                // Not an empty list: what an earlier sync read is kept.
                None => pr.discussion.unread.threads = true,
            }
            return;
        }

        // Such a tool gives the statuses in one answer, and check runs only where the server
        // adds them. Without them it is not known whether any ran.
        if let Some(status_tool) =
            Self::find_tool(tools, &["get_pull_request_status", "get_commit_status"])
            && let Ok(res) = client.call_tool(status_tool, self.pull_request_args(number, "get"))
            && let Ok(val) = res.parse_json_value()
        {
            (pr.checks, pr.discussion.facts.checks_read) = read_checks(1, |_, _| Some(val.clone()));
        }
        if let Some(comments_tool) = Self::find_tool(
            tools,
            &[
                "get_pull_request_comments",
                "list_pull_request_comments",
                "get_pull_request_review_comments",
            ],
        ) {
            match client
                .call_tool(comments_tool, self.pull_request_args(number, "get"))
                .ok()
                .and_then(|res| res.parse_json_value().ok())
            {
                Some(val) => {
                    pr.threads = group_rest_pr_comments(&val);
                    pr.discussion.resolved_unknown = !pr.threads.is_empty();
                }
                None => pr.discussion.unread.threads = true,
            }
        }
    }

    fn find_tool<'a>(tools: &'a [McpToolInfo], candidates: &[&str]) -> Option<&'a str> {
        for cand in candidates {
            if let Some(found) = tools.iter().find(|t| t.name == *cand) {
                return Some(found.name.as_str());
            }
        }
        None
    }
}

impl PullRequestProvider for GitHubMcpProvider {
    fn provider_name(&self) -> &'static str {
        "github-mcp"
    }

    fn fetch_for_branch(&self, branch_name: &str) -> Result<Option<PullRequestInfo>> {
        let mut client = McpClient::connect(&self.server_config, &self.repository)?;
        let tools = client.list_tools()?;

        let list_tool = Self::find_tool(&tools, &["list_pull_requests", "pull_request_list"])
            .ok_or_else(|| {
                CoreError::Mcp("GitHub MCP server does not expose 'list_pull_requests'".to_string())
            })?
            .to_string();

        let head = format!("{}:{branch_name}", self.repo.owner);
        let res = client.call_tool(
            &list_tool,
            json!({
                "owner": self.repo.owner,
                "repo": self.repo.repo,
                "head": head,
                "state": "open",
                "perPage": 1
            }),
        )?;
        let val = res.parse_json_value()?;
        let arr = val
            .as_array()
            .or_else(|| val.get("pull_requests").and_then(Value::as_array))
            .or_else(|| val.get("items").and_then(Value::as_array));
        let Some(pr_val) = arr.and_then(|a| a.first()).cloned() else {
            return Ok(None);
        };

        let mut pr = normalize_github_pr(&pr_val, self.provider_name())?;

        self.add_checks_and_threads(&mut client, &tools, &mut pr);

        Ok(Some(pr))
    }

    fn fetch_by_number(&self, number: u64) -> Result<Option<PullRequestLookup>> {
        let mut client = McpClient::connect(&self.server_config, &self.repository)?;
        let tools = client.list_tools()?;

        // Current GitHub MCP servers have one `pull_request_read` tool with a `method`; older
        // ones have a tool per method.
        let get_tool = Self::find_tool(&tools, &["pull_request_read", "get_pull_request"])
            .ok_or_else(|| {
                CoreError::Mcp(
                    "the GitHub MCP server has no tool to read a pull request by number \
                     ('pull_request_read' or 'get_pull_request')"
                        .to_string(),
                )
            })?
            .to_string();
        let res = match client.call_tool(&get_tool, self.pull_request_args(number, "get")) {
            Ok(res) => res,
            Err(CoreError::Mcp(message)) if is_not_found_message(&message) => return Ok(None),
            Err(e) => return Err(e),
        };
        let pr_val = res.parse_json_value()?;
        let mut lookup = lookup_from_payload(&pr_val, self.provider_name())?;

        self.add_checks_and_threads(&mut client, &tools, &mut lookup.info);

        Ok(Some(lookup))
    }

    fn publish_review(&self, request: &PublishReviewRequest) -> Result<String> {
        let mut client = McpClient::connect(&self.server_config, &self.repository)?;
        let tools = client.list_tools()?;

        let tool = Self::find_tool(
            &tools,
            &[
                "create_pull_request_review",
                "pull_request_review_write",
                "submit_pull_request_review",
            ],
        )
        .ok_or_else(|| {
            CoreError::Mcp(
                "GitHub MCP server does not expose 'create_pull_request_review'".to_string(),
            )
        })?
        .to_string();

        let event = match request.verdict {
            ReviewVerdict::Comment => "COMMENT",
            ReviewVerdict::Approve => "APPROVE",
            ReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        };
        let comments: Vec<Value> = request
            .comments
            .iter()
            .map(|c| {
                json!({
                    "path": c.path,
                    "line": c.line,
                    "side": match c.side {
                        DiffSide::Old => "LEFT",
                        DiffSide::New => "RIGHT",
                    },
                    "body": c.body,
                })
            })
            .collect();

        let mut args = json!({
            "owner": self.repo.owner,
            "repo": self.repo.repo,
            "pullNumber": request.pr_number,
            "pull_number": request.pr_number,
            "event": event,
            "body": request.summary_body,
            "comments": comments
        });
        if let Some(commit) = &request.commit_id {
            // Both spellings servers use for the commit a review is made against.
            args["commitID"] = json!(commit);
            args["commit_id"] = json!(commit);
        }
        let res = client.call_tool(&tool, args)?;
        if let Ok(val) = res.parse_json_value()
            && let Some(url) = val.get("html_url").and_then(Value::as_str)
        {
            return Ok(url.to_string());
        }
        let text = res.text_content();
        if text.trim().is_empty() {
            Ok(format!("published review on PR #{}", request.pr_number))
        } else {
            Ok(text)
        }
    }

    fn reply_to_thread(&self, pr_number: u64, thread_id: &str, body: &str) -> Result<String> {
        let mut client = McpClient::connect(&self.server_config, &self.repository)?;
        let tools = client.list_tools()?;

        let tool = Self::find_tool(
            &tools,
            &[
                "add_pull_request_review_comment_reply",
                "create_pull_request_review_comment_reply",
                "add_pull_request_review_comment",
            ],
        )
        .ok_or_else(|| {
            CoreError::Mcp(
                "GitHub MCP server does not expose a PR review thread reply tool".to_string(),
            )
        })?
        .to_string();

        let res = client.call_tool(
            &tool,
            json!({
                "owner": self.repo.owner,
                "repo": self.repo.repo,
                "pullNumber": pr_number,
                "pull_number": pr_number,
                "in_reply_to": thread_id.parse::<u64>().ok(),
                "thread_id": thread_id,
                "body": body
            }),
        )?;
        let text = res.text_content();
        if text.trim().is_empty() {
            Ok(format!("replied to thread {thread_id}"))
        } else {
            Ok(text)
        }
    }

    fn set_thread_resolved(&self, _thread_id: &str, _resolved: bool) -> Result<String> {
        // The threads the MCP server reads carry a comment's id, not the thread's, and say
        // nothing of whether the viewer may resolve them: only GraphQL can.
        Err(CoreError::Mcp(
            "a review thread is resolved or reopened through GitHub's GraphQL API, which needs \
             a GitHub login (gh or GITHUB_TOKEN), not through the GitHub MCP server"
                .to_string(),
        ))
    }
}

/// Resolves a GitHub token via configured `token_env` (env/keychain), `gh auth token`,
/// or `GITHUB_TOKEN` / `GH_TOKEN`.
pub fn resolve_github_token(host: &str, cfg: &GitHubConfig) -> Option<String> {
    if let Some(spec) = cfg.token_env.as_deref()
        && let Some(tok) = resolve_secret_spec(spec)
    {
        return Some(tok);
    }
    if let Some(tok) = gh_cli_auth_token(host) {
        return Some(tok);
    }
    resolve_secret_spec("GITHUB_TOKEN").or_else(|| resolve_secret_spec("GH_TOKEN"))
}

pub(crate) fn gh_cli_auth_token(host: &str) -> Option<String> {
    gh_cli_auth_token_with(
        std::ffi::OsStr::new("gh"),
        host,
        crate::providers::github_queue::GH_STATUS_LIMIT,
    )
}

fn gh_cli_auth_token_with(
    program: &std::ffi::OsStr,
    host: &str,
    limit: std::time::Duration,
) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(["auth", "token", "--hostname", host])
        .env("GH_PROMPT_DISABLED", "1");
    let (status, stdout) = crate::providers::github_queue::output_within(&mut command, limit)?;
    if status.success() {
        let tok = String::from_utf8_lossy(&stdout).trim().to_string();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

fn normalize_github_pr(val: &Value, provider: &str) -> Result<PullRequestInfo> {
    let number = val
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| CoreError::Provider("GitHub PR payload missing 'number'".to_string()))?;
    let url = val
        .get("html_url")
        .or_else(|| val.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let title = val
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let body = val
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let base_ref = val
        .pointer("/base/ref")
        .or_else(|| val.get("base_ref"))
        .and_then(Value::as_str)
        .unwrap_or("main")
        .to_string();
    let head_ref = val
        .pointer("/head/ref")
        .or_else(|| val.get("head_ref"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let raw_state = val
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("open")
        .to_ascii_lowercase();
    // REST reports a merge as `merged_at`; the GitHub MCP server as `merged: true`.
    let merged = val.get("merged_at").is_some_and(|v| !v.is_null())
        || val.get("merged").and_then(Value::as_bool) == Some(true);
    let state = if merged {
        "merged".to_string()
    } else if val.get("draft").and_then(Value::as_bool) == Some(true) && raw_state == "open" {
        "draft".to_string()
    } else {
        raw_state
    };

    Ok(PullRequestInfo {
        provider: provider.to_string(),
        number,
        url,
        title,
        body,
        base_ref,
        head_ref,
        state,
        checks: Vec::new(),
        threads: Vec::new(),
        fetched_at: Utc::now(),
        discussion: PrDiscussion {
            facts: PrFacts::from_payload(val),
            ..PrDiscussion::default()
        },
    })
}

/// Most of an issue description kept in the cache.
const MAX_ISSUE_BODY_BYTES: usize = 16 * 1024;

/// Normalizes GitHub's issue payload, which also describes a pull request (it then carries a
/// `pull_request` object and an `html_url` under `/pull/`).
fn normalize_github_issue(val: &Value, number: u64, repo: &GitHubRepoRef) -> IssueInfo {
    let text = |key: &str| {
        val.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let is_pull = val.get("pull_request").is_some_and(Value::is_object);
    let raw_state = text("state");
    let state = if is_pull {
        let merged = val
            .pointer("/pull_request/merged_at")
            .is_some_and(|v| !v.is_null());
        let draft = val.get("draft").and_then(Value::as_bool) == Some(true);
        issues_state::github_pull_state(&raw_state, draft, merged)
    } else {
        issues_state::github_issue_state(
            &raw_state,
            val.get("state_reason").and_then(Value::as_str),
        )
    };
    // Cut on a word boundary: the description is shown with its references linked, and half
    // a key would link another issue.
    let body = text("body");
    let description_md = match clip_at_word(&body, MAX_ISSUE_BODY_BYTES) {
        cut if cut.len() < body.len() => format!("{cut} …"),
        _ => body,
    };
    let login = |v: &Value| v.get("login").and_then(Value::as_str).map(str::to_string);
    let time = |key: &str| {
        val.get(key)
            .and_then(Value::as_str)
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let mut issue = IssueInfo::new(
        IssueId::github(&repo.host, &format!("{}/{}", repo.owner, repo.repo), number),
        format!("#{number}"),
        "github",
        text("html_url"),
        text("title"),
        state,
    );
    issue.kind = if is_pull {
        IssueKind::PullRequest
    } else {
        IssueKind::Issue
    };
    issue.type_name = val
        .pointer("/type/name")
        .and_then(Value::as_str)
        .map(str::to_string);
    issue.tasks = parse_tasks(&description_md);
    issue.description_md = description_md;
    issue.labels = val
        .get("labels")
        .and_then(Value::as_array)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str).or_else(|| l.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    issue.assignees = val
        .get("assignees")
        .and_then(Value::as_array)
        .map(|people| people.iter().filter_map(login).collect())
        .unwrap_or_default();
    issue.author = val.get("user").and_then(login);
    issue.milestone = val
        .pointer("/milestone/title")
        .and_then(Value::as_str)
        .map(str::to_string);
    issue.comment_count = val.get("comments").and_then(Value::as_u64);
    issue.comment_cut = issue.comment_count.is_some_and(|n| n > 0);
    if let (Some(total), Some(done)) = (
        val.pointer("/sub_issues_summary/total")
            .and_then(Value::as_u64),
        val.pointer("/sub_issues_summary/completed")
            .and_then(Value::as_u64),
    ) && total > 0
    {
        issue.sub_issue_progress = Some(SubIssueProgress {
            done: u32::try_from(done).unwrap_or(u32::MAX),
            total: u32::try_from(total).unwrap_or(u32::MAX),
        });
    }
    issue.created_at = time("created_at");
    issue.updated_at = time("updated_at");
    issue
}

/// Builds a [`PullRequestLookup`] from a pull request payload (REST, or the GitHub MCP server's
/// shorter form of it).
fn lookup_from_payload(val: &Value, provider: &str) -> Result<PullRequestLookup> {
    let info = normalize_github_pr(val, provider)?;
    let text_at = |pointer: &str| {
        val.pointer(pointer)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let head_repo = text_at("/head/repo/full_name");
    let base_repo = text_at("/base/repo/full_name");
    let head_in_fork = match (&head_repo, &base_repo) {
        (Some(head), Some(base)) => !head.eq_ignore_ascii_case(base),
        // The head repository is gone: only a fork can be deleted while its pull request stays.
        _ if val.pointer("/head/repo").is_some_and(Value::is_null) => true,
        _ => val.pointer("/head/repo/fork").and_then(Value::as_bool) == Some(true),
    };
    Ok(PullRequestLookup {
        info,
        head_sha: text_at("/head/sha"),
        base_sha: text_at("/base/sha"),
        head_in_fork,
    })
}

/// The `message` of a GitHub error body, or the start of the body when it has none.
fn github_error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| truncate_error(body))
}

/// Whether an MCP tool error says the pull request does not exist.
fn is_not_found_message(message: &str) -> bool {
    // The words, not the digits: a pull request can be number 404.
    message.to_ascii_lowercase().contains("not found")
}

/// Review threads as the GitHub MCP server's `pull_request_read` (`get_review_comments`)
/// returns them, with whether the server said there were more than it returned. They carry
/// no thread ID; the ID of the first comment, taken from its URL, identifies the thread.
fn parse_mcp_review_threads(val: &Value) -> (Vec<PrReviewThread>, bool) {
    let Some(threads) = val.get("review_threads").and_then(Value::as_array) else {
        return (group_rest_pr_comments(val), false);
    };
    let more = val
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let threads = threads
        .iter()
        .filter_map(|thread| {
            let comments: Vec<PrThreadComment> = thread
                .get("comments")
                .and_then(Value::as_array)?
                .iter()
                .map(|c| PrThreadComment {
                    id: c
                        .get("html_url")
                        .and_then(Value::as_str)
                        .and_then(|url| url.rsplit_once("discussion_r"))
                        .map(|(_, id)| id.to_string())
                        .unwrap_or_default(),
                    author: c
                        .get("author")
                        .and_then(Value::as_str)
                        .or_else(|| c.pointer("/user/login").and_then(Value::as_str))
                        .unwrap_or("ghost")
                        .to_string(),
                    body: str_at(c, "body").unwrap_or_default(),
                    created_at: parse_rfc3339_or_now(c.get("created_at").and_then(Value::as_str)),
                    url: str_at(c, "html_url"),
                    review_id: c.get("pull_request_review_id").and_then(Value::as_u64),
                })
                .collect();
            let first = thread.pointer("/comments/0")?;
            let total = thread
                .get("total_count")
                .and_then(Value::as_u64)
                .map(|n| n as u32)
                .filter(|&n| n as usize > comments.len());
            let line = line_at(first, "line");
            let original_line = line_at(first, "original_line");
            Some(PrReviewThread {
                id: comments.first().map(|c| c.id.clone()).unwrap_or_default(),
                path: str_at(first, "path").unwrap_or_default(),
                line,
                side: side_of(first.get("side").and_then(Value::as_str)),
                is_resolved: thread
                    .get("is_resolved")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                comments,
                original_line,
                is_outdated: thread
                    .get("is_outdated")
                    .and_then(Value::as_bool)
                    .unwrap_or(line.is_none() && original_line.is_some()),
                viewer_can_resolve: false,
                viewer_can_unresolve: false,
                diff_hunk: str_at(first, "diff_hunk"),
                total_comments: total,
            })
        })
        .collect();
    (threads, more)
}

/// The two lists GitHub keeps the checks of a commit in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckSource {
    Runs,
    Statuses,
}

impl CheckSource {
    /// The entries of one page, `None` when `val` is not such a page.
    fn entries(self, val: &Value) -> Option<&[Value]> {
        let list = match self {
            Self::Runs => val.get("check_runs").or(Some(val)),
            Self::Statuses => val.get("statuses"),
        };
        let none = || val.get("total_count").and_then(Value::as_u64) == Some(0);
        match list.and_then(Value::as_array) {
            Some(list) => Some(list),
            // GitHub's MCP server leaves an empty list out.
            None => none().then_some(&[]),
        }
    }

    fn parse(self, entries: &[Value]) -> Vec<CiCheck> {
        match self {
            Self::Runs => parse_check_runs(entries),
            Self::Statuses => parse_commit_statuses(entries),
        }
    }
}

/// Reads the checks of a commit: both lists, at most `pages` pages of each, through `page_of`,
/// which gives `None` for a page that could not be read.
fn read_checks(
    pages: usize,
    mut page_of: impl FnMut(CheckSource, usize) -> Option<Value>,
) -> (Vec<CiCheck>, ChecksRead) {
    let mut checks = Vec::new();
    let mut read = ChecksRead::All;
    for source in [CheckSource::Runs, CheckSource::Statuses] {
        let mut taken = 0;
        let mut before: Option<Value> = None;
        for page in 1..=pages.max(1) {
            let answer = page_of(source, page);
            let Some(entries) = answer.as_ref().and_then(|val| source.entries(val)) else {
                read = ChecksRead::Unknown;
                break;
            };
            // A server that knows no pages answers with the first one again.
            let again = page > 1 && entries.first() == before.as_ref();
            if !again {
                taken += entries.len();
                checks.extend(source.parse(entries));
            }
            let total = answer
                .as_ref()
                .and_then(|val| val.get("total_count"))
                .and_then(Value::as_u64);
            let more = match total {
                Some(total) => total > taken as u64,
                None => again || entries.len() >= REST_PAGE,
            };
            if !more {
                break;
            }
            if again || entries.is_empty() || page == pages.max(1) {
                if read == ChecksRead::All {
                    read = ChecksRead::Cut;
                }
                break;
            }
            before = entries.first().cloned();
        }
    }
    (checks, read)
}

fn parse_check_runs(entries: &[Value]) -> Vec<CiCheck> {
    entries
        .iter()
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?.to_string();
            let status = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let conclusion = item
                .get("conclusion")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let details_url = item
                .get("html_url")
                .or_else(|| item.get("details_url"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            Some(CiCheck {
                name,
                status,
                conclusion,
                details_url,
                seconds: seconds_between(
                    item.get("started_at").and_then(Value::as_str),
                    item.get("completed_at").and_then(Value::as_str),
                ),
            })
        })
        .collect()
}

fn parse_commit_statuses(entries: &[Value]) -> Vec<CiCheck> {
    entries
        .iter()
        .filter_map(|item| {
            let name = item.get("context").and_then(Value::as_str)?.to_string();
            let state = item
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let (status, conclusion) = match state {
                "pending" => ("in_progress".to_string(), None),
                other => ("completed".to_string(), Some(other.to_string())),
            };
            let details_url = item
                .get("target_url")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            Some(CiCheck {
                name,
                status,
                conclusion,
                details_url,
                // A status says when it was set, not how long the work took.
                seconds: None,
            })
        })
        .collect()
}

fn str_at(val: &Value, key: &str) -> Option<String> {
    val.get(key).and_then(Value::as_str).map(str::to_string)
}

fn line_at(val: &Value, key: &str) -> Option<u32> {
    val.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0)
}

fn side_of(raw: Option<&str>) -> DiffSide {
    match raw {
        Some("LEFT") => DiffSide::Old,
        _ => DiffSide::New,
    }
}

/// A review thread read over GraphQL, without its comments.
fn graphql_thread(node: &Value) -> PrReviewThread {
    let flag = |key: &str| node.get(key).and_then(Value::as_bool).unwrap_or(false);
    PrReviewThread {
        id: str_at(node, "id").unwrap_or_default(),
        path: str_at(node, "path").unwrap_or_default(),
        line: line_at(node, "line"),
        side: side_of(node.get("diffSide").and_then(Value::as_str)),
        is_resolved: flag("isResolved"),
        comments: Vec::new(),
        original_line: line_at(node, "originalLine"),
        is_outdated: flag("isOutdated"),
        viewer_can_resolve: flag("viewerCanResolve"),
        viewer_can_unresolve: flag("viewerCanUnresolve"),
        diff_hunk: None,
        total_comments: None,
    }
}

/// A review comment or a conversation comment read over GraphQL.
fn graphql_comment(node: &Value) -> PrThreadComment {
    PrThreadComment {
        id: str_at(node, "id").unwrap_or_default(),
        author: node
            .pointer("/author/login")
            .and_then(Value::as_str)
            .unwrap_or("ghost")
            .to_string(),
        body: str_at(node, "body").unwrap_or_default(),
        created_at: parse_rfc3339_or_now(node.get("createdAt").and_then(Value::as_str)),
        url: str_at(node, "url"),
        review_id: node
            .pointer("/pullRequestReview/databaseId")
            .and_then(Value::as_u64),
    }
}

/// A comment read over REST: a review comment or a conversation comment.
fn rest_comment(item: &Value) -> PrThreadComment {
    PrThreadComment {
        id: item
            .get("id")
            .and_then(Value::as_u64)
            .map(|id| id.to_string())
            .unwrap_or_default(),
        author: item
            .pointer("/user/login")
            .and_then(Value::as_str)
            .unwrap_or("ghost")
            .to_string(),
        body: str_at(item, "body").unwrap_or_default(),
        created_at: parse_rfc3339_or_now(item.get("created_at").and_then(Value::as_str)),
        url: str_at(item, "html_url"),
        review_id: item.get("pull_request_review_id").and_then(Value::as_u64),
    }
}

/// The reviews of a pull request that have a body, the latest word of each reviewer, and
/// whether the reading stopped at a cap.
type ReadReviews = (Vec<PrReviewSummary>, Vec<ReviewerVerdict>, bool);

/// Sorts submitted reviews into those with a body and the latest word of each reviewer. A
/// review without a body (one that only carried inline comments, or an approval without a
/// word) says nothing in the conversation, but its verdict counts.
fn sort_reviews(
    submitted: impl Iterator<Item = PrReviewSummary>,
) -> (Vec<PrReviewSummary>, Vec<ReviewerVerdict>) {
    let mut verdicts = Vec::new();
    let mut reviews = Vec::new();
    for review in submitted {
        verdicts.push(ReviewerVerdict {
            author: review.author.clone(),
            state: review.state,
            at: review.submitted_at,
        });
        if !review.body.trim().is_empty() {
            reviews.push(review);
        }
    }
    (reviews, latest_verdicts(verdicts))
}

/// A submitted review, read over either API. `None` for one that has not been submitted.
fn submitted_review(
    node: &Value,
    author: Option<&Value>,
    submitted_at: Option<&Value>,
    url: Option<&Value>,
) -> Option<PrReviewSummary> {
    let body = node.get("body").and_then(Value::as_str).unwrap_or_default();
    let state = ReviewState::from_github(node.get("state").and_then(Value::as_str)?)?;
    let id = match node.get("id") {
        Some(Value::String(id)) => id.clone(),
        Some(Value::Number(id)) => id.to_string(),
        _ => String::new(),
    };
    Some(PrReviewSummary {
        id,
        author: author
            .and_then(Value::as_str)
            .unwrap_or("ghost")
            .to_string(),
        state,
        body: body.to_string(),
        submitted_at: parse_rfc3339_or_now(submitted_at.and_then(Value::as_str)),
        url: url.and_then(Value::as_str).map(str::to_string),
    })
}

/// Review comments as REST lists them (flat, oldest first), grouped into threads by the
/// comment each one replies to. REST says nothing of resolving, and a comment whose `line` is
/// gone is on an outdated thread.
fn group_rest_pr_comments(val: &Value) -> Vec<PrReviewThread> {
    let Some(arr) = val
        .as_array()
        .or_else(|| val.get("comments").and_then(Value::as_array))
    else {
        return Vec::new();
    };

    let mut threads: BTreeMap<u64, PrReviewThread> = BTreeMap::new();
    for item in arr {
        let Some(id) = item.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let root_id = item
            .get("in_reply_to_id")
            .and_then(Value::as_u64)
            .unwrap_or(id);

        let comment = rest_comment(item);
        let entry = threads.entry(root_id).or_insert_with(|| {
            let line = line_at(item, "line");
            let original_line = line_at(item, "original_line");
            PrReviewThread {
                id: root_id.to_string(),
                path: str_at(item, "path").unwrap_or_default(),
                line,
                side: side_of(item.get("side").and_then(Value::as_str)),
                is_resolved: false,
                comments: Vec::new(),
                original_line,
                is_outdated: line.is_none() && original_line.is_some(),
                viewer_can_resolve: false,
                viewer_can_unresolve: false,
                diff_hunk: str_at(item, "diff_hunk"),
                total_comments: None,
            }
        });
        entry.comments.push(comment);
    }

    threads.into_values().collect()
}

fn parse_rfc3339_or_now(raw: Option<&str>) -> DateTime<Utc> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(Utc::now)
}

fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn truncate_error(s: &str) -> String {
    let trimmed = s.trim();
    let mut out: String = trimmed.chars().take(200).collect();
    if trimmed.chars().count() > 200 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use crate::providers::DraftPrComment;

    use super::*;
    use crate::providers::MergeState;

    #[test]
    fn nodes_that_are_turned_down_never_make_the_reading_run_on() {
        // One node is kept, then only nulls, with always another page after them.
        let mut asked = Vec::new();
        let (kept, cut) = graphql_pages(
            |variables| {
                let first = variables["first"].as_u64().unwrap() as usize;
                asked.push(first);
                let call = asked.len();
                let mut nodes = vec![Value::Null; first];
                if call == 1 {
                    nodes[0] = json!({"id": "kept"});
                }
                Ok(json!({"data": {"c": {
                    "nodes": nodes,
                    "pageInfo": {"hasNextPage": true, "endCursor": format!("cursor-{call}")}
                }}}))
            },
            json!({}),
            "/data/c",
            50,
            25,
            |node| node.get("id").and_then(Value::as_str).map(str::to_string),
        )
        .unwrap();
        assert_eq!(kept, vec!["kept".to_string()]);
        assert!(cut);
        // Whole pages after the first null, and no more than cap + page nodes read.
        assert_eq!(asked, vec![25, 25, 25]);

        // Without a node turned down, the last page asks only for what the cap still needs.
        let mut asked = Vec::new();
        let (kept, cut) = graphql_pages(
            |variables| {
                let first = variables["first"].as_u64().unwrap() as usize;
                asked.push(first);
                let call = asked.len();
                let nodes: Vec<Value> = (0..first)
                    .map(|i| json!({"id": format!("{call}-{i}")}))
                    .collect();
                Ok(json!({"data": {"c": {
                    "nodes": nodes,
                    "pageInfo": {"hasNextPage": true, "endCursor": format!("cursor-{call}")}
                }}}))
            },
            json!({}),
            "/data/c",
            30,
            25,
            |node| node.get("id").and_then(Value::as_str).map(str::to_string),
        )
        .unwrap();
        assert_eq!(kept.len(), 30);
        assert!(cut);
        assert_eq!(asked, vec![25, 5]);
    }

    #[test]
    fn parses_github_and_ghes_remote_urls() {
        let ssh = parse_github_remote("git@github.com:niklasfp/glintdiff.git").unwrap();
        assert_eq!(ssh.host, "github.com");
        assert_eq!(ssh.owner, "niklasfp");
        assert_eq!(ssh.repo, "glintdiff");
        assert_eq!(ssh.rest_api_base(), "https://api.github.com");

        let https = parse_github_remote("https://github.com/niklasfp/glintdiff").unwrap();
        assert_eq!(https, ssh);

        let ghes =
            parse_github_remote("ssh://git@github.corp.example.com/platform/billing.git").unwrap();
        assert_eq!(ghes.host, "github.corp.example.com");
        assert_eq!(ghes.owner, "platform");
        assert_eq!(ghes.repo, "billing");
        assert_eq!(
            ghes.rest_api_base(),
            "https://github.corp.example.com/api/v3"
        );
        assert_eq!(
            ghes.graphql_url(),
            "https://github.corp.example.com/api/graphql"
        );
    }

    #[test]
    fn github_rest_provider_fetches_pr_checks_threads_and_publishes_review() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let server = thread::spawn(move || {
            for _ in 0..9 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                let first_line = raw.lines().next().unwrap_or("");

                let body = if first_line.starts_with("GET /repos/acme/app/pulls?") {
                    json!([{
                        "number": 42,
                        "html_url": "https://github.com/acme/app/pull/42",
                        "title": "PROJ-123: Harden auth flow",
                        "body": "Implements session hardening.",
                        "state": "open",
                        "draft": false,
                        "base": { "ref": "main" },
                        "head": { "ref": "feat/PROJ-123-auth", "sha": "deadbeef" }
                    }])
                    .to_string()
                } else if first_line.starts_with("GET /repos/acme/app/pulls/42 ") {
                    json!({
                        "number": 42,
                        "html_url": "https://github.com/acme/app/pull/42",
                        "title": "PROJ-123: Harden auth flow",
                        "state": "open",
                        "user": { "login": "carol" },
                        "additions": 131, "deletions": 12, "changed_files": 9,
                        "mergeable": false, "mergeable_state": "dirty",
                        "base": { "ref": "main" },
                        "head": { "ref": "feat/PROJ-123-auth", "sha": "deadbeef" }
                    })
                    .to_string()
                } else if first_line.contains("/commits/deadbeef/check-runs") {
                    json!({
                        "check_runs": [{
                            "name": "cargo test",
                            "status": "completed",
                            "conclusion": "success",
                            "started_at": "2026-01-01T10:00:00Z",
                            "completed_at": "2026-01-01T10:02:14Z",
                            "html_url": "https://github.com/acme/app/runs/1"
                        }]
                    })
                    .to_string()
                } else if first_line.contains("/commits/deadbeef/status") {
                    json!({
                        "statuses": [{
                            "context": "ci/lint",
                            "state": "success",
                            "target_url": "https://ci.example/1"
                        }]
                    })
                    .to_string()
                } else if first_line.starts_with("POST /graphql") && raw.contains("reviews(") {
                    json!({ "data": { "repository": { "pullRequest": { "reviews": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [{
                            "id": "PRR_1", "state": "CHANGES_REQUESTED",
                            "body": "Tighten the TTL.", "submittedAt": "2026-01-01T09:00:00Z",
                            "author": { "login": "alice" },
                            "url": "https://github.com/acme/app/pull/42#pullrequestreview-1"
                        }, {
                            "id": "PRR_2", "state": "APPROVED", "body": "",
                            "submittedAt": "2026-01-01T09:30:00Z", "author": { "login": "bob" }
                        }]
                    } } } } })
                    .to_string()
                } else if first_line.starts_with("POST /graphql") && !raw.contains("reviewThreads")
                {
                    json!({ "data": { "repository": { "pullRequest": { "comments": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [{
                            "id": "IC_1", "body": "Rebased.", "createdAt": "2026-01-01T08:00:00Z",
                            "author": { "login": "carol" },
                            "url": "https://github.com/acme/app/pull/42#issuecomment-1"
                        }]
                    } } } } })
                    .to_string()
                } else if first_line.starts_with("POST /graphql") {
                    json!({
                        "data": {
                            "repository": {
                                "pullRequest": {
                                    "reviewThreads": {
                                        "nodes": [{
                                            "id": "PRRT_abc",
                                            "isResolved": false,
                                            "path": "src/auth.rs",
                                            "line": 18,
                                            "diffSide": "RIGHT",
                                            "comments": {
                                                "nodes": [{
                                                    "id": "PRRC_1",
                                                    "body": "Check expiry edge case.",
                                                    "createdAt": "2026-01-01T10:00:00Z",
                                                    "author": { "login": "alice" }
                                                }]
                                            }
                                        }]
                                    }
                                }
                            }
                        }
                    })
                    .to_string()
                } else if first_line.starts_with("POST /repos/acme/app/pulls/42/reviews") {
                    assert!(raw.contains("\"event\":\"REQUEST_CHANGES\""));
                    assert!(raw.contains("\"path\":\"src/auth.rs\""));
                    json!({
                        "id": 999,
                        "html_url": "https://github.com/acme/app/pull/42#pullrequestreview-999"
                    })
                    .to_string()
                } else if first_line
                    .starts_with("POST /repos/acme/app/pulls/42/comments/55/replies")
                {
                    json!({
                        "id": 56,
                        "html_url": "https://github.com/acme/app/pull/42#discussion_r56"
                    })
                    .to_string()
                } else {
                    "{}".to_string()
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let repo = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "app".into(),
        };
        let provider = GitHubRestProvider::with_endpoints(
            repo,
            base_url.clone(),
            format!("{base_url}/graphql"),
            Some("test-token".into()),
        )
        .unwrap();

        let pr = provider
            .fetch_for_branch("feat/PROJ-123-auth")
            .unwrap()
            .expect("PR found");
        assert_eq!(pr.number, 42);
        assert_eq!(pr.base_ref, "main");
        assert_eq!(pr.checks.len(), 2);
        assert_eq!(pr.checks[0].seconds, Some(134));
        assert_eq!(pr.checks[1].seconds, None, "a status has no length");
        // The list does not say these; the pull request itself does.
        assert_eq!(pr.facts().author.as_deref(), Some("carol"));
        assert_eq!(pr.facts().additions, Some(131));
        assert_eq!(pr.facts().merge, MergeState::Conflicts);
        assert_eq!(pr.facts().checks_read, ChecksRead::All);
        let verdicts = pr.facts().verdicts.as_ref().unwrap();
        assert_eq!(verdicts.len(), 2, "an approval without a word is one");
        assert_eq!(verdicts[0].author, "bob");
        assert_eq!(verdicts[0].state, ReviewState::Approved);
        assert_eq!(pr.threads.len(), 1);
        assert_eq!(pr.threads[0].path, "src/auth.rs");
        assert_eq!(pr.threads[0].comments[0].author, "alice");
        let entries = pr.discussion_entries();
        assert_eq!(entries.len(), 2, "the review without a body is left out");
        assert_eq!(entries[0].author(), "carol");
        assert_eq!(entries[1].phrase(), "requested changes");

        let review_url = provider
            .publish_review(&PublishReviewRequest {
                pr_number: 42,
                verdict: ReviewVerdict::RequestChanges,
                commit_id: None,
                published: Vec::new(),
                repository: None,
                summary_body: "Please tighten token TTL.".into(),
                comments: vec![DraftPrComment {
                    path: "src/auth.rs".into(),
                    line: 18,
                    side: DiffSide::New,
                    body: "Use strict `<` check.".into(),
                }],
            })
            .unwrap();
        assert!(review_url.contains("pullrequestreview-999"));

        let reply_url = provider.reply_to_thread(42, "55", "Fixed!").unwrap();
        assert!(reply_url.contains("discussion_r56"));

        server.join().unwrap();
    }

    /// One canned answer of [`serve`]: its status, headers and body.
    struct Canned {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Canned {
        fn new(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
            }
        }

        fn with_headers(status: u16, headers: &[(&str, &str)], body: impl Into<String>) -> Self {
            Self {
                status,
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                body: body.into(),
            }
        }
    }

    fn write_response(
        stream: &mut std::net::TcpStream,
        status: u16,
        headers: &[(String, String)],
        body: &str,
    ) {
        let reason = match status {
            200 => "OK",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            502 => "Bad Gateway",
            _ => "Error",
        };
        let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
        let mut has_type = false;
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("content-type") {
                has_type = true;
            }
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if !has_type {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
    }

    /// Serves one canned response per request, in order, and returns the request lines seen.
    fn serve(responses: Vec<(u16, String)>) -> (String, thread::JoinHandle<Vec<String>>) {
        serve_canned(
            responses
                .into_iter()
                .map(|(status, body)| Canned::new(status, body))
                .collect(),
        )
    }

    /// Serves canned responses that may carry headers, one per request, in order.
    fn serve_canned(responses: Vec<Canned>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            for answer in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                seen.push(raw.lines().next().unwrap_or("").to_string());
                write_response(&mut stream, answer.status, &answer.headers, &answer.body);
            }
            seen
        });
        (base_url, server)
    }

    fn provider_at(base_url: &str) -> GitHubRestProvider {
        GitHubRestProvider::with_endpoints(
            GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "app".into(),
            },
            base_url.to_string(),
            format!("{base_url}/graphql"),
            Some("test-token".into()),
        )
        .unwrap()
    }

    #[test]
    fn threads_are_resolved_and_reopened_through_graphql_only() {
        let (base_url, server) = serve(vec![
            (
                200,
                r#"{"data":{"resolveReviewThread":{"thread":{"id":"PRRT_1","isResolved":true}}}}"#
                    .to_string(),
            ),
            (
                200,
                r#"{"data":{"unresolveReviewThread":{"thread":{"id":"PRRT_1","isResolved":false}}}}"#
                    .to_string(),
            ),
            (
                200,
                r#"{"errors":[{"message":"Resource not accessible by integration"}]}"#
                    .to_string(),
            ),
            (
                200,
                r#"{"data":{"resolveReviewThread":{"thread":{"id":"PRRT_1","isResolved":false}}}}"#
                    .to_string(),
            ),
        ]);
        let provider = provider_at(&base_url);
        assert_eq!(
            provider.set_thread_resolved("PRRT_1", true).unwrap(),
            "resolved the thread"
        );
        assert_eq!(
            provider.set_thread_resolved("PRRT_1", false).unwrap(),
            "reopened the thread"
        );
        let refused = provider.set_thread_resolved("PRRT_1", true).unwrap_err();
        assert!(refused.to_string().contains("not accessible"), "{refused}");
        let unchanged = provider.set_thread_resolved("PRRT_1", true).unwrap_err();
        assert!(
            unchanged.to_string().contains("did not change"),
            "{unchanged}"
        );
        // A thread read over REST has a comment's id: nothing is sent for it.
        let rest = provider.set_thread_resolved("4242", true).unwrap_err();
        assert!(rest.to_string().contains("GraphQL id"), "{rest}");
        assert_eq!(server.join().unwrap(), ["POST /graphql HTTP/1.1"; 4]);
    }

    #[test]
    fn a_reply_to_a_graphql_thread_goes_through_graphql_and_is_checked() {
        let (base_url, server) = serve(vec![
            (
                200,
                r#"{"data":{"addPullRequestReviewThreadReply":{"comment":{"id":"PRRC_9","url":"https://github.com/acme/app/pull/42#discussion_r9"}}}}"#
                    .to_string(),
            ),
            (
                200,
                r#"{"errors":[{"message":"Could not resolve to a node with the global id"}]}"#
                    .to_string(),
            ),
            (
                200,
                r#"{"data":{"addPullRequestReviewThreadReply":null}}"#.to_string(),
            ),
        ]);
        let provider = provider_at(&base_url);
        assert_eq!(
            provider.reply_to_thread(42, "PRRT_1", "Fixed.").unwrap(),
            "https://github.com/acme/app/pull/42#discussion_r9"
        );
        let refused = provider
            .reply_to_thread(42, "PRRT_1", "Fixed.")
            .unwrap_err();
        assert!(refused.to_string().contains("global id"), "{refused}");
        let empty = provider
            .reply_to_thread(42, "PRRT_1", "Fixed.")
            .unwrap_err();
        assert!(empty.to_string().contains("did not name"), "{empty}");
        assert_eq!(server.join().unwrap(), ["POST /graphql HTTP/1.1"; 3]);
    }

    #[test]
    fn resolving_needs_a_login() {
        let provider = GitHubRestProvider::with_endpoints(
            GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "app".into(),
            },
            "http://127.0.0.1:9".into(),
            "http://127.0.0.1:9/graphql".into(),
            None,
        )
        .unwrap();
        let err = provider.set_thread_resolved("PRRT_1", true).unwrap_err();
        assert!(err.to_string().contains("authentication required"), "{err}");
        assert_eq!(
            err.provider_error().map(|error| error.kind),
            Some(ProviderErrorKind::Unauthenticated)
        );
        let err = provider
            .reply_to_thread(42, "PRRT_1", "Fixed.")
            .unwrap_err();
        assert!(err.to_string().contains("authentication required"), "{err}");
        assert_eq!(
            err.provider_error().map(|error| error.kind),
            Some(ProviderErrorKind::Unauthenticated)
        );
    }

    /// The body GitHub's list-autolinks endpoint returns, as recorded from the API.
    const AUTOLINKS_RESPONSE: &str = r#"[
      {"id": 5501, "key_prefix": "PROJ-", "url_template": "https://jira.example.com/browse/PROJ-<num>", "is_alphanumeric": false},
      {"id": 5502, "key_prefix": "TICKET-", "url_template": "https://tickets.example.com/t/<num>", "is_alphanumeric": true}
    ]"#;

    #[test]
    fn autolinks_are_read_from_the_repository_settings() {
        let (base_url, server) = serve(vec![(200, AUTOLINKS_RESPONSE.to_string())]);
        let links = provider_at(&base_url).fetch_autolinks().unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].key_prefix, "PROJ-");
        assert!(!links[0].is_alphanumeric);
        assert_eq!(links[1].url_template, "https://tickets.example.com/t/<num>");
        assert_eq!(
            server.join().unwrap(),
            ["GET /repos/acme/app/autolinks?per_page=100 HTTP/1.1"]
        );
    }

    #[test]
    fn autolink_failures_say_what_to_do() {
        let not_found = r#"{"message":"Not Found","status":"404"}"#.to_string();
        let forbidden = r#"{"message":"Must have admin rights to Repository."}"#.to_string();
        let (base_url, server) = serve(vec![
            (404, not_found),
            (403, forbidden),
            (401, r#"{"message":"Bad credentials"}"#.to_string()),
            (500, "boom".to_string()),
            (200, "<html>".to_string()),
        ]);
        let provider = provider_at(&base_url);
        let fail = || provider.fetch_autolinks().unwrap_err().to_string();
        for _ in 0..2 {
            let admin = fail();
            assert!(
                admin.contains("admin access") && admin.contains("acme/app"),
                "{admin}"
            );
            assert!(admin.contains("glintdiff autolink import"), "{admin}");
        }
        assert!(fail().contains("gh auth login"));
        assert!(fail().contains("returned 500: boom"));
        assert!(fail().contains("not a JSON array of autolinks"));
        server.join().unwrap();
    }

    fn link_patterns_at(base_url: &str, token: Option<&str>) -> GitHubLinkPatterns {
        let mut provider = provider_at(base_url);
        provider.http.token = token.map(str::to_string);
        GitHubLinkPatterns {
            provider,
            shown_as: "acme/app".to_string(),
        }
    }

    #[test]
    fn link_patterns_are_read_page_by_page_at_the_same_host() {
        let row = |prefix: &str| {
            format!(
                r#"[{{"key_prefix":"{prefix}","url_template":"https://x.example/<num>","is_alphanumeric":false}}]"#
            )
        };
        // The address of the next page is another host's: only that there is one is read.
        let next = [(
            "Link",
            "<https://evil.example/autolinks?page=2>; rel=\"next\"",
        )];
        let (base_url, server) = serve_canned(vec![
            Canned::with_headers(200, &next, row("A-")),
            Canned::new(200, row("B-")),
        ]);
        let read = link_patterns_at(&base_url, Some("test-token"))
            .fetch_link_patterns()
            .unwrap();
        let LinkPatterns::Read { links, cut: false } = read else {
            panic!("{read:?}");
        };
        let prefixes: Vec<_> = links.iter().map(|l| l.key_prefix.as_str()).collect();
        assert_eq!(prefixes, ["A-", "B-"]);
        assert_eq!(
            server.join().unwrap(),
            [
                "GET /repos/acme/app/autolinks?per_page=100 HTTP/1.1",
                "GET /repos/acme/app/autolinks?per_page=100&page=2 HTTP/1.1"
            ]
        );
    }

    #[test]
    fn each_reason_for_no_link_patterns_is_said_and_none_is_a_failure() {
        let body = |message: &str| json!({ "message": message }).to_string();
        let sso = "Resource protected by organization SAML enforcement. You must grant your \
                   Personal Access token access to this organization.";
        let url = "required; url=https://github.com/orgs/acme/sso?authorization_request=A1";
        let (base_url, server) = serve_canned(vec![
            Canned::new(404, body("Not Found")),
            Canned::new(403, body("Must have admin rights to Repository.")),
            Canned::with_headers(403, &[("X-GitHub-SSO", url)], body("Forbidden")),
            Canned::new(403, body(sso)),
            Canned::new(
                403,
                body("Resource not accessible by personal access token"),
            ),
            Canned::new(403, body("Repository\naccess \u{202e}blocked.")),
            Canned::new(500, "boom"),
        ]);
        let patterns = link_patterns_at(&base_url, Some("test-token"));
        let why = || match patterns.fetch_link_patterns().unwrap() {
            LinkPatterns::NotShown(why) => why,
            read => panic!("{read:?}"),
        };
        let says = |why: &str, words: &str| {
            assert!(why.contains(words) && why.contains("acme/app"), "{why}");
            // GitHub says the same to an admin whose login lacks a scope.
            assert!(!why.contains("this account"), "{why}");
        };
        says(
            &why(),
            "it was not found, or the login in use has no admin access to it.",
        );
        says(
            &why(),
            "takes admin access to acme/app and a login that is allowed to use it",
        );
        says(&why(), "single sign-on");
        says(&why(), "single sign-on");
        says(&why(), "token in use is not allowed");
        says(&why(), "refused to show the autolink references");
        assert!(patterns.fetch_link_patterns().is_err());
        server.join().unwrap();

        // Without a login nothing is asked: the server above is gone.
        let read = link_patterns_at(&base_url, None).fetch_link_patterns();
        let Ok(LinkPatterns::NotShown(why)) = read else {
            panic!("{read:?}");
        };
        says(&why, "there is no login to ask with: run `gh auth login`");
    }

    #[test]
    fn a_message_of_github_s_is_one_line_of_bounded_length() {
        let long = format!("Repository\naccess \u{202e}blocked {}", "x".repeat(900));
        let body = json!({ "message": long }).to_string();
        let why = NoAutolinks::of(403, &HeaderMap::new(), &body).reason("acme/app");
        assert!(why.contains(": Repository access blocked x"), "{why}");
        assert!(why.chars().count() < 300, "{why}");
    }

    #[test]
    fn a_list_longer_than_is_kept_is_cut_and_says_so() {
        let page = |from: usize| {
            let row = |n: usize| {
                json!({
                    "key_prefix": format!("A{n}-"),
                    "url_template": "https://x.example/<num>",
                    "is_alphanumeric": false,
                })
            };
            Value::Array((from..from + 600).map(row).collect()).to_string()
        };
        let next = [(
            "Link",
            "<https://api.example/autolinks?page=2>; rel=\"next\"",
        )];
        let (base_url, server) = serve_canned(vec![
            Canned::with_headers(200, &next, page(0)),
            Canned::new(200, page(600)),
        ]);
        let read = link_patterns_at(&base_url, Some("test-token")).fetch_link_patterns();
        let Ok(LinkPatterns::Read { links, cut: true }) = read else {
            panic!("{read:?}");
        };
        assert_eq!(links.len(), MAX_HOST_PATTERNS);
        server.join().unwrap();
    }

    #[test]
    fn a_github_number_is_fetched_as_an_issue_or_a_pull_request() {
        let issue = json!({
            "number": 37,
            "html_url": "https://github.com/acme/app/issues/37",
            "title": "Render images",
            "state": "open",
            "body": "Show pictures in the diff."
        });
        let pull = json!({
            "number": 38,
            "html_url": "https://github.com/acme/app/pull/38",
            "title": "Add image preview",
            "state": "closed",
            "body": null,
            "pull_request": { "merged_at": "2026-01-02T03:04:05Z" }
        });
        let (base_url, server) = serve(vec![
            (200, issue.to_string()),
            (200, pull.to_string()),
            (404, r#"{"message":"Not Found"}"#.to_string()),
        ]);
        let provider = GitHubIssueProvider(provider_at(&base_url));

        let issue = provider.fetch_issue("#37").unwrap().unwrap();
        assert_eq!(issue.display_key, "#37");
        assert_eq!(issue.id, IssueId::github("github.com", "acme/app", 37));
        assert_eq!(issue.backend, "github");
        assert_eq!(issue.state.label(), "open");
        assert_eq!(issue.state.category, crate::issues::StateCategory::Open);
        assert_eq!(issue.description_md, "Show pictures in the diff.");
        assert!(!issue.is_pull_request());

        let pull = provider.fetch_issue("#38").unwrap().unwrap();
        assert_eq!(pull.state.label(), "merged");
        assert_eq!(pull.state.category, crate::issues::StateCategory::Done);
        assert_eq!(pull.title, "Add image preview");
        assert!(pull.is_pull_request());

        assert_eq!(provider.fetch_issue("#39").unwrap(), None);
        // Not a number of this repository: nothing is asked.
        assert_eq!(provider.fetch_issue("PROJ-1").unwrap(), None);
        assert_eq!(provider.fetch_issue("other/repo#4").unwrap(), None);
        assert_eq!(
            server.join().unwrap(),
            [
                "GET /repos/acme/app/issues/37 HTTP/1.1",
                "GET /repos/acme/app/issues/38 HTTP/1.1",
                "GET /repos/acme/app/issues/39 HTTP/1.1",
            ]
        );
    }

    #[test]
    fn a_link_card_reads_an_issue_and_a_pull_request_with_its_branches() {
        let issue = json!({
            "number": 37,
            "html_url": "https://github.com/acme/app/issues/37",
            "title": "Render\u{202e} images",
            "state": "closed",
            "user": { "login": "author" },
            "assignees": [{ "login": "dev" }],
            "labels": [{ "name": "bug" }, { "name": "ui" }],
            "updated_at": "2026-12-03T08:00:00Z",
            "body": "Show <b>pictures</b> in the diff."
        });
        let pull = json!({
            "number": 38,
            "title": "Add image preview",
            "state": "open",
            "draft": true,
            "user": { "login": "author" },
            "body": null,
            "pull_request": { "merged_at": null }
        });
        let pull_detail = json!({
            "base": { "ref": "main" },
            "head": { "ref": "feature/images" },
            "additions": 12, "deletions": 3, "changed_files": 2
        });
        let (base_url, server) = serve(vec![
            (200, issue.to_string()),
            (200, pull.to_string()),
            (200, pull_detail.to_string()),
            (404, r#"{"message":"Not Found"}"#.to_string()),
        ]);
        let provider = provider_at(&base_url);
        let card = provider.fetch_link_card(37).unwrap().unwrap();
        assert_eq!(card.kind, Some(CardKind::Issue));
        assert_eq!(card.state, Some(CardState::Closed));
        assert_eq!(card.title, "Render images");
        assert_eq!(card.author.as_deref(), Some("author"));
        assert_eq!(card.assignees, ["dev"]);
        assert_eq!(card.labels, ["bug", "ui"]);
        assert_eq!(card.excerpt, "Show pictures in the diff.");
        let card = provider.fetch_link_card(38).unwrap().unwrap();
        assert_eq!(card.kind, Some(CardKind::PullRequest));
        assert_eq!(card.state, Some(CardState::Draft));
        assert_eq!(
            card.branches,
            Some(("main".to_string(), "feature/images".to_string()))
        );
        assert_eq!(card.size.map(|s| s.additions), Some(12));
        assert_eq!(provider.fetch_link_card(39).unwrap(), None);
        assert_eq!(
            server.join().unwrap(),
            [
                "GET /repos/acme/app/issues/37 HTTP/1.1",
                "GET /repos/acme/app/issues/38 HTTP/1.1",
                "GET /repos/acme/app/pulls/38 HTTP/1.1",
                "GET /repos/acme/app/issues/39 HTTP/1.1",
            ]
        );
    }

    /// Serves canned HTTP responses on a local port: `respond` maps a request (its first line
    /// and its whole text) to a status and a JSON body. The thread ends with the test process.
    fn serve_http(
        respond: impl Fn(&str, &str) -> (u16, String) + Send + 'static,
    ) -> std::net::SocketAddr {
        serve_http_with_headers(move |first_line, raw| {
            let (status, body) = respond(first_line, raw);
            (status, Vec::new(), body)
        })
    }

    /// As [`serve_http`], with headers in the answer; a `Content-Type` the answer does not name
    /// is `application/json`.
    fn serve_http_with_headers(
        respond: impl Fn(&str, &str) -> (u16, Vec<(String, String)>, String) + Send + 'static,
    ) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first_line = raw.lines().next().unwrap_or("").to_string();
                let (status, headers, body) = respond(&first_line, &raw);
                write_response(&mut stream, status, &headers, &body);
            }
        });
        addr
    }

    /// Serves what `respond` writes for every request, after reading it; the listener stays
    /// bound for the test process, so no other test can take the port.
    fn serve_raw(
        respond: impl Fn(&mut std::net::TcpStream) + Send + 'static,
    ) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let _ = stream.read(&mut buf);
                respond(&mut stream);
            }
        });
        addr
    }

    fn rest_provider(addr: std::net::SocketAddr, token: Option<&str>) -> GitHubRestProvider {
        let base_url = format!("http://{addr}");
        GitHubRestProvider::with_endpoints(
            GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "app".into(),
            },
            base_url.clone(),
            format!("{base_url}/graphql"),
            token.map(str::to_string),
        )
        .unwrap()
    }

    const REST_FROM_FORK: &str =
        include_str!("../../tests/fixtures/github/rest_pull_request_from_fork.json");
    const REST_MERGED: &str =
        include_str!("../../tests/fixtures/github/rest_pull_request_merged.json");
    const REST_NOT_FOUND: &str =
        include_str!("../../tests/fixtures/github/rest_pull_request_not_found.json");
    const MCP_GET: &str =
        include_str!("../../tests/fixtures/github/mcp_pull_request_read_get.json");
    const MCP_LIST: &str = include_str!("../../tests/fixtures/github/mcp_list_pull_requests.json");
    const MCP_CHECK_RUNS: &str =
        include_str!("../../tests/fixtures/github/mcp_pull_request_read_get_check_runs.json");
    const MCP_STATUS: &str =
        include_str!("../../tests/fixtures/github/mcp_pull_request_read_get_status.json");
    const MCP_REVIEW_COMMENTS: &str =
        include_str!("../../tests/fixtures/github/mcp_pull_request_read_get_review_comments.json");
    const MCP_NOT_FOUND: &str = "failed to get pull request: GET https://api.github.com/repos/acme/app/pulls/99999: 404 Not Found []";

    #[test]
    fn rest_lookup_by_number_reads_recorded_pull_requests() {
        let addr = serve_http(|first_line, _| {
            if first_line.starts_with("GET /repos/acme/app/pulls/7 ") {
                (200, REST_FROM_FORK.to_string())
            } else if first_line.starts_with("GET /repos/acme/app/pulls/43 ") {
                (200, REST_MERGED.to_string())
            } else if first_line.starts_with("GET /repos/acme/app/pulls/99999 ") {
                (404, REST_NOT_FOUND.to_string())
            } else if first_line.contains("/check-runs") {
                (
                    200,
                    json!({"check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}]})
                        .to_string(),
                )
            } else {
                (200, "{}".to_string())
            }
        });
        let provider = rest_provider(addr, Some("test-token"));

        // An open pull request whose head branch is in a fork.
        let fork = provider.fetch_by_number(7).unwrap().expect("PR 7");
        assert_eq!(fork.info.number, 7);
        assert_eq!(fork.info.provider, "github");
        assert_eq!(fork.info.state, "open");
        assert_eq!(fork.info.base_ref, "master");
        assert_eq!(fork.info.head_ref, "fix/special-flag-in-config");
        assert_eq!(fork.info.url, "https://github.com/acme/app/pull/7");
        assert_eq!(
            fork.head_sha.as_deref(),
            Some("4dc248f80bd58f0c269bde1a11211fb9383a54ba")
        );
        assert_eq!(
            fork.base_sha.as_deref(),
            Some("3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f")
        );
        assert!(fork.head_in_fork);
        assert_eq!(fork.info.checks.len(), 1, "checks come with the lookup");

        // A merged pull request from a branch of the repository: the base commit is the one
        // from before the merge.
        let merged = provider.fetch_by_number(43).unwrap().expect("PR 43");
        assert_eq!(merged.info.state, "merged");
        assert!(!merged.head_in_fork);
        assert_eq!(
            merged.base_sha.as_deref(),
            Some("e547f623b9ea17e156cc01cca7ae489ed6c87f6c")
        );

        // A number that is not a pull request.
        assert_eq!(provider.fetch_by_number(99999).unwrap(), None);
    }

    #[test]
    fn rest_lookup_by_number_explains_a_refused_request() {
        let addr = serve_http(|_, _| {
            (
                401,
                json!({"message": "Bad credentials", "status": "401"}).to_string(),
            )
        });
        let err = rest_provider(addr, Some("expired"))
            .fetch_by_number(7)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "GitHub refused the request for PR #7 of acme/app (HTTP 401: Bad credentials). The \
             GitHub token in use is not allowed to read it: run `gh auth login`, or set \
             GITHUB_TOKEN to a token that can read the repository."
        );
        let err = rest_provider(addr, None)
            .fetch_by_number(7)
            .unwrap_err()
            .to_string();
        assert!(err.contains("No GitHub login was found"), "{err}");
        assert!(
            !err.contains("expired"),
            "a token never appears in a message"
        );
    }

    fn fixed_now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("a fixed instant")
    }

    /// An hour after [`fixed_now`], so a reset test stays inside the horizon whatever the
    /// calendar says.
    fn fixed_reset() -> i64 {
        fixed_now().timestamp() + 3_600
    }

    fn header_map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    fn reset_at_epoch(seconds: i64) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(seconds, 0)
    }

    #[test]
    fn a_successful_answer_is_not_a_failure() {
        assert_eq!(
            classify_response(200, &header_map(&[]), r#"{"ok":true}"#, true, fixed_now()),
            None
        );
    }

    #[test]
    fn a_successful_graphql_answer_with_a_rate_limit_error_is_a_rate_limit() {
        let reset = fixed_reset();
        let reset_header = reset.to_string();
        let headers = header_map(&[
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", reset_header.as_str()),
        ]);
        let body = json!({
            "data": Value::Null,
            "errors": [{"type": "RATE_LIMITED", "message": "API rate limit exceeded"}]
        })
        .to_string();
        assert_eq!(
            classify_response(200, &headers, &body, true, fixed_now()),
            Some((ProviderErrorKind::RateLimited, reset_at_epoch(reset)))
        );
    }

    #[test]
    fn a_403_that_spent_the_request_limit_is_a_rate_limit() {
        let reset = fixed_reset();
        let reset_header = reset.to_string();
        let headers = header_map(&[
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", reset_header.as_str()),
        ]);
        let body = json!({"message": "API rate limit exceeded"}).to_string();
        for status in [403, 429] {
            assert_eq!(
                classify_response(status, &headers, &body, true, fixed_now()),
                Some((ProviderErrorKind::RateLimited, reset_at_epoch(reset)))
            );
        }
    }

    #[test]
    fn a_429_with_retry_after_is_a_rate_limit() {
        let headers = header_map(&[("Retry-After", "30")]);
        for status in [403, 429] {
            assert_eq!(
                classify_response(status, &headers, "{}", true, fixed_now()),
                Some((
                    ProviderErrorKind::RateLimited,
                    Some(fixed_now() + TimeDelta::seconds(30))
                ))
            );
        }
    }

    #[test]
    fn a_403_about_a_secondary_rate_limit_is_a_rate_limit() {
        let body = json!({
            "message": "You have exceeded a secondary rate limit. Please wait a few minutes."
        })
        .to_string();
        assert_eq!(
            classify_response(403, &header_map(&[]), &body, true, fixed_now()),
            Some((
                ProviderErrorKind::RateLimited,
                Some(fixed_now() + TimeDelta::seconds(60))
            ))
        );
    }

    #[test]
    fn a_401_is_unauthenticated() {
        assert_eq!(
            classify_response(401, &header_map(&[]), "{}", true, fixed_now()),
            Some((ProviderErrorKind::Unauthenticated, None))
        );
    }

    #[test]
    fn another_403_is_forbidden_with_a_token_and_unauthenticated_without() {
        let body = json!({"message": "Resource not accessible by integration"}).to_string();
        assert_eq!(
            classify_response(403, &header_map(&[]), &body, true, fixed_now()),
            Some((ProviderErrorKind::Forbidden, None))
        );
        assert_eq!(
            classify_response(403, &header_map(&[]), &body, false, fixed_now()),
            Some((ProviderErrorKind::Unauthenticated, None))
        );
    }

    #[test]
    fn a_404_is_not_found() {
        assert_eq!(
            classify_response(
                404,
                &header_map(&[]),
                r#"{"message":"Not Found"}"#,
                true,
                fixed_now()
            ),
            Some((ProviderErrorKind::NotFound, None))
        );
    }

    #[test]
    fn a_5xx_or_a_body_that_is_not_json_is_unreachable() {
        assert_eq!(
            classify_response(
                502,
                &header_map(&[]),
                "<!doctype html><title>Bad Gateway</title>",
                true,
                fixed_now()
            ),
            Some((ProviderErrorKind::Unreachable, None))
        );
        assert_eq!(
            classify_response(200, &header_map(&[]), "<html>", true, fixed_now()),
            Some((ProviderErrorKind::Unreachable, None))
        );
    }

    #[test]
    fn anything_else_is_other() {
        assert_eq!(
            classify_response(
                418,
                &header_map(&[]),
                r#"{"message":"I am a teapot"}"#,
                true,
                fixed_now()
            ),
            Some((ProviderErrorKind::Other, None))
        );
    }

    #[test]
    fn a_rate_limited_lookup_keeps_its_kind_retry_time_and_advice() {
        // An hour ahead, so the check does not turn stale with the calendar.
        let reset = Utc::now().timestamp() + 3_600;
        let addr = serve_http_with_headers(move |_, _| {
            (
                403,
                vec![
                    ("X-RateLimit-Remaining".to_string(), "0".to_string()),
                    ("X-RateLimit-Reset".to_string(), reset.to_string()),
                ],
                json!({"message": "API rate limit exceeded for user ID 1."}).to_string(),
            )
        });
        let error = rest_provider(addr, Some("test-token"))
            .fetch_by_number(7)
            .unwrap_err();
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.provider, "github");
        assert_eq!(failure.host.as_deref(), Some("github.com"));
        assert_eq!(failure.kind, ProviderErrorKind::RateLimited);
        assert_eq!(failure.retry_at, reset_at_epoch(reset));
        assert!(
            failure.message.contains("request limit is used up until"),
            "{}",
            failure.message
        );
        assert!(
            !failure.message.contains("gh auth login") && !failure.message.contains("log in"),
            "a rate limit is not a sign-in problem: {}",
            failure.message
        );
    }

    #[test]
    fn a_429_with_retry_after_is_a_rate_limit_through_the_provider() {
        let addr = serve_http_with_headers(|_, _| {
            (
                429,
                vec![("Retry-After".to_string(), "30".to_string())],
                json!({"message": "You are being rate limited."}).to_string(),
            )
        });
        let before = Utc::now();
        let error = rest_provider(addr, Some("test-token"))
            .fetch_by_number(7)
            .unwrap_err();
        let after = Utc::now();
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::RateLimited);
        let retry = failure.retry_at.expect("a retry time");
        assert!(
            retry >= before + TimeDelta::seconds(30) && retry <= after + TimeDelta::seconds(30),
            "{retry} is not thirty seconds after {before}..{after}"
        );
    }

    #[test]
    fn a_graphql_answer_with_a_rate_limit_error_is_a_rate_limit_through_the_provider() {
        // An hour ahead, so the check does not turn stale with the calendar.
        let reset = Utc::now().timestamp() + 3_600;
        let reset_header = reset.to_string();
        let (base_url, server) = serve_canned(vec![Canned::with_headers(
            200,
            &[
                ("X-RateLimit-Remaining", "0"),
                ("X-RateLimit-Reset", reset_header.as_str()),
            ],
            json!({
                "data": Value::Null,
                "errors": [{"type": "RATE_LIMITED", "message": "API rate limit exceeded"}]
            })
            .to_string(),
        )]);
        let error = provider_at(&base_url)
            .graphql("{ viewer { login } }", &json!({}))
            .unwrap_err();
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::RateLimited);
        assert_eq!(failure.retry_at, reset_at_epoch(reset));
        assert_eq!(server.join().unwrap(), ["POST /graphql HTTP/1.1"]);
    }

    #[test]
    fn a_502_html_page_is_unreachable_and_is_not_called_invalid_json() {
        let addr = serve_http_with_headers(|_, _| {
            (
                502,
                vec![("Content-Type".to_string(), "text/html".to_string())],
                "<!doctype html><title>Bad Gateway</title>".to_string(),
            )
        });
        let error = rest_provider(addr, Some("test-token"))
            .fetch_by_number(7)
            .unwrap_err();
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
        assert!(failure.message.contains("502"), "{}", failure.message);
        assert!(
            !failure.message.to_ascii_lowercase().contains("json"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn a_connection_that_brings_no_answer_is_unreachable() {
        let addr = serve_raw(|_| {});
        let error = rest_provider(addr, Some("test-token"))
            .fetch_by_number(7)
            .unwrap_err();
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
        assert!(
            failure.message.contains("could not be reached"),
            "{}",
            failure.message
        );
    }

    /// A publish against `addr`, which is enough of a write to show how a lost answer is said.
    fn publish_against(addr: std::net::SocketAddr) -> CoreError {
        rest_provider(addr, Some("test-token"))
            .publish_review(&PublishReviewRequest {
                pr_number: 7,
                verdict: ReviewVerdict::Comment,
                summary_body: String::new(),
                comments: vec![DraftPrComment {
                    path: "src/lib.rs".into(),
                    line: 3,
                    side: DiffSide::New,
                    body: "here".into(),
                }],
                commit_id: None,
                published: Vec::new(),
                repository: None,
            })
            .unwrap_err()
    }

    #[test]
    fn a_write_whose_answer_never_arrives_says_github_may_have_taken_it() {
        let addr = serve_raw(|_| {});
        let error = publish_against(addr);
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
        assert!(
            failure
                .message
                .contains("not known whether GitHub took the request"),
            "{}",
            failure.message
        );
        assert!(
            !failure.message.contains("could not be sent"),
            "a write whose answer was lost must not claim it was not sent: {}",
            failure.message
        );
    }

    #[test]
    fn a_write_whose_answer_cannot_be_read_says_github_may_have_taken_it() {
        let addr = serve_raw(|stream| {
            // A status and the promise of a body that then stops short.
            let _ = stream.write_all(
                b"HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\
                  Connection: close\r\n\r\n{\"id\"",
            );
        });
        let error = publish_against(addr);
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
        assert!(
            failure.message.contains("could not be read"),
            "{}",
            failure.message
        );
        assert!(
            failure
                .message
                .contains("not known whether GitHub took the request"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn the_rate_limit_time_follows_one_order_for_403_and_429() {
        let now = fixed_now();
        let thirty = Some(now + TimeDelta::seconds(30));
        let reset = reset_at_epoch(fixed_reset());
        let reset_header = fixed_reset().to_string();
        let reset_header = reset_header.as_str();
        let retry = header_map(&[("Retry-After", "30")]);
        let spent = header_map(&[
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", reset_header),
        ]);
        let all = header_map(&[
            ("Retry-After", "30"),
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", reset_header),
        ]);
        let not_spent = header_map(&[
            ("X-RateLimit-Remaining", "4990"),
            ("X-RateLimit-Reset", reset_header),
        ]);
        let reset_only = header_map(&[("X-RateLimit-Reset", reset_header)]);
        let spent_no_reset = header_map(&[("X-RateLimit-Remaining", "0")]);

        // Every 429 is a rate limit, even without headers.
        assert_eq!(
            classify_response(429, &header_map(&[]), "{}", true, now),
            Some((ProviderErrorKind::RateLimited, None))
        );
        assert_eq!(
            classify_response(429, &spent_no_reset, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, None)),
            "a spent allowance without a reset names no time"
        );
        assert_eq!(
            classify_response(429, &reset_only, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, None)),
            "a reset names no time while requests are left"
        );
        assert_eq!(
            classify_response(429, &not_spent, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, None)),
            "a reset names no time while requests are left"
        );
        assert_eq!(
            classify_response(429, &spent, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, reset))
        );
        assert_eq!(
            classify_response(429, &retry, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, thirty))
        );
        assert_eq!(
            classify_response(429, &all, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, thirty)),
            "Retry-After comes before the reset time"
        );

        // A 403 is a rate limit when a header or the message says so, and forbidden otherwise.
        assert_eq!(
            classify_response(403, &spent, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, reset))
        );
        assert_eq!(
            classify_response(403, &retry, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, thirty))
        );
        assert_eq!(
            classify_response(403, &all, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, thirty)),
            "Retry-After comes before the reset time"
        );
        assert_eq!(
            classify_response(403, &not_spent, "{}", true, now),
            Some((ProviderErrorKind::Forbidden, None)),
            "a reset with requests left does not make a 403 a rate limit"
        );
        assert_eq!(
            classify_response(403, &spent_no_reset, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, None)),
            "a spent allowance is a rate limit even without a reset"
        );
        assert_eq!(
            classify_response(403, &reset_only, "{}", true, now),
            Some((ProviderErrorKind::Forbidden, None)),
            "a reset without a spent allowance does not make a 403 a rate limit"
        );
        assert_eq!(
            classify_response(403, &header_map(&[]), "{}", true, now),
            Some((ProviderErrorKind::Forbidden, None))
        );

        let secondary = json!({"message": "You have exceeded a secondary rate limit."}).to_string();
        assert_eq!(
            classify_response(403, &header_map(&[]), &secondary, true, now),
            Some((
                ProviderErrorKind::RateLimited,
                Some(now + TimeDelta::seconds(60))
            ))
        );
        assert_eq!(
            classify_response(403, &retry, &secondary, true, now),
            Some((ProviderErrorKind::RateLimited, thirty)),
            "a named time is never discarded for the secondary wait"
        );
    }

    #[test]
    fn an_unusable_retry_after_is_no_time_and_never_a_panic() {
        let now = fixed_now();
        for value in [
            "100000000000000",
            "9223372036854775807",
            "-1",
            "-9223372036854775808",
            "not-a-number",
            "",
            "0",
        ] {
            let headers = header_map(&[("Retry-After", value)]);
            for status in [403, 429] {
                assert_eq!(
                    classify_response(status, &headers, "{}", true, now),
                    Some((ProviderErrorKind::RateLimited, None)),
                    "Retry-After: {value:?} on {status}"
                );
            }
        }
    }

    #[test]
    fn a_huge_retry_after_through_the_provider_is_a_rate_limit_without_a_time() {
        for value in ["100000000000000", "9223372036854775807"] {
            let addr = serve_http_with_headers(move |_, _| {
                (
                    429,
                    vec![("Retry-After".to_string(), value.to_string())],
                    "{}".to_string(),
                )
            });
            let error = rest_provider(addr, Some("test-token"))
                .fetch_by_number(7)
                .unwrap_err();
            let failure = error.provider_error().expect("a typed provider failure");
            assert_eq!(failure.kind, ProviderErrorKind::RateLimited);
            assert_eq!(failure.retry_at, None, "Retry-After: {value}");
            assert!(failure.message.contains("used up"), "{}", failure.message);
        }
    }

    #[test]
    fn an_http_date_retry_after_is_read_and_a_past_one_is_no_time() {
        let now = fixed_now();
        let at = |raw: &str| {
            DateTime::parse_from_rfc2822(raw)
                .unwrap()
                .with_timezone(&Utc)
        };
        let later = header_map(&[("Retry-After", "Thu, 16 Nov 2023 10:00:00 GMT")]);
        assert_eq!(
            classify_response(403, &later, "{}", true, now),
            Some((
                ProviderErrorKind::RateLimited,
                Some(at("Thu, 16 Nov 2023 10:00:00 GMT"))
            ))
        );
        let past = header_map(&[("Retry-After", "Mon, 13 Nov 2023 10:00:00 GMT")]);
        assert_eq!(
            classify_response(403, &past, "{}", true, now),
            Some((ProviderErrorKind::RateLimited, None))
        );
    }

    #[test]
    fn a_rate_limit_sentence_names_the_time_only_when_it_lies_ahead() {
        let tz = chrono::FixedOffset::east_opt(2 * 3600).expect("a fixed zone");
        let now = DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .expect("a fixed instant")
            .with_timezone(&Utc);
        let at = |raw: &str| {
            DateTime::parse_from_rfc3339(raw)
                .expect("a fixed instant")
                .with_timezone(&Utc)
        };

        assert_eq!(
            rate_limit_message(Some(at("2026-12-09T12:32:00Z")), now, &tz),
            "GitHub's request limit is used up until 14:32. Try again then."
        );
        assert_eq!(
            rate_limit_message(Some(at("2026-12-10T09:00:00Z")), now, &tz),
            "GitHub's request limit is used up until Thu 10 Dec 11:00. Try again then."
        );
        assert_eq!(
            rate_limit_message(None, now, &tz),
            "GitHub's request limit is used up. Try again in a few minutes."
        );
        assert_eq!(
            rate_limit_message(Some(at("1970-01-01T00:00:30Z")), now, &tz),
            "GitHub's request limit is used up. Try again in a few minutes."
        );
    }

    #[test]
    fn a_far_rate_limit_time_is_no_time_even_in_a_positive_offset_zone() {
        let now = DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .expect("a fixed instant")
            .with_timezone(&Utc);
        // The far edge chrono can hold, where a positive offset overflows a local date.
        let far = DateTime::from_timestamp(8_210_266_876_799, 0).expect("chrono's far edge");
        let tz = chrono::FixedOffset::east_opt(9 * 3600).expect("a fixed zone");
        assert_eq!(
            rate_limit_message(Some(far), now, &tz),
            "GitHub's request limit is used up. Try again in a few minutes."
        );
    }

    #[test]
    fn an_unusable_x_ratelimit_reset_is_no_time_and_never_a_panic() {
        let now = fixed_now();
        for value in [
            "8210266876799",
            "-1",
            "-9223372036854775808",
            "not-a-number",
            "",
            "0",
        ] {
            let headers =
                header_map(&[("X-RateLimit-Remaining", "0"), ("X-RateLimit-Reset", value)]);
            for status in [403, 429] {
                assert_eq!(
                    classify_response(status, &headers, "{}", true, now),
                    Some((ProviderErrorKind::RateLimited, None)),
                    "X-RateLimit-Reset: {value:?} on {status}"
                );
            }
        }
    }

    #[test]
    fn a_far_reset_through_the_provider_is_a_rate_limit_without_a_time() {
        let addr = serve_http_with_headers(|_, _| {
            (
                403,
                vec![
                    ("X-RateLimit-Remaining".to_string(), "0".to_string()),
                    ("X-RateLimit-Reset".to_string(), "8210266876799".to_string()),
                ],
                "{}".to_string(),
            )
        });
        let error = rest_provider(addr, Some("test-token"))
            .fetch_by_number(7)
            .unwrap_err();
        let failure = error.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::RateLimited);
        assert_eq!(failure.retry_at, None);
        assert!(
            failure.message.contains("Try again in a few minutes"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn a_refused_connection_is_said_for_a_read_and_for_a_write() {
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let read = rest_provider(addr, Some("test-token"))
            .fetch_by_number(7)
            .unwrap_err();
        let failure = read.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
        assert!(
            failure.message.contains("Check your connection"),
            "{}",
            failure.message
        );

        let write = publish_against(addr);
        let failure = write.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
        assert!(
            failure.message.contains("Check your connection"),
            "{}",
            failure.message
        );
        assert!(
            !failure.write_outcome_unknown(),
            "a connection that never opened was not taken: {}",
            failure.message
        );
    }

    #[test]
    fn a_graphql_read_that_loses_its_answer_is_not_worded_as_a_lost_write() {
        let addr = serve_raw(|_| {});
        let provider = provider_at(&format!("http://{addr}"));

        let read = provider
            .graphql("{ viewer { login } }", &json!({}))
            .unwrap_err();
        let failure = read.provider_error().expect("a typed provider failure");
        assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
        assert!(!failure.write_outcome_unknown(), "{}", failure.message);
        assert!(
            !failure.message.contains("not known whether"),
            "{}",
            failure.message
        );
        assert!(
            failure.message.contains("Check your connection"),
            "{}",
            failure.message
        );

        let write = provider
            .graphql(
                "mutation($id: ID!) { resolveReviewThread(input: { threadId: $id }) \
                 { thread { id } } }",
                &json!({ "id": "PRRT_1" }),
            )
            .unwrap_err();
        let failure = write.provider_error().expect("a typed provider failure");
        assert!(failure.write_outcome_unknown(), "{}", failure.message);
        assert!(
            failure
                .message
                .contains("not known whether GitHub took the request"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn a_published_review_names_the_commit_it_was_written_against() {
        let (seen_tx, seen_rx) = std::sync::mpsc::channel::<String>();
        let addr = serve_http(move |first_line, raw| {
            if first_line.starts_with("POST /repos/acme/app/pulls/7/reviews") {
                let _ = seen_tx.send(raw.split("\r\n\r\n").nth(1).unwrap_or("").to_string());
            }
            (200, json!({"id": 1}).to_string())
        });
        let provider = rest_provider(addr, Some("test-token"));
        let request = |commit_id: Option<&str>| PublishReviewRequest {
            pr_number: 7,
            verdict: ReviewVerdict::Comment,
            summary_body: String::new(),
            comments: vec![DraftPrComment {
                path: "src/lib.rs".into(),
                line: 3,
                side: DiffSide::New,
                body: "here".into(),
            }],
            commit_id: commit_id.map(str::to_string),
            published: Vec::new(),
            repository: None,
        };

        provider
            .publish_review(&request(Some("4dc248f80bd58f0c269bde1a11211fb9383a54ba")))
            .unwrap();
        let body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
        assert_eq!(
            body["commit_id"],
            "4dc248f80bd58f0c269bde1a11211fb9383a54ba"
        );
        assert_eq!(body["comments"][0]["line"], 3);

        // A branch review leaves the commit to the host, as before.
        provider.publish_review(&request(None)).unwrap();
        let body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
        assert!(body.get("commit_id").is_none(), "{body}");
    }

    #[test]
    fn only_the_words_not_found_mean_a_missing_pull_request() {
        assert!(is_not_found_message(MCP_NOT_FOUND));
        // Pull request 404 failing for another reason is that reason, not "not found".
        assert!(!is_not_found_message(
            "failed to get pull request: GET https://api.github.com/repos/acme/app/pulls/404: 500 Internal Server Error []"
        ));
    }

    #[test]
    fn a_deleted_fork_still_counts_as_a_fork() {
        let mut payload: Value = serde_json::from_str(REST_FROM_FORK).unwrap();
        payload["head"]["repo"] = Value::Null;
        let lookup = lookup_from_payload(&payload, "github").unwrap();
        assert!(lookup.head_in_fork);
        assert!(lookup.head_sha.is_some());
    }

    /// A GitHub MCP server that answers `pull_request_read` with the recorded responses.
    fn serve_github_mcp() -> String {
        serve_github_mcp_answering(Some(MCP_REVIEW_COMMENTS))
    }

    /// The recorded GitHub MCP server, answering `get_review_comments` with `review_comments`,
    /// or with an error when there is none.
    fn serve_github_mcp_answering(review_comments: Option<&'static str>) -> String {
        let addr = serve_http(move |first_line, raw| {
            if first_line.starts_with("DELETE ") {
                return (200, String::new());
            }
            let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
            let req: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let Some(id) = req.get("id").cloned() else {
                return (200, String::new());
            };
            let result = match req.get("method").and_then(Value::as_str).unwrap_or("") {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "github-mcp-server" }
                }),
                "tools/list" => json!({
                    "tools": [{ "name": "pull_request_read" }, { "name": "list_pull_requests" }]
                }),
                "tools/call" => {
                    let args = req
                        .pointer("/params/arguments")
                        .cloned()
                        .unwrap_or_default();
                    assert_eq!(args["owner"], "acme");
                    assert_eq!(args["repo"], "app");
                    if req.pointer("/params/name").and_then(Value::as_str)
                        == Some("list_pull_requests")
                    {
                        let text = if args["head"] == "acme:fix/special-flag-in-config" {
                            MCP_LIST
                        } else {
                            "[]"
                        };
                        return (
                            200,
                            json!({"jsonrpc": "2.0", "id": id, "result": {
                                "content": [{ "type": "text", "text": text }]
                            }})
                            .to_string(),
                        );
                    }
                    let number = args["pullNumber"].as_u64().unwrap_or(0);
                    let text = match args["method"].as_str().unwrap_or("") {
                        _ if number != 7 => {
                            return (
                                200,
                                json!({"jsonrpc": "2.0", "id": id, "result": {
                                    "isError": true,
                                    "content": [{ "type": "text", "text": MCP_NOT_FOUND }]
                                }})
                                .to_string(),
                            );
                        }
                        "get" => MCP_GET,
                        "get_check_runs" => MCP_CHECK_RUNS,
                        "get_status" => MCP_STATUS,
                        "get_review_comments" => match review_comments {
                            Some(text) => text,
                            None => {
                                return (
                                    200,
                                    json!({"jsonrpc": "2.0", "id": id, "result": {
                                        "isError": true,
                                        "content": [{ "type": "text", "text": "rate limited" }]
                                    }})
                                    .to_string(),
                                );
                            }
                        },
                        other => panic!("unexpected pull_request_read method {other}"),
                    };
                    json!({ "content": [{ "type": "text", "text": text }] })
                }
                _ => json!({}),
            };
            (
                200,
                json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
            )
        });
        format!("http://{addr}/mcp")
    }

    #[test]
    fn mcp_lookup_by_number_reads_recorded_pull_request_read_responses() {
        let provider = GitHubMcpProvider::new(
            GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "app".into(),
            },
            McpServerConfig::StreamableHttp {
                url: serve_github_mcp(),
                bearer_token_env: None,
                headers: BTreeMap::new(),
            },
            Path::new("/acme/platform"),
        );

        let lookup = provider.fetch_by_number(7).unwrap().expect("PR 7");
        assert_eq!(lookup.info.provider, "github-mcp");
        assert_eq!(lookup.info.number, 7);
        assert_eq!(lookup.info.state, "open");
        assert_eq!(lookup.info.base_ref, "master");
        assert_eq!(lookup.info.url, "https://github.com/acme/app/pull/7");
        assert_eq!(
            lookup.head_sha.as_deref(),
            Some("4dc248f80bd58f0c269bde1a11211fb9383a54ba")
        );
        assert_eq!(
            lookup.base_sha.as_deref(),
            Some("3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f")
        );
        // The MCP server has no `fork` flag: the head and base repositories differ.
        assert!(lookup.head_in_fork);

        assert_eq!(lookup.info.checks.len(), 2);
        assert_eq!(lookup.info.checks[0].conclusion.as_deref(), Some("success"));
        assert_eq!(lookup.info.threads.len(), 1);
        let thread = &lookup.info.threads[0];
        assert!(thread.is_resolved);
        assert_eq!(thread.path, "crates/printer/src/standard.rs");
        assert_eq!(thread.id, "4671813070");
        assert_eq!(thread.comments.len(), 3);
        assert_eq!(thread.comments[2].author, "contributor");

        assert_eq!(provider.fetch_by_number(99999).unwrap(), None);
    }

    #[test]
    fn mcp_branch_lookup_gets_checks_and_threads_from_pull_request_read() {
        let provider = GitHubMcpProvider::new(
            GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "app".into(),
            },
            McpServerConfig::StreamableHttp {
                url: serve_github_mcp(),
                bearer_token_env: None,
                headers: BTreeMap::new(),
            },
            Path::new("/acme/platform"),
        );

        // The server has `list_pull_requests` and `pull_request_read`, and none of the
        // per-method tools older servers had.
        let pr = provider
            .fetch_for_branch("fix/special-flag-in-config")
            .unwrap()
            .expect("the branch's pull request");
        assert_eq!(pr.number, 7);
        assert_eq!(pr.head_ref, "fix/special-flag-in-config");
        assert_eq!(pr.checks.len(), 2);
        assert_eq!(pr.threads.len(), 1);
        assert_eq!(pr.threads[0].comments.len(), 3);
        assert!(
            pr.threads[0].is_outdated,
            "the server says the thread is outdated"
        );
        assert!(pr.threads[0].is_resolved);
        assert!(
            pr.threads[0].comments[0]
                .url
                .as_deref()
                .is_some_and(|u| u.contains("discussion_r"))
        );

        assert_eq!(provider.fetch_for_branch("no-such-branch").unwrap(), None);
    }

    fn mcp_provider(url: String) -> GitHubMcpProvider {
        GitHubMcpProvider::new(
            GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "app".into(),
            },
            McpServerConfig::StreamableHttp {
                url,
                bearer_token_env: None,
                headers: BTreeMap::new(),
            },
            Path::new("/acme/platform"),
        )
    }

    #[test]
    fn review_threads_the_mcp_server_could_not_send_are_unread_not_empty() {
        let provider = mcp_provider(serve_github_mcp_answering(None));
        let lookup = provider.fetch_by_number(7).unwrap().expect("PR 7");
        assert!(lookup.info.threads.is_empty());
        assert!(lookup.info.discussion.unread.threads);

        // What an earlier sync read is kept, and the sentence says so.
        let earlier = mcp_provider(serve_github_mcp())
            .fetch_by_number(7)
            .unwrap()
            .expect("PR 7")
            .info;
        let mut info = lookup.info;
        info.keep_unread_from(Some(&earlier));
        assert_eq!(info.threads, earlier.threads);
        let notes = info.discussion.notes().join(" ");
        assert!(notes.contains("earlier sync"), "{notes}");
    }

    /// Answers `/check-runs` with `total` runs, of which those after the first hundred failed.
    fn check_server(total: usize, statuses: u16) -> std::net::SocketAddr {
        serve_http(move |first_line, _| {
            let page: usize = first_line
                .split("&page=")
                .nth(1)
                .and_then(|rest| rest.split(' ').next())
                .and_then(|page| page.parse().ok())
                .expect("a page is asked for");
            if first_line.contains("/commits/abc/status?") {
                let body = json!({ "total_count": 0, "statuses": [] });
                return (statuses, body.to_string());
            }
            assert!(first_line.contains("/commits/abc/check-runs?"));
            let runs: Vec<Value> = ((page - 1) * REST_PAGE..total.min(page * REST_PAGE))
                .map(|i| {
                    let how = if i < REST_PAGE { "success" } else { "failure" };
                    json!({ "name": format!("job {i}"), "status": "completed", "conclusion": how })
                })
                .collect();
            let body = json!({ "total_count": total, "check_runs": runs });
            (200, body.to_string())
        })
    }

    #[test]
    fn checks_are_read_past_the_first_page_and_what_was_not_read_is_known() {
        let read = |total, statuses, token| {
            rest_provider(check_server(total, statuses), token).fetch_checks("abc")
        };
        let (checks, how) = read(REST_PAGE + 3, 200, Some("t"));
        assert_eq!((checks.len(), how), (REST_PAGE + 3, ChecksRead::All));
        let failed = checks
            .iter()
            .filter(|c| c.conclusion.as_deref() == Some("failure"))
            .count();
        assert_eq!(failed, 3, "the ones that failed are on the second page");

        let most = MAX_CHECK_PAGES * REST_PAGE;
        let (checks, how) = read(most, 200, Some("t"));
        assert_eq!((checks.len(), how), (most, ChecksRead::All));
        let (checks, how) = read(most + 1, 200, Some("t"));
        assert_eq!((checks.len(), how), (most, ChecksRead::Cut));
        // Without a login fewer pages are read.
        let (checks, how) = read(most, 200, None);
        let some = ANONYMOUS_REST_PAGES * REST_PAGE;
        assert_eq!((checks.len(), how), (some, ChecksRead::Cut));

        // One of the two lists fails: the other is kept, and that is not all.
        let (checks, how) = read(3, 502, Some("t"));
        assert_eq!((checks.len(), how), (3, ChecksRead::Unknown));
        assert_eq!(read(0, 200, Some("t")), (Vec::new(), ChecksRead::All));
    }

    #[test]
    fn a_pull_request_without_a_head_commit_has_unknown_checks() {
        let addr = serve_http(|_, _| (200, "[]".into()));
        let mut pr = PullRequestInfo::default();
        rest_provider(addr, None).complete(&mut pr, None);
        assert_eq!(pr.facts().checks_read, ChecksRead::Unknown);
        assert!(!pr.discussion.resolved_unknown, "there are no threads");
    }

    #[test]
    fn a_server_that_knows_no_pages_is_not_read_twice() {
        let one = |total: usize| json!({ "total_count": total, "check_runs": [{ "name": "a" }], "statuses": [] });
        let mut asked = 0;
        let (checks, how) = read_checks(9, |_, _| {
            asked += 1;
            Some(one(5))
        });
        assert_eq!((checks.len(), how), (1, ChecksRead::Cut));
        assert!(asked <= 4, "{asked}");
        let (checks, how) = read_checks(9, |_, _| Some(json!({ "message": "no" })));
        assert_eq!((checks.len(), how), (0, ChecksRead::Unknown));
    }

    /// A server with `tools`, which lists one open pull request and gives `comments` as its
    /// review comments; every other call fails.
    fn failing_mcp(tools: &'static [&'static str], comments: &'static str) -> PullRequestInfo {
        let addr = serve_http(move |_, raw| {
            let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
            let request: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let Some(id) = request.get("id").cloned() else {
                return (200, String::new());
            };
            let result = match request["method"].as_str().unwrap_or("") {
                "initialize" => json!({ "protocolVersion": "2025-03-26" }),
                "tools/list" => {
                    let tools: Vec<_> = tools.iter().map(|name| json!({ "name": name })).collect();
                    json!({ "tools": tools })
                }
                _ => {
                    let name = request["params"]["name"].as_str().unwrap_or("");
                    let method = &request["params"]["arguments"]["method"];
                    let (text, failed) = match name {
                        "list_pull_requests" => (MCP_LIST, false),
                        "get_pull_request_comments" => (comments, false),
                        _ if method == "get_review_comments" => (comments, false),
                        _ => ("403 Resource not accessible", true),
                    };
                    json!({ "isError": failed, "content": [{ "type": "text", "text": text }] })
                }
            };
            let answer = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            (200, answer.to_string())
        });
        mcp_provider(format!("http://{addr}/mcp"))
            .fetch_for_branch("fix/special-flag-in-config")
            .unwrap()
            .expect("the branch's pull request")
    }

    #[test]
    fn checks_an_mcp_server_does_not_give_are_unknown_and_not_none() {
        const FLAT: &str = r#"[{"id":1,"path":"a.rs","line":3,"body":"x"}]"#;
        for tools in [
            &["list_pull_requests", "pull_request_read"][..],
            &["list_pull_requests", "get_pull_request_status"],
            &["list_pull_requests"],
        ] {
            let pr = failing_mcp(tools, "[]");
            assert!(pr.checks.is_empty());
            assert_eq!(pr.facts().checks_read, ChecksRead::Unknown, "{tools:?}");
            assert!(!pr.discussion.resolved_unknown);
        }
        // Comments listed flat do not say which threads are resolved, whichever tool gave them.
        for tools in [
            &["list_pull_requests", "pull_request_read"][..],
            &["list_pull_requests", "get_pull_request_comments"],
        ] {
            let pr = failing_mcp(tools, FLAT);
            assert_eq!(pr.threads.len(), 1);
            assert!(pr.discussion.resolved_unknown, "{tools:?}");
        }
        let whole = mcp_provider(serve_github_mcp()).fetch_by_number(7).unwrap();
        let whole = whole.expect("PR 7").info;
        assert_eq!(whole.facts().checks_read, ChecksRead::All);
        assert!(!whole.discussion.resolved_unknown);
    }

    #[test]
    fn a_long_thread_from_the_mcp_server_is_counted() {
        const LONG_THREAD: &str = r#"{"review_threads":[{"is_resolved":false,"is_outdated":false,
            "total_count":620,"comments":[{"html_url":"https://github.com/acme/app/pull/7#discussion_r1",
            "author":"reviewer","body":"First.","created_at":"2026-01-01T00:00:00Z",
            "path":"a.rs","line":3,"side":"RIGHT"}]}],"pageInfo":{"hasNextPage":false}}"#;
        let info = mcp_provider(serve_github_mcp_answering(Some(LONG_THREAD)))
            .fetch_by_number(7)
            .unwrap()
            .expect("PR 7")
            .info;
        assert_eq!(info.threads.len(), 1);
        assert_eq!(info.discussion.cut.long_threads, 1);
        let said = info.discussion.cut.sentence().unwrap_or_default();
        assert!(said.contains("comments of 1 thread"), "{said}");
    }

    #[test]
    fn a_merged_pull_request_from_the_mcp_server_is_merged() {
        let mut payload: Value = serde_json::from_str(MCP_GET).unwrap();
        payload["state"] = json!("closed");
        payload["merged"] = json!(true);
        let lookup = lookup_from_payload(&payload, "github-mcp").unwrap();
        assert_eq!(lookup.info.state, "merged");
    }

    #[test]
    fn github_mcp_provider_fetches_pr_and_publishes_review_over_streamable_http() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/mcp");

        let server = thread::spawn(move || {
            for _ in 0..12 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                if raw.starts_with("DELETE ") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let req: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let Some(id) = req.get("id").cloned() else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };

                let rpc_resp = match method {
                    "initialize" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "github-mcp-mock" }
                        }
                    }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                { "name": "list_pull_requests" },
                                { "name": "get_pull_request_comments" },
                                { "name": "create_pull_request_review" }
                            ]
                        }
                    }),
                    "tools/call" => {
                        let name = req
                            .pointer("/params/name")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let payload = match name {
                            "list_pull_requests" => json!([{
                                "number": 77,
                                "html_url": "https://github.com/acme/app/pull/77",
                                "title": "MCP PR",
                                "body": "Via GitHub MCP",
                                "state": "open",
                                "base": { "ref": "main" },
                                "head": { "ref": "feat/mcp" }
                            }]),
                            "get_pull_request_comments" => json!([{
                                "id": 101,
                                "path": "src/lib.rs",
                                "line": 9,
                                "side": "RIGHT",
                                "body": "Looks good",
                                "user": { "login": "bob" },
                                "created_at": "2026-01-01T12:00:00Z"
                            }]),
                            "create_pull_request_review" => json!({
                                "html_url": "https://github.com/acme/app/pull/77#review-1"
                            }),
                            _ => json!({}),
                        };
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": payload.to_string() }]
                            }
                        })
                    }
                    _ => json!({"jsonrpc":"2.0","id":id,"result":{}}),
                };

                let text = rpc_resp.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let provider = GitHubMcpProvider::new(
            GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "app".into(),
            },
            McpServerConfig::StreamableHttp {
                url,
                bearer_token_env: None,
                headers: BTreeMap::new(),
            },
            Path::new("/acme/platform"),
        );

        let pr = provider
            .fetch_for_branch("feat/mcp")
            .unwrap()
            .expect("MCP PR");
        assert_eq!(pr.provider, "github-mcp");
        assert_eq!(pr.number, 77);
        assert_eq!(pr.threads.len(), 1);
        assert_eq!(pr.threads[0].comments[0].author, "bob");

        let published = provider
            .publish_review(&PublishReviewRequest {
                pr_number: 77,
                verdict: ReviewVerdict::Approve,
                summary_body: "LGTM".into(),
                comments: Vec::new(),
                commit_id: None,
                published: Vec::new(),
                repository: None,
            })
            .unwrap();
        assert!(published.contains("review-1"));

        drop(provider);
        // Server thread may still be waiting on extra loop iterations; detach cleanly.
        let _ = server;
    }

    fn graphql_page(connection: &str, nodes: Vec<Value>, next: Option<&str>) -> String {
        let conn = json!({
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": nodes,
        });
        let data = if connection == "node" {
            json!({ "data": { "node": { "comments": conn } } })
        } else {
            json!({ "data": { "repository": { "pullRequest": { connection: conn } } } })
        };
        data.to_string()
    }

    fn graphql_comment_node(id: &str, review: Option<u64>) -> Value {
        json!({
            "id": id,
            "url": format!("https://github.com/acme/app/pull/42#discussion_{id}"),
            "body": format!("comment {id}"),
            "createdAt": "2026-01-01T10:00:00Z",
            "author": { "login": "alice" },
            "diffHunk": "@@ -1,2 +1,2 @@\n fn a() {\n+    b()",
            "pullRequestReview": review.map(|r| json!({ "databaseId": r })),
        })
    }

    fn graphql_thread_node(id: &str, comments: Vec<Value>, more: Option<&str>) -> Value {
        json!({
            "id": id,
            "isResolved": false,
            "isOutdated": id == "T_outdated",
            "path": "src/a.rs",
            "line": if id == "T_outdated" { Value::Null } else { json!(2) },
            "originalLine": 2,
            "diffSide": "RIGHT",
            "viewerCanResolve": true,
            "viewerCanUnresolve": false,
            "firstComment": { "nodes": [{ "diffHunk": "@@ -1,2 +1,2 @@\n fn a() {\n+    b()" }] },
            "comments": {
                "totalCount": comments.len() + usize::from(more.is_some()),
                "pageInfo": { "hasNextPage": more.is_some(), "endCursor": more },
                "nodes": comments,
            },
        })
    }

    /// Answers the GraphQL queries of a pull request's discussion by what they ask for and
    /// where they start.
    fn discussion_server(threads: impl Fn(Option<&str>) -> String + Send + 'static) -> String {
        let addr = serve_http(move |first_line, raw| {
            assert!(first_line.starts_with("POST /graphql"), "{first_line}");
            let body = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
            let request: Value = serde_json::from_str(body).unwrap();
            let after = request.pointer("/variables/after").and_then(Value::as_str);
            let query = request["query"].as_str().unwrap_or_default();
            let answer = if query.contains("reviewThreads") {
                threads(after)
            } else if query.contains("node(id") {
                assert_eq!(request["variables"]["id"], "T_long");
                assert_eq!(after, Some("tc1"));
                graphql_page(
                    "node",
                    vec![graphql_comment_node("PRRC_long_2", None)],
                    None,
                )
            } else if query.contains("reviews(") {
                graphql_page(
                    "reviews",
                    vec![json!({
                        "id": "PRR_1", "state": "APPROVED", "body": "Ship it.",
                        "submittedAt": "2026-01-01T11:00:00Z", "author": { "login": "bob" }
                    })],
                    None,
                )
            } else {
                graphql_page("comments", Vec::new(), None)
            };
            (200, answer)
        });
        format!("http://{addr}")
    }

    #[test]
    fn graphql_threads_and_their_comments_are_read_page_by_page() {
        let base = discussion_server(|after| match after {
            None => graphql_page(
                "reviewThreads",
                vec![
                    graphql_thread_node(
                        "T_long",
                        vec![graphql_comment_node("PRRC_long_1", Some(77))],
                        Some("tc1"),
                    ),
                    graphql_thread_node(
                        "T_outdated",
                        vec![graphql_comment_node("PRRC_o", None)],
                        None,
                    ),
                ],
                Some("p2"),
            ),
            Some("p2") => graphql_page(
                "reviewThreads",
                vec![graphql_thread_node(
                    "T_last",
                    vec![graphql_comment_node("PRRC_l", None)],
                    None,
                )],
                None,
            ),
            Some(other) => panic!("unexpected cursor {other}"),
        });
        let provider = provider_at(&base);
        let (threads, discussion) = provider.fetch_discussion(42);

        let ids: Vec<&str> = threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["T_long", "T_outdated", "T_last"]);
        let long = &threads[0];
        assert_eq!(
            long.comments.len(),
            2,
            "the second page of comments is read"
        );
        assert_eq!(long.comments[0].review_id, Some(77));
        assert_eq!(long.total_comments, None, "every comment was read");
        assert!(long.viewer_can_resolve && !long.viewer_can_unresolve);
        assert_eq!(
            long.diff_hunk.as_deref(),
            Some("@@ -1,2 +1,2 @@\n fn a() {\n+    b()")
        );
        let outdated = &threads[1];
        assert!(outdated.is_outdated);
        assert_eq!(
            outdated.line, None,
            "an outdated thread's old line is never its line"
        );
        assert_eq!(outdated.original_line, Some(2));
        assert_eq!(discussion.reviews.len(), 1);
        assert_eq!(discussion.reviews[0].state, ReviewState::Approved);
        assert!(discussion.cut.is_empty());
    }

    #[test]
    fn reading_stops_at_the_cap_and_says_so() {
        let base = discussion_server(|after| {
            let page: usize = after.map_or(0, |c| c.parse().unwrap());
            let nodes = (0..GRAPHQL_PAGE)
                .map(|i| graphql_thread_node(&format!("T{page}_{i}"), Vec::new(), None))
                .collect();
            graphql_page("reviewThreads", nodes, Some(&(page + 1).to_string()))
        });
        let (threads, discussion) = provider_at(&base).fetch_discussion(42);
        assert_eq!(threads.len(), MAX_REVIEW_THREADS);
        assert!(discussion.cut.threads);
        let sentence = discussion.cut.sentence().unwrap();
        assert!(sentence.contains("first 1000 review threads"), "{sentence}");
    }

    #[test]
    fn without_a_token_rest_reads_every_page_and_the_rest_of_the_discussion() {
        let addr = serve_http(|first_line, _| {
            let page = |n: usize, from: u64| -> String {
                let items: Vec<Value> = (0..n as u64)
                    .map(|i| {
                        json!({
                            "id": from + i,
                            "path": "src/a.rs",
                            "line": Value::Null,
                            "original_line": 4,
                            "side": "RIGHT",
                            "diff_hunk": "@@ -4 +4 @@\n+x",
                            "pull_request_review_id": 9,
                            "html_url": format!("https://github.com/acme/app/pull/42#discussion_r{}", from + i),
                            "user": { "login": "alice" },
                            "body": "outdated",
                            "created_at": "2026-01-01T10:00:00Z"
                        })
                    })
                    .collect();
                Value::Array(items).to_string()
            };
            let body = if first_line.contains("/pulls/42/comments?per_page=100&page=1 ") {
                page(REST_PAGE, 1)
            } else if first_line.contains("/pulls/42/comments?per_page=100&page=2 ") {
                page(3, 1000)
            } else if first_line.contains("/pulls/42/reviews?per_page=100&page=1 ") {
                json!([{
                    "id": 9, "state": "COMMENTED", "body": "A few notes.",
                    "submitted_at": "2026-01-01T09:00:00Z", "user": { "login": "alice" },
                    "html_url": "https://github.com/acme/app/pull/42#pullrequestreview-9"
                }])
                .to_string()
            } else if first_line.contains("/issues/42/comments?per_page=100&page=1 ") {
                json!([{
                    "id": 5, "body": "Thanks!", "created_at": "2026-01-01T12:00:00Z",
                    "user": { "login": "carol" },
                    "html_url": "https://github.com/acme/app/pull/42#issuecomment-5"
                }])
                .to_string()
            } else {
                panic!("unexpected request {first_line}");
            };
            (200, body)
        });
        let (threads, discussion) = rest_provider(addr, None).fetch_discussion(42);
        assert_eq!(threads.len(), REST_PAGE + 3, "both pages are read");
        assert!(threads.iter().all(|t| t.is_outdated && t.line.is_none()));
        assert_eq!(threads[0].original_line, Some(4));
        assert_eq!(threads[0].comments[0].review_id, Some(9));
        assert_eq!(discussion.reviews.len(), 1);
        assert_eq!(discussion.conversation.len(), 1);
        assert_eq!(discussion.conversation[0].author, "carol");
        assert!(discussion.cut.is_empty());
        assert!(
            discussion.resolved_unknown,
            "REST does not say which threads are resolved"
        );
    }

    #[test]
    fn graphql_errors_fall_back_to_rest() {
        let addr = serve_http(|first_line, _| {
            if first_line.starts_with("POST /graphql") {
                (
                    200,
                    json!({ "errors": [{ "message": "nope" }] }).to_string(),
                )
            } else {
                (200, "[]".to_string())
            }
        });
        let (threads, discussion) = rest_provider(addr, Some("t")).fetch_discussion(42);
        assert!(threads.is_empty());
        let nobody = PrFacts {
            verdicts: Some(Vec::new()),
            ..PrFacts::default()
        };
        assert_eq!(
            discussion,
            PrDiscussion {
                facts: nobody,
                ..PrDiscussion::default()
            }
        );
    }

    /// The GraphQL query a request carries, and its variables.
    fn graphql_request(raw: &str) -> (String, Value) {
        let body = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
        let request: Value = serde_json::from_str(body).unwrap();
        (
            request["query"].as_str().unwrap_or_default().to_string(),
            request["variables"].clone(),
        )
    }

    #[test]
    fn a_part_that_fails_is_marked_unread_and_the_others_are_kept() {
        let addr = serve_http(|first_line, raw| {
            if first_line.starts_with("POST /graphql") {
                let (query, _) = graphql_request(raw);
                if query.contains("reviewThreads") {
                    return (
                        200,
                        graphql_page(
                            "reviewThreads",
                            vec![graphql_thread_node(
                                "T1",
                                vec![graphql_comment_node("C1", None)],
                                None,
                            )],
                            None,
                        ),
                    );
                }
                if query.contains("reviews(") {
                    return (502, "{}".into());
                }
                return (200, graphql_page("comments", Vec::new(), None));
            }
            // The REST fallback for the reviews fails too.
            (500, "{}".into())
        });
        let (threads, discussion) = rest_provider(addr, Some("t")).fetch_discussion(42);
        assert_eq!(threads.len(), 1, "the threads GraphQL read are kept");
        assert!(threads[0].viewer_can_resolve, "and stay GraphQL's");
        assert!(!discussion.resolved_unknown);
        assert!(discussion.unread.reviews);
        assert!(!discussion.unread.threads && !discussion.unread.conversation);
        assert_eq!(
            discussion.notes(),
            ["Could not read the review summaries from GitHub. Sync again to retry."]
        );
    }

    #[test]
    fn a_rest_page_that_fails_is_unread_not_empty() {
        let addr = serve_http(|first_line, _| {
            if first_line.contains("/pulls/42/comments?per_page=100&page=1 ") {
                let items: Vec<Value> = (0..REST_PAGE as u64)
                    .map(|i| json!({ "id": i + 1, "path": "a.rs", "line": 1, "body": "x" }))
                    .collect();
                (200, Value::Array(items).to_string())
            } else if first_line.contains("/pulls/42/comments?per_page=100&page=2 ") {
                (500, "{}".into())
            } else {
                (200, "[]".into())
            }
        });
        let (threads, discussion) = rest_provider(addr, None).fetch_discussion(42);
        assert!(threads.is_empty());
        assert!(discussion.unread.threads);
        assert!(!discussion.unread.reviews);
    }

    #[test]
    fn without_a_login_only_a_few_pages_are_read_and_that_is_said() {
        let addr = serve_http(|first_line, _| {
            if first_line.contains("/pulls/42/comments?") {
                let page: u64 = first_line
                    .split("&page=")
                    .nth(1)
                    .and_then(|r| r.split(' ').next())
                    .and_then(|n| n.parse().ok())
                    .unwrap();
                assert!(
                    page as usize <= ANONYMOUS_REST_PAGES,
                    "page {page} was asked for"
                );
                let items: Vec<Value> = (0..REST_PAGE as u64)
                    .map(|i| json!({ "id": page * 1000 + i, "path": "a.rs", "line": 1, "body": "x" }))
                    .collect();
                (200, Value::Array(items).to_string())
            } else {
                (200, "[]".into())
            }
        });
        let (threads, discussion) = rest_provider(addr, None).fetch_discussion(42);
        assert_eq!(threads.len(), ANONYMOUS_REST_PAGES * REST_PAGE);
        assert!(discussion.cut.review_comments && discussion.cut.anonymous);
        assert!(
            discussion
                .cut
                .sentence()
                .unwrap()
                .contains("without a GitHub login"),
            "{:?}",
            discussion.cut.sentence()
        );
    }

    #[test]
    fn a_page_that_brings_nothing_new_ends_the_reading() {
        for repeat_cursor in [false, true] {
            let addr = serve_http(move |_, raw| {
                let (query, vars) = graphql_request(raw);
                if !query.contains("reviewThreads") {
                    return (
                        200,
                        graphql_page(
                            if query.contains("reviews(") {
                                "reviews"
                            } else {
                                "comments"
                            },
                            Vec::new(),
                            None,
                        ),
                    );
                }
                let nodes = if repeat_cursor || vars["after"].is_null() {
                    vec![graphql_thread_node("T1", Vec::new(), None)]
                } else {
                    Vec::new()
                };
                (200, graphql_page("reviewThreads", nodes, Some("same")))
            });
            let (threads, discussion) = rest_provider(addr, Some("t")).fetch_discussion(42);
            assert!(!threads.is_empty(), "repeat_cursor={repeat_cursor}");
            assert!(discussion.cut.threads, "repeat_cursor={repeat_cursor}");
        }
    }

    #[test]
    fn a_graphql_thread_stops_at_the_comment_cap() {
        let addr = serve_http(|_, raw| {
            let (query, vars) = graphql_request(raw);
            let page = |prefix: &str| -> Vec<Value> {
                (0..GRAPHQL_PAGE)
                    .map(|i| graphql_comment_node(&format!("{prefix}{i}"), None))
                    .collect()
            };
            let answer = if query.contains("reviewThreads") {
                graphql_page(
                    "reviewThreads",
                    vec![graphql_thread_node("T_long", page("first"), Some("c0"))],
                    None,
                )
            } else if query.contains("node(id") {
                let n: usize = vars["after"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches('c')
                    .parse()
                    .unwrap();
                graphql_page(
                    "node",
                    page(&format!("p{n}_")),
                    Some(&format!("c{}", n + 1)),
                )
            } else if query.contains("reviews(") {
                graphql_page("reviews", Vec::new(), None)
            } else {
                graphql_page("comments", Vec::new(), None)
            };
            (200, answer)
        });
        let (threads, discussion) = rest_provider(addr, Some("t")).fetch_discussion(42);
        assert_eq!(threads[0].comments.len(), MAX_THREAD_COMMENTS);
        assert_eq!(discussion.cut.long_threads, 1);
        assert!(
            discussion
                .cut
                .sentence()
                .unwrap()
                .contains("the first 500 comments of 1 thread")
        );
    }

    #[test]
    fn a_rest_thread_stops_at_the_comment_cap() {
        let addr = serve_http(|first_line, _| {
            if first_line.starts_with("POST /graphql") {
                return (200, json!({ "errors": [{ "message": "no" }] }).to_string());
            }
            if first_line.contains("/pulls/42/comments?") {
                let page: u64 = first_line
                    .split("&page=")
                    .nth(1)
                    .and_then(|r| r.split(' ').next())
                    .and_then(|n| n.parse().ok())
                    .unwrap();
                let items: Vec<Value> = if page <= 6 {
                    (0..REST_PAGE as u64)
                        .map(|i| {
                            let id = page * 1000 + i;
                            json!({ "id": id, "in_reply_to_id": if id == 1000 { Value::Null } else { json!(1000) },
                                    "path": "a.rs", "line": 1, "body": "x" })
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                return (200, Value::Array(items).to_string());
            }
            (200, "[]".into())
        });
        let (threads, discussion) = rest_provider(addr, Some("t")).fetch_discussion(42);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].comments.len(), MAX_THREAD_COMMENTS);
        assert_eq!(threads[0].total_comments, Some(600));
        assert_eq!(discussion.cut.long_threads, 1);
        assert!(!discussion.cut.threads);
    }

    #[test]
    fn the_diff_hunk_is_read_once_per_thread() {
        assert!(THREADS_QUERY.contains("firstComment: comments(first: 1) { nodes { diffHunk } }"));
        assert_eq!(THREADS_QUERY.matches("diffHunk").count(), 1);
        assert!(!THREAD_COMMENTS_QUERY.contains("diffHunk"));
    }

    #[cfg(unix)]
    #[test]
    fn gh_cli_auth_token_times_out_when_gh_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let script = crate::test_support::write_executable(
            dir.path(),
            "fake-gh",
            "#!/bin/sh\nexec sleep 30\n",
        );
        let started = std::time::Instant::now();
        assert_eq!(
            gh_cli_auth_token_with(
                script.as_os_str(),
                "github.com",
                std::time::Duration::from_millis(150),
            ),
            None
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
