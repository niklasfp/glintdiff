//! The GitHub implementation of [`ReviewQueueProvider`]: the open pull requests a search
//! lists, the thread counts and CI that enrich them, and which hosts and which login a queue
//! is for.
//!
//! The queue reads in two steps, because one request that asks for both is slow on GitHub and
//! several searches aliased into one request fail there: [`ReviewQueueProvider::list`] sends
//! one GraphQL `search` per call with the cheap fields only, and
//! [`ReviewQueueProvider::enrich`] asks for threads and CI by node id in small batches.
//!
//! Requests go through GlintDiff's own HTTP client ([`GitHubHttp`]) with a login found for
//! that host alone ([`queue_token`]); `gh` is only ever run to find a token or the hosts it is
//! signed in to, never to make a request. A host that is not GitHub's is refused before a
//! token is looked up for it.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::config::{AppConfig, GitHubBackend, GitHubConfig};
use crate::error::{CoreError, Result};
use crate::issues::IssueLink;
use crate::issues::state as issue_states;
use crate::providers::ReviewState;
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::providers::github::{
    GITHUB_SIGN_IN, GitHubHttp, graphql_pages, graphql_url_for_host, resolve_github_token,
    truncate_error,
};
use crate::references::is_github_host;
use crate::review_queue::detail::{
    CheckLine, CheckOutcome, LatestReview, MAX_CLOSING_ISSUES, MAX_DETAIL_CHECKS,
    MAX_DETAIL_REVIEWS, PullRequestDetail,
};
use crate::review_queue::provider::{
    QueueEnrichment, QueueListing, QueueSearch, ReviewQueueProvider,
};
use crate::review_queue::query::{HostSearch, HostTerm, HostTermKind, UserRef};
use crate::review_queue::{
    CiRollup, DiffSize, Involvement, Known, MyReview, QueueAuthor, QueueItem, QueueItemKey,
    RequestedReviewer, ReviewDecision, Reviewer, ThreadCount,
};

/// Rows asked for per page of a search.
pub const QUEUE_PAGE: usize = 25;
/// Pull requests asked about per enrichment request.
pub const ENRICH_BATCH: usize = 10;

/// How long `gh auth status` or `gh auth token` may take before it is stopped: it may ask a
/// host over the network, and one behind a VPN that is down can keep it waiting indefinitely.
pub(crate) const GH_STATUS_LIMIT: Duration = Duration::from_secs(5);

/// What every search of the queue starts with.
const BASE_SEARCH: &str = "is:pr is:open archived:false";

/// The login's own name, and what is left of its request budget.
const VIEWER_QUERY: &str = "query { viewer { login } rateLimit { remaining resetAt } }";

/// One page of a search, with the cheap fields of each pull request only.
const LIST_QUERY: &str = "query($q: String!, $first: Int!, $after: String) {
    rateLimit { remaining resetAt }
    search(type: ISSUE, query: $q, first: $first, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { ... on PullRequest {
            id number title url isDraft createdAt updatedAt baseRefName headRefOid
            additions deletions changedFiles reviewDecision
            repository { nameWithOwner }
            author { __typename login }
            labels(first: 20) { nodes { name } }
            assignees(first: 10) { nodes { login } }
            reviewRequests(first: 20) { nodes {
                asCodeOwner
                requestedReviewer {
                    __typename
                    ... on User { login }
                    ... on Team { slug organization { login } }
                }
            } }
            viewerLatestReview { state submittedAt commit { oid } }
        } }
    }
}";

/// The threads and the CI of a batch of pull requests, by node id.
const ENRICH_QUERY: &str = "query($ids: [ID!]!) {
    rateLimit { remaining resetAt }
    nodes(ids: $ids) { ... on PullRequest {
        id
        reviewThreads(first: 100) { totalCount pageInfo { hasNextPage } nodes { isResolved } }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
    } }
}";

/// What the details pane adds to a listed pull request, by node id.
const DETAIL_QUERY: &str = "query($id: ID!) {
    rateLimit { remaining resetAt }
    node(id: $id) { ... on PullRequest {
        id number title state isDraft merged updatedAt body headRefName baseRefName
        closingIssuesReferences(first: 10) { nodes {
            number title url state stateReason repository { nameWithOwner }
        } }
        latestReviews(first: 30) { nodes { state author { login } } }
        commits(last: 1) { nodes { commit { statusCheckRollup { state contexts(first: 30) {
            totalCount
            nodes {
                __typename
                ... on CheckRun { name status conclusion }
                ... on StatusContext { context state }
            }
        } } } } }
    } }
}";

/// Said for every host while GitHub is read through an MCP server.
const MCP_BACKEND: &str = "The Review Queue reads GitHub through the gh CLI / REST connection, \
     and GitHub is set to use an MCP server. Switch the GitHub connection to gh CLI / REST in \
     Settings to use the Review Queue.";

/// What GitHub last said is left of the login's GraphQL budget.
#[derive(Clone, Copy, Debug)]
struct Budget {
    remaining: i64,
    reset_at: Option<DateTime<Utc>>,
}

/// The Review Queue's provider for one GitHub host (GitHub.com or a GitHub Enterprise Server)
/// and the login found for it.
pub struct GitHubQueueProvider {
    http: GitHubHttp,
    budget: Mutex<Option<Budget>>,
}

impl GitHubQueueProvider {
    /// The provider for `host` with the login [`queue_token`] finds for it. Refused, before
    /// any token is looked up, while `[github] backend` is an MCP server and for a host that
    /// is neither a GitHub host nor one `gh` is signed in to. Blocking: it may run `gh`.
    pub fn from_config(host: &str, cfg: &GitHubConfig) -> Result<Self> {
        Self::from_config_with(
            host,
            cfg,
            || gh_auth_hosts(OsStr::new("gh"), GH_STATUS_LIMIT).unwrap_or_default(),
            queue_token,
        )
    }

    /// [`Self::from_config`] with the hosts `gh` lists given by `gh_hosts`, which is asked
    /// only when the host's name does not already say it is GitHub's, and the login found by
    /// `token`, which is asked only for a host that is not refused.
    fn from_config_with(
        host: &str,
        cfg: &GitHubConfig,
        gh_hosts: impl FnOnce() -> Vec<String>,
        token: impl FnOnce(&str, &GitHubConfig) -> Option<String>,
    ) -> Result<Self> {
        let host = normalize_host(host);
        if cfg.backend == GitHubBackend::Mcp {
            return Err(refusal(
                &host,
                ProviderErrorKind::Unsupported,
                MCP_BACKEND.to_string(),
            ));
        }
        if !is_github_host(&host, cfg.host.as_deref()) && !gh_hosts().contains(&host) {
            return Err(not_a_github_host(&host));
        }
        let Some(token) = token(&host, cfg) else {
            // The environment's token belongs to the configured host alone, so another host
            // is signed in to through `gh` only.
            if host != home_host(cfg) {
                return Err(refusal(
                    &host,
                    ProviderErrorKind::Unauthenticated,
                    no_login_for(&host),
                ));
            }
            return Err(refusal(
                &host,
                ProviderErrorKind::Unauthenticated,
                GITHUB_SIGN_IN.to_string(),
            ));
        };
        Self::build(host.clone(), graphql_url_for_host(&host), Some(token))
    }

    /// The provider for `host` at an explicit GraphQL endpoint (tests, GitHub Enterprise
    /// Server). Only a host whose name says it is GitHub's is accepted here.
    pub fn with_endpoints(host: &str, graphql_url: String, token: Option<String>) -> Result<Self> {
        let host = normalize_host(host);
        if !is_github_host(&host, None) {
            return Err(not_a_github_host(&host));
        }
        Self::build(host, graphql_url, token)
    }

    fn build(host: String, graphql_url: String, token: Option<String>) -> Result<Self> {
        if token.is_none() {
            return Err(refusal(
                &host,
                ProviderErrorKind::Unauthenticated,
                GITHUB_SIGN_IN.to_string(),
            ));
        }
        Ok(Self {
            http: GitHubHttp::new(host, graphql_url, token)?,
            budget: Mutex::new(None),
        })
    }

    /// Runs one GraphQL query and returns its answer once the value at `expect` (a JSON
    /// pointer) is in it. Errors that come with that value (a repository the login may not
    /// see among the results) leave the rest of the answer usable; errors without it are the
    /// failure of the request. Every answer's `rateLimit` is kept, and a budget that is spent
    /// stops the next request before it is sent, until the reset GitHub named. A refusal is
    /// reported with the time it names itself, or none: the budget's reset says nothing about
    /// a secondary limit, which lasts a minute.
    fn query(&self, query: &str, variables: &Value, expect: &str) -> Result<Value> {
        let now = Utc::now();
        if let Some(Budget {
            remaining,
            reset_at: Some(reset_at),
        }) = self.budget()
            && remaining <= 0
            && reset_at > now
        {
            return Err(self.http.rate_limit_error(Some(reset_at), now));
        }
        let answer = self.http.graphql_answer(query, variables)?;
        if let Some(budget) = budget_of(&answer)
            && let Ok(mut kept) = self.budget.lock()
        {
            *kept = Some(budget);
        }
        match answer.pointer(expect) {
            Some(value) if !value.is_null() => Ok(answer),
            _ => Err(self.answer_failure(&answer)),
        }
    }

    fn budget(&self) -> Option<Budget> {
        self.budget.lock().ok().and_then(|budget| *budget)
    }

    /// The failure of an answer that lacks what was asked for.
    fn answer_failure(&self, answer: &Value) -> CoreError {
        let errors = answer
            .get("errors")
            .and_then(Value::as_array)
            .filter(|errors| !errors.is_empty());
        let Some(errors) = errors else {
            return self.http.failure(
                ProviderErrorKind::Other,
                None,
                "GitHub's answer to the Review Queue did not hold what was asked for. Try again \
                 later."
                    .to_string(),
            );
        };
        let kind = match errors[0].get("type").and_then(Value::as_str) {
            Some("FORBIDDEN" | "INSUFFICIENT_SCOPES") => ProviderErrorKind::Forbidden,
            Some("NOT_FOUND") => ProviderErrorKind::NotFound,
            Some("UNAUTHENTICATED") => ProviderErrorKind::Unauthenticated,
            _ => ProviderErrorKind::Other,
        };
        let said = errors
            .iter()
            .filter_map(|error| error.get("message").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("; ");
        let said = truncate_error(&said);
        let said = said.trim_end_matches('.');
        let message = if said.is_empty() {
            "GitHub refused the Review Queue's request without saying why. Try again later."
                .to_string()
        } else {
            format!("GitHub refused the Review Queue's request: {said}.")
        };
        self.http.failure(kind, None, message)
    }
}

impl ReviewQueueProvider for GitHubQueueProvider {
    fn provider_name(&self) -> &'static str {
        "github"
    }

    fn host(&self) -> &str {
        self.http.host()
    }

    fn viewer(&self) -> Result<String> {
        let answer = self.query(VIEWER_QUERY, &json!({}), "/data/viewer")?;
        answer
            .pointer("/data/viewer/login")
            .and_then(Value::as_str)
            .filter(|login| !login.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                self.http.failure(
                    ProviderErrorKind::Other,
                    None,
                    "GitHub did not say which login the Review Queue is using. Try again later."
                        .to_string(),
                )
            })
    }

    fn list(&self, search: &QueueSearch, cap: usize) -> Result<QueueListing> {
        let involvement = involvement_of(search);
        let host = self.http.host();
        let mut seen = HashSet::new();
        // A row that is not a pull request, `null`, or one a search that shifted between pages
        // brought twice is dropped before it counts against the cap.
        let (items, truncated) = graphql_pages(
            |variables| self.query(LIST_QUERY, variables, "/data/search"),
            json!({ "q": search_string(search) }),
            "/data/search",
            cap,
            QUEUE_PAGE,
            |node| {
                queue_item(&node, host, involvement)
                    .filter(|item| seen.insert(item.node_id.clone()))
            },
        )?;
        Ok(QueueListing { items, truncated })
    }

    fn enrich(&self, node_ids: &[String]) -> Result<Vec<(String, QueueEnrichment)>> {
        let mut out = Vec::with_capacity(node_ids.len());
        for batch in node_ids.chunks(ENRICH_BATCH) {
            let answer = self.query(ENRICH_QUERY, &json!({ "ids": batch }), "/data/nodes")?;
            let errors = answer
                .get("errors")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let nodes = answer
                .pointer("/data/nodes")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for (index, node) in nodes.iter().enumerate() {
                let Some(id) = node.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if batch.iter().any(|asked| asked == id) {
                    let refused = Refused::of(errors, index);
                    out.push((id.to_string(), enrichment(node, refused)));
                }
            }
        }
        Ok(out)
    }

    fn detail(&self, key: &QueueItemKey, node_id: &str) -> Result<PullRequestDetail> {
        let gone = || {
            self.http.failure(
                ProviderErrorKind::NotFound,
                None,
                format!("GitHub no longer has {}.", key.label()),
            )
        };
        let answer = match self.query(DETAIL_QUERY, &json!({ "id": node_id }), "/data") {
            Ok(answer) => answer,
            Err(error)
                if error
                    .provider_error()
                    .is_some_and(|e| e.kind == ProviderErrorKind::NotFound) =>
            {
                return Err(gone());
            }
            Err(error) => return Err(error),
        };
        let node = answer.pointer("/data/node").unwrap_or(&Value::Null);
        if node.is_null() {
            // Gone only when GitHub says so, or says nothing at all: an `errors` it did not
            // shape as a list is a refusal, not a deletion.
            let not_found = match answer.get("errors") {
                None | Some(Value::Null) => true,
                Some(Value::Array(errors)) => {
                    errors.is_empty()
                        || errors
                            .iter()
                            .any(|e| e.get("type").and_then(Value::as_str) == Some("NOT_FOUND"))
                }
                Some(_) => false,
            };
            if not_found {
                return Err(gone());
            }
            return Err(node_refusal(self.answer_failure(&answer)));
        }
        if node.get("number").and_then(Value::as_u64) != Some(key.number) {
            return Err(gone());
        }
        let refused = match answer.get("errors") {
            None | Some(Value::Null) => DetailRefused::default(),
            Some(Value::Array(errors)) => DetailRefused::of(errors),
            Some(_) => DetailRefused::all(),
        };
        Ok(pull_request_detail(node, key, refused, Utc::now()))
    }
}

/// GitHub's refusal of the one pull request it was asked about. It is about that pull request
/// (its organisation's single sign-on, an app the organisation restricts), not about the
/// host, so it is never a kind that holds every other row of the host.
fn node_refusal(failure: CoreError) -> CoreError {
    match failure {
        CoreError::ProviderRequest(mut error) if error.kind == ProviderErrorKind::Forbidden => {
            error.kind = ProviderErrorKind::Other;
            CoreError::ProviderRequest(error)
        }
        other => other,
    }
}

/// The fields of a [`DETAIL_QUERY`] answer GitHub refused: `null` with an error whose `path`
/// leads to it. An error without a path could be about any field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DetailRefused {
    closing_issues: bool,
    reviews: bool,
    checks: bool,
}

impl DetailRefused {
    fn all() -> Self {
        Self {
            closing_issues: true,
            reviews: true,
            checks: true,
        }
    }

    fn of(errors: &[Value]) -> Self {
        let all = Self::all();
        let mut refused = Self::default();
        for error in errors {
            let Some(path) = error.get("path").and_then(Value::as_array) else {
                return all;
            };
            if path.first().and_then(Value::as_str) != Some("node") {
                continue;
            }
            match path.get(1).and_then(Value::as_str) {
                Some("closingIssuesReferences") => refused.closing_issues = true,
                Some("latestReviews") => refused.reviews = true,
                Some("commits") => refused.checks = true,
                Some(_) => {}
                None => return all,
            }
        }
        refused
    }
}

/// The details of the pull request `node` (an answer to [`DETAIL_QUERY`]); a field GitHub
/// refused is unknown.
fn pull_request_detail(
    node: &Value,
    key: &QueueItemKey,
    refused: DetailRefused,
    now: DateTime<Utc>,
) -> PullRequestDetail {
    let text = |pointer: &str| text_at(node, pointer).unwrap_or_default().to_string();
    let merged = node.get("merged").and_then(Value::as_bool) == Some(true);
    let draft = node.get("isDraft").and_then(Value::as_bool) == Some(true);
    let state = issue_states::github_pull_state(&text("/state"), draft, merged);
    let closing_issues = match node.pointer("/closingIssuesReferences/nodes") {
        Some(Value::Array(nodes)) if !refused.closing_issues => Known::Known(
            nodes
                .iter()
                .filter_map(|issue| closing_issue(issue, key))
                .take(MAX_CLOSING_ISSUES)
                .collect(),
        ),
        _ => Known::Unknown,
    };
    let reviews = match node.pointer("/latestReviews/nodes") {
        Some(Value::Array(nodes)) if !refused.reviews => Known::Known(
            nodes
                .iter()
                .filter_map(|review| {
                    Some(LatestReview {
                        login: text_at(review, "/author/login")?.to_string(),
                        state: ReviewState::from_github(text_at(review, "/state")?)?,
                    })
                })
                .take(MAX_DETAIL_REVIEWS)
                .collect(),
        ),
        _ => Known::Unknown,
    };
    let (checks_state, checks, checks_total) = if refused.checks {
        (Known::Unknown, Known::Unknown, 0)
    } else {
        let (checks, total) = check_lines(node);
        (ci_rollup(node), checks, total)
    };
    PullRequestDetail {
        key: key.clone(),
        title: text("/title"),
        state,
        head_ref: text("/headRefName"),
        base_ref: text("/baseRefName"),
        body: text("/body"),
        closing_issues,
        reviews,
        checks_state,
        checks,
        checks_total,
        updated_at: text_at(node, "/updatedAt")
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map_or(now, |t| t.with_timezone(&Utc)),
        fetched_at: now,
    }
}

/// One issue a pull request closes: `#38` in its own repository, `owner/repo#38` in another.
fn closing_issue(issue: &Value, key: &QueueItemKey) -> Option<IssueLink> {
    let number = issue.get("number").and_then(Value::as_u64)?;
    let repo = text_at(issue, "/repository/nameWithOwner").unwrap_or_default();
    let display_key = if repo.is_empty() || repo.eq_ignore_ascii_case(&key.repo_path) {
        format!("#{number}")
    } else {
        format!("{repo}#{number}")
    };
    Some(IssueLink {
        display_key,
        url: text_at(issue, "/url").unwrap_or_default().to_string(),
        title: text_at(issue, "/title").unwrap_or_default().to_string(),
        state: text_at(issue, "/state")
            .map(|state| issue_states::github_issue_state(state, text_at(issue, "/stateReason"))),
    })
}

/// The checks of the head commit and how many there are: `Unknown` when GitHub did not say,
/// none when the commit has no rollup.
fn check_lines(node: &Value) -> (Known<Vec<CheckLine>>, u32) {
    let Some(commit) = node.pointer("/commits/nodes/0/commit") else {
        return (Known::Unknown, 0);
    };
    let Some(rollup) = commit.get("statusCheckRollup") else {
        return (Known::Unknown, 0);
    };
    if rollup.is_null() {
        return (Known::Known(Vec::new()), 0);
    }
    let Some(contexts) = rollup.get("contexts").filter(|c| !c.is_null()) else {
        return (Known::Unknown, 0);
    };
    let Some(nodes) = contexts.get("nodes").and_then(Value::as_array) else {
        return (Known::Unknown, 0);
    };
    let lines: Vec<CheckLine> = nodes
        .iter()
        .filter_map(check_line)
        .take(MAX_DETAIL_CHECKS)
        .collect();
    let total = count_at(contexts, "totalCount")
        .unwrap_or(0)
        .max(u32::try_from(lines.len()).unwrap_or(u32::MAX));
    (Known::Known(lines), total)
}

fn check_line(check: &Value) -> Option<CheckLine> {
    let (name, outcome) = match text_at(check, "/__typename")? {
        "CheckRun" => {
            let outcome = match (text_at(check, "/status"), text_at(check, "/conclusion")) {
                (Some("COMPLETED"), Some("SUCCESS")) => CheckOutcome::Passed,
                (
                    Some("COMPLETED"),
                    Some(
                        "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
                        | "CANCELLED",
                    ),
                ) => CheckOutcome::Failed,
                (Some("COMPLETED"), _) => CheckOutcome::Neutral,
                _ => CheckOutcome::Pending,
            };
            (text_at(check, "/name")?, outcome)
        }
        "StatusContext" => {
            let outcome = match text_at(check, "/state") {
                Some("SUCCESS") => CheckOutcome::Passed,
                Some("FAILURE" | "ERROR") => CheckOutcome::Failed,
                _ => CheckOutcome::Pending,
            };
            (text_at(check, "/context")?, outcome)
        }
        _ => return None,
    };
    Some(CheckLine {
        name: name.to_string(),
        outcome,
    })
}

/// The hosts the queue asks, in order and without duplicates: `github.com` (unless
/// `[github].host` names another host and `gh auth status --json hosts` answered cleanly
/// without listing `github.com`), `[github].host`, then the hosts `gh auth status --json hosts`
/// lists. A missing, failing or slow `gh` adds none and keeps `github.com`. Blocking: it runs
/// `gh`.
pub fn queue_hosts(cfg: &GitHubConfig) -> Vec<String> {
    hosts_in_order(cfg, gh_auth_hosts(OsStr::new("gh"), GH_STATUS_LIMIT))
}

/// One provider per host of [`queue_hosts`], or why that host has none. While GitHub is read
/// through an MCP server, one refusal for the configured host and nothing else: `gh` is not
/// run. Blocking (it runs `gh`): call it from a background thread only.
pub fn queue_providers(config: &AppConfig) -> Vec<(String, Result<Box<dyn ReviewQueueProvider>>)> {
    queue_providers_with(config, OsStr::new("gh"), GH_STATUS_LIMIT)
}

fn queue_providers_with(
    config: &AppConfig,
    gh: &OsStr,
    limit: Duration,
) -> Vec<(String, Result<Box<dyn ReviewQueueProvider>>)> {
    if config.github.backend == GitHubBackend::Mcp {
        let host = home_host(&config.github);
        let refused = refusal(
            &host,
            ProviderErrorKind::Unsupported,
            MCP_BACKEND.to_string(),
        );
        return vec![(host, Err(refused))];
    }
    let listed = gh_auth_hosts(gh, limit);
    let gh_hosts = listed.clone().unwrap_or_default();
    hosts_in_order(&config.github, listed)
        .into_iter()
        .map(|host| {
            let provider = GitHubQueueProvider::from_config_with(
                &host,
                &config.github,
                || gh_hosts.clone(),
                queue_token,
            )
            .map(|provider| Box::new(provider) as Box<dyn ReviewQueueProvider>);
            (host, provider)
        })
        .collect()
}

/// The host the configuration's own login belongs to: `[github] host`, or `github.com`.
pub(crate) fn home_host(cfg: &GitHubConfig) -> String {
    cfg.host
        .as_deref()
        .map(normalize_host)
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "github.com".to_string())
}

/// The login the queue sends to `host`, and to no other host. The configured host
/// ([`home_host`]) gets what every GitHub request uses ([`resolve_github_token`]: `token_env`,
/// then `gh`, then `GITHUB_TOKEN` / `GH_TOKEN`); any other host only the login `gh` keeps for
/// it ([`gh_stored_token`]), so a token meant for one host is never sent to another.
pub(crate) fn queue_token(host: &str, cfg: &GitHubConfig) -> Option<String> {
    queue_token_with(host, cfg, resolve_github_token, |host| {
        gh_stored_token(OsStr::new("gh"), host, GH_STATUS_LIMIT)
    })
}

/// The variables `gh auth token` answers with before any login it keeps: `GH_TOKEN` and
/// `GITHUB_TOKEN` for GitHub.com, `GH_ENTERPRISE_TOKEN` and `GITHUB_ENTERPRISE_TOKEN` for any
/// other host.
const GH_TOKEN_VARIABLES: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// The login `program` keeps for `host`, and only that: the token variables of the
/// environment are taken out of its environment ([`gh_stored_token_command`]), because `gh`
/// would answer with them for whichever host it is asked about. Nothing when it fails, says
/// nothing or takes longer than `limit`.
fn gh_stored_token(program: &OsStr, host: &str, limit: Duration) -> Option<String> {
    let (status, stdout) = output_within(&mut gh_stored_token_command(program, host), limit)?;
    let token = String::from_utf8_lossy(&stdout).trim().to_string();
    (status.success() && !token.is_empty()).then_some(token)
}

fn gh_stored_token_command(program: &OsStr, host: &str) -> Command {
    let mut command = Command::new(program);
    command
        .args(["auth", "token", "--hostname", host])
        .env("GH_PROMPT_DISABLED", "1");
    for variable in GH_TOKEN_VARIABLES {
        command.env_remove(variable);
    }
    command
}

fn queue_token_with(
    host: &str,
    cfg: &GitHubConfig,
    configured: impl FnOnce(&str, &GitHubConfig) -> Option<String>,
    gh_only: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    if normalize_host(host) == home_host(cfg) {
        configured(host, cfg)
    } else {
        gh_only(host)
    }
}

fn hosts_in_order(cfg: &GitHubConfig, listed: Option<Vec<String>>) -> Vec<String> {
    let configured = cfg
        .host
        .as_deref()
        .map(normalize_host)
        .filter(|host| !host.is_empty());
    let listed = listed.map(|hosts| {
        hosts
            .into_iter()
            .map(|host| normalize_host(&host))
            .filter(|host| !host.is_empty())
            .collect::<Vec<_>>()
    });
    // Skip `github.com` only when another host is configured AND `gh` answered cleanly without
    // listing `github.com`. When `gh` cannot be run, times out, or fails to parse (`None`),
    // keep `github.com` so a slow `gh auth status` never drops `github.com` from
    // `QueueEvent::Hosts` and wipes its rows.
    let include_github_com = match (&configured, &listed) {
        (Some(_), Some(hosts)) => hosts.iter().any(|host| host == "github.com"),
        _ => true,
    };
    let mut hosts: Vec<String> = Vec::new();
    for host in include_github_com
        .then(|| "github.com".to_string())
        .into_iter()
        .chain(configured)
        .chain(listed.into_iter().flatten())
    {
        if !host.is_empty() && !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

/// The hosts `program auth status --json hosts` lists, or `None` when it cannot be run, takes
/// longer than `limit`, or outputs something that cannot be parsed as `{"hosts": {...}}`. A
/// login that no longer works is listed with `"state": "error"` and still names its host; its
/// answer is read whatever the exit status.
fn gh_auth_hosts(program: &OsStr, limit: Duration) -> Option<Vec<String>> {
    let mut command = Command::new(program);
    command
        .args(["auth", "status", "--json", "hosts"])
        .env("GH_PROMPT_DISABLED", "1");
    output_within(&mut command, limit)
        .and_then(|(_, stdout)| parse_gh_auth_hosts(&String::from_utf8_lossy(&stdout)))
}

/// How `command` ended and what it wrote to its standard output, when it ends within `limit`.
/// One that takes longer is killed and reaped, and gives nothing.
pub(crate) fn output_within(
    command: &mut Command,
    limit: Duration,
) -> Option<(ExitStatus, Vec<u8>)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    // Read on a thread of its own, so a full pipe never keeps the program from ending.
    let (sender, received) = mpsc::channel();
    thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        let _ = sender.send(out);
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // A program that ended has closed its end; anything it left running may not have.
    let stdout = received.recv_timeout(Duration::from_secs(1)).ok()?;
    Some((status, stdout))
}

/// The host names of `gh auth status --json hosts` (`{"hosts": {"github.com": [...]}}`), or
/// `None` when the output is not JSON with a `"hosts"` object. A name that could not be a host
/// is left out, because it becomes part of a URL.
fn parse_gh_auth_hosts(text: &str) -> Option<Vec<String>> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    let hosts = value.get("hosts")?.as_object()?;
    Some(
        hosts
            .keys()
            .map(|host| normalize_host(host))
            .filter(|host| {
                !host.is_empty()
                    && host
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
            })
            .collect(),
    )
}

pub(crate) fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// A failure of the queue for `host` before there is a client to report it.
fn refusal(host: &str, kind: ProviderErrorKind, message: String) -> CoreError {
    CoreError::ProviderRequest(ProviderError {
        provider: "github".to_string(),
        host: Some(host.to_string()),
        kind,
        retry_at: None,
        message,
    })
}

/// What a host other than the configured one says when `gh` keeps no login for it.
fn no_login_for(host: &str) -> String {
    format!(
        "GitHub authentication required for {host}: run `gh auth login --hostname {host}` to sign \
         in to it."
    )
}

fn not_a_github_host(host: &str) -> CoreError {
    refusal(
        host,
        ProviderErrorKind::Unsupported,
        format!(
            "{host} is not a GitHub host, so the Review Queue does not ask it for pull requests \
             or send it a GitHub login."
        ),
    )
}

/// The search string GitHub is sent for `search`.
pub fn search_string(search: &QueueSearch) -> String {
    match search {
        QueueSearch::ReviewRequested => format!("{BASE_SEARCH} review-requested:@me"),
        QueueSearch::Reviewed => format!("{BASE_SEARCH} reviewed-by:@me -author:@me"),
        QueueSearch::Custom(HostSearch { terms }) => {
            let mut text = BASE_SEARCH.to_string();
            for term in terms {
                text.push(' ');
                text.push_str(&term_text(term));
            }
            text
        }
    }
}

/// One host term as GitHub's qualifier of the same name.
fn term_text(term: &HostTerm) -> String {
    let (qualifier, value) = match &term.kind {
        HostTermKind::Repo(path) => ("repo", quoted(path)),
        HostTermKind::Org(owner) => ("org", quoted(owner)),
        HostTermKind::Author(who) => ("author", user_value(who)),
        HostTermKind::Assignee(who) => ("assignee", user_value(who)),
        HostTermKind::Label(name) => ("label", quoted(name)),
        HostTermKind::Base(branch) => ("base", quoted(branch)),
        HostTermKind::Draft(draft) => ("draft", draft.to_string()),
        HostTermKind::ReviewRequestedMe => ("review-requested", "@me".to_string()),
        HostTermKind::UserReviewRequestedMe => ("user-review-requested", "@me".to_string()),
        HostTermKind::TeamReviewRequested(team) => ("team-review-requested", quoted(team)),
        HostTermKind::ReviewedByMe => ("reviewed-by", "@me".to_string()),
    };
    let sign = if term.negated { "-" } else { "" };
    format!("{sign}{qualifier}:{value}")
}

fn user_value(who: &UserRef) -> String {
    match who {
        UserRef::Me => "@me".to_string(),
        UserRef::Login(login) => quoted(login),
        UserRef::App(name) => quoted(&format!("app/{name}")),
    }
}

/// `value` as one search value: written as it is when it holds only characters a value is
/// made of, else in quotes with `"` and `\` escaped, so that it can never end early and add a
/// qualifier of its own.
fn quoted(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '@'));
    if plain {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// How the viewer is on the rows a search returns, as far as the search says.
fn involvement_of(search: &QueueSearch) -> Involvement {
    match search {
        QueueSearch::ReviewRequested => Involvement {
            review_requested: true,
            reviewed: false,
        },
        QueueSearch::Reviewed => Involvement {
            review_requested: false,
            reviewed: true,
        },
        QueueSearch::Custom(HostSearch { terms }) => {
            let has = |wanted: fn(&HostTermKind) -> bool| {
                terms.iter().any(|term| !term.negated && wanted(&term.kind))
            };
            Involvement {
                review_requested: has(|kind| {
                    matches!(
                        kind,
                        HostTermKind::ReviewRequestedMe | HostTermKind::UserReviewRequestedMe
                    )
                }),
                reviewed: has(|kind| matches!(kind, HostTermKind::ReviewedByMe)),
            }
        }
    }
}

fn budget_of(answer: &Value) -> Option<Budget> {
    let rate = answer.pointer("/data/rateLimit")?;
    Some(Budget {
        remaining: rate.get("remaining")?.as_i64()?,
        reset_at: rate.get("resetAt").and_then(Value::as_str).and_then(time),
    })
}

fn time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn text_at<'a>(node: &'a Value, pointer: &str) -> Option<&'a str> {
    node.pointer(pointer).and_then(Value::as_str)
}

fn count_at(node: &Value, key: &str) -> Option<u32> {
    node.get(key)
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// A search row as a [`QueueItem`], or `None` for a row that is not a pull request or lacks
/// what names it.
fn queue_item(node: &Value, host: &str, involvement: Involvement) -> Option<QueueItem> {
    let node_id = text_at(node, "/id").filter(|id| !id.is_empty())?;
    let number = node.get("number").and_then(Value::as_u64)?;
    let repo_path = text_at(node, "/repository/nameWithOwner").filter(|path| path.contains('/'))?;
    let created_at = text_at(node, "/createdAt").and_then(time)?;
    let updated_at = text_at(node, "/updatedAt").and_then(time)?;

    let author = QueueAuthor {
        // GitHub reports the author of a deleted account as `null`; it shows it as "ghost".
        login: text_at(node, "/author/login")
            .unwrap_or("ghost")
            .to_string(),
        is_bot: text_at(node, "/author/__typename") == Some("Bot"),
    };
    let size = match (
        count_at(node, "additions"),
        count_at(node, "deletions"),
        count_at(node, "changedFiles"),
    ) {
        (Some(additions), Some(deletions), Some(changed_files)) => Some(DiffSize {
            additions,
            deletions,
            changed_files,
        }),
        _ => None,
    };
    let review_decision = match text_at(node, "/reviewDecision") {
        Some("APPROVED") => Some(ReviewDecision::Approved),
        Some("CHANGES_REQUESTED") => Some(ReviewDecision::ChangesRequested),
        Some("REVIEW_REQUIRED") => Some(ReviewDecision::ReviewRequired),
        _ => None,
    };
    let names = |pointer: &str, key: &str| -> Vec<String> {
        node.pointer(pointer)
            .and_then(Value::as_array)
            .map(|nodes| {
                nodes
                    .iter()
                    .filter_map(|entry| entry.get(key).and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let requested = node
        .pointer("/reviewRequests/nodes")
        .and_then(Value::as_array)
        .map(|nodes| nodes.iter().filter_map(requested_reviewer).collect())
        .unwrap_or_default();
    let my_review = node.get("viewerLatestReview").and_then(|review| {
        Some(MyReview {
            // A pending review is the viewer's draft, not a review GitHub shows anyone.
            state: ReviewState::from_github(text_at(review, "/state")?)?,
            submitted_at: text_at(review, "/submittedAt").and_then(time)?,
            commit_oid: text_at(review, "/commit/oid").map(str::to_string),
        })
    });

    Some(QueueItem {
        key: QueueItemKey {
            host: host.to_string(),
            repo_path: repo_path.to_string(),
            number,
        },
        node_id: node_id.to_string(),
        url: text_at(node, "/url").unwrap_or_default().to_string(),
        title: text_at(node, "/title").unwrap_or_default().to_string(),
        author,
        is_draft: node.get("isDraft").and_then(Value::as_bool) == Some(true),
        created_at,
        updated_at,
        base_ref: text_at(node, "/baseRefName")
            .unwrap_or_default()
            .to_string(),
        head_oid: text_at(node, "/headRefOid").unwrap_or_default().to_string(),
        labels: names("/labels/nodes", "name"),
        assignees: names("/assignees/nodes", "login"),
        size,
        review_decision,
        requested,
        involvement,
        my_review,
        threads: Known::Unknown,
        ci: Known::Unknown,
    })
}

/// A review request as a [`RequestedReviewer`]. GitHub answers `null` for a team the login
/// may not see; such a request, and one of a bot or a mannequin, names no one the queue can
/// match and is left out.
fn requested_reviewer(request: &Value) -> Option<RequestedReviewer> {
    let reviewer = request.get("requestedReviewer")?;
    let who = match text_at(reviewer, "/__typename")? {
        "User" => Reviewer::User(text_at(reviewer, "/login")?.to_string()),
        "Team" => Reviewer::Team(format!(
            "{}/{}",
            text_at(reviewer, "/organization/login")?,
            text_at(reviewer, "/slug")?
        )),
        _ => return None,
    };
    Some(RequestedReviewer {
        who,
        code_owner: request.get("asCodeOwner").and_then(Value::as_bool) == Some(true),
    })
}

/// Which facts of one pull request an enrichment answer's `errors` reach. GitHub answers a
/// field it refused (a token without access to checks, for one) with `null` and an error whose
/// `path` leads to it, and a `null` must then not read as "nothing there".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Refused {
    threads: bool,
    ci: bool,
}

impl Refused {
    /// What `errors` reach of the node at `index` of `nodes`. An error without a path could be
    /// about any field of any node, so it reaches all of them.
    fn of(errors: &[Value], index: usize) -> Self {
        let mut refused = Self::default();
        for error in errors {
            let Some(path) = error.get("path").and_then(Value::as_array) else {
                return Self {
                    threads: true,
                    ci: true,
                };
            };
            let on_node = path.first().and_then(Value::as_str) == Some("nodes")
                && path.get(1).and_then(Value::as_u64) == Some(index as u64);
            if !on_node {
                continue;
            }
            match path.get(2).and_then(Value::as_str) {
                Some("reviewThreads") => refused.threads = true,
                Some("commits") => refused.ci = true,
                Some(_) => {}
                None => {
                    refused.threads = true;
                    refused.ci = true;
                }
            }
        }
        refused
    }
}

/// The thread count and CI of one pull request of an enrichment answer; a fact GitHub refused
/// stays unknown.
fn enrichment(node: &Value, refused: Refused) -> QueueEnrichment {
    QueueEnrichment {
        threads: if refused.threads {
            Known::Unknown
        } else {
            thread_count(node)
        },
        ci: if refused.ci {
            Known::Unknown
        } else {
            ci_rollup(node)
        },
    }
}

/// Unknown when GitHub has more threads than one page holds: the unresolved ones among the
/// rest are not counted.
fn thread_count(node: &Value) -> Known<ThreadCount> {
    let Some(threads) = node.get("reviewThreads") else {
        return Known::Unknown;
    };
    if threads
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        != Some(false)
    {
        return Known::Unknown;
    }
    let (Some(total), Some(nodes)) = (
        count_at(threads, "totalCount"),
        threads.get("nodes").and_then(Value::as_array),
    ) else {
        return Known::Unknown;
    };
    let unresolved = nodes
        .iter()
        .filter(|thread| thread.get("isResolved").and_then(Value::as_bool) == Some(false))
        .count();
    Known::Known(ThreadCount {
        unresolved: u32::try_from(unresolved).unwrap_or(u32::MAX),
        total,
    })
}

fn ci_rollup(node: &Value) -> Known<CiRollup> {
    let Some(commit) = node.pointer("/commits/nodes/0/commit") else {
        return Known::Unknown;
    };
    let Some(rollup) = commit.get("statusCheckRollup") else {
        return Known::Unknown;
    };
    if rollup.is_null() {
        return Known::Known(CiRollup::None);
    }
    match text_at(rollup, "/state") {
        Some("SUCCESS") => Known::Known(CiRollup::Passing),
        Some("FAILURE" | "ERROR") => Known::Known(CiRollup::Failing),
        Some("PENDING" | "EXPECTED") => Known::Known(CiRollup::Pending),
        _ => Known::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::thread;

    use chrono::TimeZone;

    use super::*;
    use crate::issues::StateCategory;

    const PAGE_1: &str =
        include_str!("../../tests/fixtures/github/graphql_queue_search_page_1.json");
    const PAGE_2: &str =
        include_str!("../../tests/fixtures/github/graphql_queue_search_page_2.json");
    const ENRICH: &str =
        include_str!("../../tests/fixtures/github/graphql_queue_enrich_batch.json");

    /// One request the mock server saw.
    #[derive(Clone, Debug)]
    struct Seen {
        authorization: Option<String>,
        body: Value,
    }

    type Answer = (u16, Vec<(String, String)>, String);

    /// A GraphQL endpoint on a local port: `respond` maps each request's JSON body to an
    /// answer. The listener stays bound for the test process, so no other test takes the port.
    fn serve(
        respond: impl Fn(&Value) -> Answer + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/graphql", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                let Some(request) = read_request(&stream) else {
                    continue;
                };
                let (status, headers, body) = respond(&request.body);
                log.lock().unwrap().push(request);
                write_answer(stream, status, &headers, &body);
            }
        });
        (url, seen)
    }

    /// Reads a whole request: its head, then as many bytes of body as it says it has.
    fn read_request(stream: &TcpStream) -> Option<Seen> {
        let mut reader = BufReader::new(stream);
        let mut length = 0;
        let mut authorization = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().ok()?;
                } else if name.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value.trim().to_string());
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).ok()?;
        Some(Seen {
            authorization,
            body: serde_json::from_slice(&body).unwrap_or(Value::Null),
        })
    }

    fn write_answer(mut stream: TcpStream, status: u16, headers: &[(String, String)], body: &str) {
        let mut head = format!("HTTP/1.1 {status} Answer\r\nContent-Type: application/json\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
    }

    fn ok(body: impl Into<String>) -> Answer {
        (200, Vec::new(), body.into())
    }

    fn provider(url: &str) -> GitHubQueueProvider {
        GitHubQueueProvider::with_endpoints(
            "github.com",
            url.to_string(),
            Some("test-token".into()),
        )
        .unwrap()
    }

    fn provider_error(error: CoreError) -> ProviderError {
        match error {
            CoreError::ProviderRequest(error) => error,
            other => panic!("expected a provider error, got {other:?}"),
        }
    }

    fn requests(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<Seen> {
        seen.lock().unwrap().clone()
    }

    /// The recorded pages by cursor: the first without one, the second after it.
    fn recorded_pages(variables: &Value) -> Answer {
        match variables.get("after").and_then(Value::as_str) {
            None => ok(PAGE_1),
            Some("Y3Vyc29yOjI=") => ok(PAGE_2),
            Some(other) => panic!("unexpected cursor {other}"),
        }
    }

    fn term(negated: bool, kind: HostTermKind) -> HostTerm {
        HostTerm { negated, kind }
    }

    #[test]
    fn each_search_sends_exactly_its_search_string() {
        let custom = QueueSearch::Custom(HostSearch {
            terms: vec![
                term(false, HostTermKind::Repo("acme/app".into())),
                term(false, HostTermKind::Org("acme".into())),
                term(false, HostTermKind::Author(UserRef::Me)),
                term(
                    true,
                    HostTermKind::Author(UserRef::App("dependabot".into())),
                ),
                term(
                    false,
                    HostTermKind::Assignee(UserRef::Login("maintainer".into())),
                ),
                term(false, HostTermKind::Label("needs review".into())),
                term(true, HostTermKind::Label("wip".into())),
                term(false, HostTermKind::Base("main".into())),
                term(false, HostTermKind::Draft(false)),
                term(true, HostTermKind::Draft(true)),
                term(false, HostTermKind::ReviewRequestedMe),
                term(false, HostTermKind::UserReviewRequestedMe),
                term(
                    false,
                    HostTermKind::TeamReviewRequested("acme/platform".into()),
                ),
                term(true, HostTermKind::ReviewedByMe),
            ],
        });
        let cases = [
            (
                QueueSearch::ReviewRequested,
                "is:pr is:open archived:false review-requested:@me",
            ),
            (
                QueueSearch::Reviewed,
                "is:pr is:open archived:false reviewed-by:@me -author:@me",
            ),
            (
                custom,
                "is:pr is:open archived:false repo:acme/app org:acme author:@me \
                 -author:app/dependabot assignee:maintainer label:\"needs review\" -label:wip \
                 base:main draft:false -draft:true review-requested:@me \
                 user-review-requested:@me team-review-requested:acme/platform -reviewed-by:@me",
            ),
        ];
        for (search, expected) in cases {
            let (url, seen) = serve(|_| {
                ok(r#"{"data":{"search":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}"#)
            });
            let listing = provider(&url).list(&search, 50).unwrap();
            assert!(listing.items.is_empty());
            let sent = requests(&seen);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].body["variables"]["q"], json!(expected));
            assert_eq!(search_string(&search), expected);
        }
    }

    #[test]
    fn a_value_with_a_quote_or_a_space_is_sent_as_one_quoted_value() {
        let search = QueueSearch::Custom(HostSearch {
            terms: vec![
                term(false, HostTermKind::Label("needs \"design\" review".into())),
                term(
                    false,
                    HostTermKind::Author(UserRef::Login("x repo:secret/repo".into())),
                ),
                term(false, HostTermKind::Base("a\\b".into())),
                term(false, HostTermKind::Repo("acme/app\nlabel:x".into())),
            ],
        });
        let (url, seen) =
            serve(|_| ok(r#"{"data":{"search":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}"#));
        provider(&url).list(&search, 10).unwrap();
        assert_eq!(
            requests(&seen)[0].body["variables"]["q"],
            json!(
                "is:pr is:open archived:false label:\"needs \\\"design\\\" review\" \
                 author:\"x repo:secret/repo\" base:\"a\\\\b\" repo:\"acme/app label:x\""
            )
        );
    }

    #[test]
    fn recorded_rows_map_to_queue_items() {
        let (url, seen) = serve(|body| recorded_pages(&body["variables"]));
        let listing = provider(&url)
            .list(&QueueSearch::ReviewRequested, 4)
            .unwrap();
        let numbers: Vec<u64> = listing.items.iter().map(|item| item.key.number).collect();
        assert_eq!(numbers, vec![412, 411, 398, 397]);
        assert_eq!(requests(&seen).len(), 2);

        let bot = &listing.items[0];
        assert_eq!(bot.key.host, "github.com");
        assert_eq!(bot.key.repo_path, "acme/app");
        assert_eq!(bot.node_id, "PR_kwDOAcmeApp412");
        assert_eq!(bot.url, "https://github.com/acme/app/pull/412");
        assert_eq!(bot.author.login, "dependabot");
        assert!(bot.author.is_bot);
        assert!(!bot.is_draft);
        assert_eq!(bot.base_ref, "main");
        assert_eq!(bot.labels, vec!["dependencies", "go"]);
        assert_eq!(
            bot.size,
            Some(DiffSize {
                additions: 6,
                deletions: 6,
                changed_files: 2
            })
        );
        assert_eq!(bot.review_decision, Some(ReviewDecision::ReviewRequired));
        // A team the login may not see comes back as `null` and is left out.
        assert_eq!(
            bot.requested,
            vec![RequestedReviewer {
                who: Reviewer::User("contributor".into()),
                code_owner: false,
            }]
        );
        assert_eq!(
            bot.involvement,
            Involvement {
                review_requested: true,
                reviewed: false
            }
        );
        assert_eq!(bot.my_review, None);
        assert_eq!(bot.threads, Known::Unknown);
        assert_eq!(bot.ci, Known::Unknown);

        let team = &listing.items[1];
        assert!(!team.author.is_bot);
        assert_eq!(team.author.login, "contributor");
        assert_eq!(
            team.requested[0],
            RequestedReviewer {
                who: Reviewer::Team("acme/platform".into()),
                code_owner: true,
            }
        );

        let reviewed = &listing.items[2];
        let review = reviewed.my_review.as_ref().unwrap();
        assert_eq!(review.state, ReviewState::Commented);
        assert_eq!(
            review.commit_oid.as_deref(),
            Some("9f8e7d6c5b4a39281706f5e4d3c2b1a098f7e6d5")
        );
        assert_eq!(
            listing.items[3].assignees,
            vec!["contributor", "maintainer"]
        );
    }

    #[test]
    fn list_pages_to_the_cap_and_reports_truncated() {
        // Cap 4: both recorded pages, and the second says there are more.
        let (url, seen) = serve(|body| recorded_pages(&body["variables"]));
        let listing = provider(&url).list(&QueueSearch::Reviewed, 4).unwrap();
        assert_eq!(listing.items.len(), 4);
        assert!(listing.truncated);
        let sent = requests(&seen);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].body["variables"]["first"], json!(4));
        assert!(sent[0].body["variables"].get("after").is_none());
        assert_eq!(sent[1].body["variables"]["first"], json!(2));
        assert_eq!(sent[1].body["variables"]["after"], json!("Y3Vyc29yOjI="));
        assert!(listing.items.iter().all(|item| item.involvement.reviewed));

        // Cap 3: the second page brings more than is left, which is cut.
        let (url, _) = serve(|body| recorded_pages(&body["variables"]));
        let listing = provider(&url).list(&QueueSearch::Reviewed, 3).unwrap();
        assert_eq!(listing.items.len(), 3);
        assert!(listing.truncated);

        // The last page: everything, and nothing cut.
        let (url, seen) = serve(|body| {
            let mut answer = recorded_pages(&body["variables"]);
            if body["variables"].get("after").is_some() {
                let mut page: Value = serde_json::from_str(&answer.2).unwrap();
                page["data"]["search"]["pageInfo"] =
                    json!({ "hasNextPage": false, "endCursor": null });
                answer.2 = page.to_string();
            }
            answer
        });
        let listing = provider(&url)
            .list(&QueueSearch::ReviewRequested, 200)
            .unwrap();
        assert_eq!(listing.items.len(), 4);
        assert!(!listing.truncated);
        // At most 25 rows a page, however large the cap.
        assert_eq!(
            requests(&seen)[0].body["variables"]["first"],
            json!(QUEUE_PAGE)
        );
    }

    #[test]
    fn a_403_with_no_requests_left_during_list_is_a_rate_limit() {
        let reset = Utc::now().timestamp() + 600;
        let (url, _) = serve(move |_| {
            (
                403,
                vec![
                    ("X-RateLimit-Remaining".into(), "0".into()),
                    ("X-RateLimit-Reset".into(), reset.to_string()),
                ],
                r#"{"message":"API rate limit exceeded"}"#.into(),
            )
        });
        let error = provider_error(
            provider(&url)
                .list(&QueueSearch::ReviewRequested, 50)
                .unwrap_err(),
        );
        assert_eq!(error.kind, ProviderErrorKind::RateLimited);
        assert_eq!(error.retry_at, DateTime::from_timestamp(reset, 0));
        assert_eq!(error.host.as_deref(), Some("github.com"));
        assert!(!error.message.contains("test-token"));
    }

    #[test]
    fn a_rate_limit_without_a_time_of_its_own_names_no_time() {
        let reset = (Utc::now() + chrono::Duration::minutes(20))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let first = PAGE_1.replace("2026-12-09T07:27:59Z", &reset);
        let (url, seen) = serve(move |body| match body["variables"].get("after") {
            None => ok(first.clone()),
            Some(_) => ok(
                r#"{"data":null,"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#,
            ),
        });
        let error = provider_error(
            provider(&url)
                .list(&QueueSearch::ReviewRequested, 50)
                .unwrap_err(),
        );
        assert_eq!(error.kind, ProviderErrorKind::RateLimited);
        // The budget the first page named still had requests left: its reset says nothing
        // about when this refusal ends.
        assert_eq!(error.retry_at, None);
        assert_eq!(requests(&seen).len(), 2);
    }

    #[test]
    fn a_spent_budget_stops_before_the_next_request() {
        let reset = (Utc::now() + chrono::Duration::minutes(20))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut first: Value = serde_json::from_str(PAGE_1).unwrap();
        first["data"]["rateLimit"] = json!({ "remaining": 0, "resetAt": reset });
        let first = first.to_string();
        let (url, seen) = serve(move |_| ok(first.clone()));
        let error = provider_error(
            provider(&url)
                .list(&QueueSearch::ReviewRequested, 50)
                .unwrap_err(),
        );
        assert_eq!(error.kind, ProviderErrorKind::RateLimited);
        assert_eq!(error.retry_at, Some(time(&reset).unwrap()));
        assert_eq!(requests(&seen).len(), 1);
    }

    #[test]
    fn errors_without_data_are_a_typed_failure_and_errors_beside_data_are_not() {
        let (url, _) = serve(|_| {
            ok(
                r#"{"data":null,"errors":[{"type":"FORBIDDEN","message":"Resource not accessible by integration."}]}"#,
            )
        });
        let error = provider_error(
            provider(&url)
                .list(&QueueSearch::ReviewRequested, 50)
                .unwrap_err(),
        );
        assert_eq!(error.kind, ProviderErrorKind::Forbidden);
        assert_eq!(
            error.message,
            "GitHub refused the Review Queue's request: Resource not accessible by integration."
        );

        // A row the login may not see is `null` among the others, with an error beside it.
        let (url, _) = serve(|_| {
            let mut page: Value = serde_json::from_str(PAGE_2).unwrap();
            page["data"]["search"]["pageInfo"]["hasNextPage"] = json!(false);
            page["data"]["search"]["nodes"][1] = Value::Null;
            page["errors"] = json!([{ "type": "FORBIDDEN", "message": "SAML enforcement" }]);
            ok(page.to_string())
        });
        let listing = provider(&url)
            .list(&QueueSearch::ReviewRequested, 50)
            .unwrap();
        assert_eq!(listing.items.len(), 1);
        assert_eq!(listing.items[0].key.number, 398);
    }

    /// An enrichment answer for `ids`, each with the rollup state its id names after `:`
    /// (`none` for no rollup) and `paged` ids with more threads than one page.
    fn enrichment_answer(ids: &[Value]) -> Answer {
        let nodes: Vec<Value> = ids
            .iter()
            .map(|id| {
                let id = id.as_str().unwrap();
                let state = id.split(':').nth(1).unwrap_or("SUCCESS");
                let rollup = if state == "none" {
                    Value::Null
                } else {
                    json!({ "state": state })
                };
                json!({
                    "id": id,
                    "reviewThreads": {
                        "totalCount": if id.starts_with("paged") { 140 } else { 3 },
                        "pageInfo": { "hasNextPage": id.starts_with("paged") },
                        "nodes": [{ "isResolved": true }, { "isResolved": false }, { "isResolved": false }],
                    },
                    "commits": { "nodes": [{ "commit": { "statusCheckRollup": rollup } }] },
                })
            })
            .collect();
        ok(json!({ "data": { "rateLimit": { "remaining": 4000, "resetAt": "2026-12-09T08:00:00Z" }, "nodes": nodes } }).to_string())
    }

    #[test]
    fn enrich_maps_each_rollup_and_leaves_paged_threads_unknown() {
        let (url, _) =
            serve(|body| enrichment_answer(body["variables"]["ids"].as_array().unwrap()));
        let ids: Vec<String> = [
            "a:SUCCESS",
            "b:FAILURE",
            "c:ERROR",
            "d:PENDING",
            "e:EXPECTED",
            "f:none",
            "g:SOMETHING_NEW",
            "paged:SUCCESS",
        ]
        .iter()
        .map(|id| id.to_string())
        .collect();
        let enriched = provider(&url).enrich(&ids).unwrap();
        let by_id = |id: &str| {
            enriched
                .iter()
                .find(|(found, _)| found == id)
                .map(|(_, enrichment)| enrichment.clone())
                .unwrap()
        };
        assert_eq!(by_id("a:SUCCESS").ci, Known::Known(CiRollup::Passing));
        assert_eq!(by_id("b:FAILURE").ci, Known::Known(CiRollup::Failing));
        assert_eq!(by_id("c:ERROR").ci, Known::Known(CiRollup::Failing));
        assert_eq!(by_id("d:PENDING").ci, Known::Known(CiRollup::Pending));
        assert_eq!(by_id("e:EXPECTED").ci, Known::Known(CiRollup::Pending));
        assert_eq!(by_id("f:none").ci, Known::Known(CiRollup::None));
        assert_eq!(by_id("g:SOMETHING_NEW").ci, Known::Unknown);
        assert_eq!(
            by_id("a:SUCCESS").threads,
            Known::Known(ThreadCount {
                unresolved: 2,
                total: 3
            })
        );
        assert_eq!(by_id("paged:SUCCESS").threads, Known::Unknown);
    }

    const DETAIL_ANSWER: &str = r##"{"data": {
        "rateLimit": {"remaining": 4000, "resetAt": "2026-12-08T11:00:00Z"},
        "node": {
            "id": "PR_kw1", "number": 412, "title": "Fix the login", "state": "OPEN", "isDraft": false, "merged": false,
            "updatedAt": "2026-12-08T09:30:00Z", "body": "Fixes the login. See #38.",
            "headRefName": "feature/PROJ-1234-login", "baseRefName": "main",
            "closingIssuesReferences": {"nodes": [
                {"number": 38, "title": "Login fails", "url": "https://github.com/acme/app/issues/38",
                 "state": "CLOSED", "stateReason": "COMPLETED",
                 "repository": {"nameWithOwner": "Acme/App"}},
                {"number": 9, "title": "Tracking", "url": "https://github.com/acme/platform/issues/9",
                 "state": "OPEN", "stateReason": null,
                 "repository": {"nameWithOwner": "acme/platform"}}
            ]},
            "latestReviews": {"nodes": [
                {"state": "APPROVED", "author": {"login": "maria"}},
                {"state": "CHANGES_REQUESTED", "author": {"login": "jo"}},
                {"state": "PENDING", "author": {"login": "sam"}},
                {"state": "COMMENTED", "author": null}
            ]},
            "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "FAILURE", "contexts": {
                "totalCount": 41,
                "nodes": [
                    {"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS"},
                    {"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "TIMED_OUT"},
                    {"__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SKIPPED"},
                    {"__typename": "CheckRun", "name": "e2e", "status": "IN_PROGRESS", "conclusion": null},
                    {"__typename": "StatusContext", "context": "ci/legacy", "state": "ERROR"},
                    {"__typename": "StatusContext", "context": "deploy", "state": "PENDING"}
                ]
            }}}}]}
        }
    }}"##;

    fn detail_key() -> QueueItemKey {
        QueueItemKey {
            host: "github.com".to_string(),
            repo_path: "acme/app".to_string(),
            number: 412,
        }
    }

    #[test]
    fn detail_reads_state_closing_issues_reviews_and_checks() {
        let (url, seen) = serve(|_| ok(DETAIL_ANSWER));
        let detail = provider(&url).detail(&detail_key(), "PR_kw1").unwrap();
        assert_eq!(requests(&seen)[0].body["variables"]["id"], "PR_kw1");
        assert_eq!(detail.key, detail_key());
        assert_eq!(detail.state.category, StateCategory::Open);
        assert_eq!(detail.title, "Fix the login");
        assert_eq!(detail.head_ref, "feature/PROJ-1234-login");
        assert_eq!(detail.base_ref, "main");
        assert_eq!(detail.body, "Fixes the login. See #38.");
        assert_eq!(
            detail.updated_at,
            Utc.with_ymd_and_hms(2026, 12, 8, 9, 30, 0).unwrap()
        );
        let Known::Known(closing_issues) = &detail.closing_issues else {
            panic!("closing issues are known");
        };
        let closing: Vec<(&str, StateCategory)> = closing_issues
            .iter()
            .map(|issue| {
                (
                    issue.display_key.as_str(),
                    issue.state.as_ref().unwrap().category,
                )
            })
            .collect();
        assert_eq!(
            closing,
            [
                ("#38", StateCategory::Done),
                ("acme/platform#9", StateCategory::Open)
            ]
        );
        let Known::Known(reviews) = &detail.reviews else {
            panic!("reviews are known");
        };
        assert_eq!(
            reviews
                .iter()
                .map(|review| (review.login.as_str(), review.state))
                .collect::<Vec<_>>(),
            [
                ("maria", ReviewState::Approved),
                ("jo", ReviewState::ChangesRequested)
            ]
        );
        let Known::Known(checks) = &detail.checks else {
            panic!("checks are known");
        };
        assert_eq!(
            checks
                .iter()
                .map(|check| (check.name.as_str(), check.outcome))
                .collect::<Vec<_>>(),
            [
                ("build", CheckOutcome::Passed),
                ("test", CheckOutcome::Failed),
                ("lint", CheckOutcome::Neutral),
                ("e2e", CheckOutcome::Pending),
                ("ci/legacy", CheckOutcome::Failed),
                ("deploy", CheckOutcome::Pending),
            ]
        );
        assert_eq!(detail.checks_total, 41);
        assert_eq!(detail.checks_state, Known::Known(CiRollup::Failing));
    }

    #[test]
    fn detail_of_a_merged_pull_request_without_checks() {
        let answer = DETAIL_ANSWER
            .replace(
                r#""state": "OPEN", "isDraft""#,
                r#""state": "MERGED", "isDraft""#,
            )
            .replace(r#""merged": false"#, r#""merged": true"#);
        let start = answer.find(r#""statusCheckRollup": {"#).unwrap();
        let end = answer.find("}}]}").unwrap();
        let answer = format!(
            "{}\"statusCheckRollup\": null{}",
            &answer[..start],
            &answer[end..]
        );
        let (url, _) = serve(move |_| ok(answer.clone()));
        let detail = provider(&url).detail(&detail_key(), "PR_kw1").unwrap();
        assert_eq!(detail.state.category, StateCategory::Done);
        assert_eq!(detail.checks, Known::Known(Vec::new()));
        assert_eq!(detail.checks_total, 0);
        assert_eq!(detail.checks_state, Known::Known(CiRollup::None));
    }

    #[test]
    fn detail_of_a_node_that_is_another_pull_request_is_refused() {
        let answer = DETAIL_ANSWER.replace(r#""number": 412"#, r#""number": 413"#);
        let (url, _) = serve(move |_| ok(answer.clone()));
        let error = provider_error(provider(&url).detail(&detail_key(), "PR_kw1").unwrap_err());
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        assert_eq!(error.message, "GitHub no longer has acme/app #412.");
    }

    #[test]
    fn detail_of_a_deleted_pull_request_says_github_no_longer_has_it() {
        let (url, _) = serve(|_| {
            ok(r#"{"data": {"node": null}, "errors": [{"type": "NOT_FOUND",
                "path": ["node"], "message": "Could not resolve to a node with the global id of 'PR_kw1'"}]}"#)
        });
        let error = provider_error(provider(&url).detail(&detail_key(), "PR_kw1").unwrap_err());
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        assert_eq!(error.message, "GitHub no longer has acme/app #412.");
    }

    #[test]
    fn detail_of_a_node_that_is_no_pull_request_is_refused() {
        let (url, _) = serve(|_| ok(r#"{"data": {"node": {}}}"#));
        let error = provider_error(provider(&url).detail(&detail_key(), "PR_kw1").unwrap_err());
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
    }

    #[test]
    fn detail_keeps_what_github_refused_unknown() {
        let answer = DETAIL_ANSWER.replace(r#""data": {"#, r#""errors": [
            {"type": "FORBIDDEN", "path": ["node", "commits", "nodes", 0, "commit", "statusCheckRollup"],
             "message": "Resource not accessible by personal access token"},
            {"type": "FORBIDDEN", "path": ["node", "closingIssuesReferences"],
             "message": "Resource not accessible by personal access token"}
        ], "data": {"#);
        let (url, _) = serve(move |_| ok(answer.clone()));
        let detail = provider(&url).detail(&detail_key(), "PR_kw1").unwrap();
        assert_eq!(detail.checks, Known::Unknown);
        assert_eq!(detail.checks_state, Known::Unknown);
        assert_eq!(detail.closing_issues, Known::Unknown);
        assert!(matches!(detail.reviews, Known::Known(_)));

        let answer = DETAIL_ANSWER.replace(
            r#""data": {"#,
            r#""errors": [{"message": "Something went wrong"}], "data": {"#,
        );
        let (url, _) = serve(move |_| ok(answer.clone()));
        let detail = provider(&url).detail(&detail_key(), "PR_kw1").unwrap();
        assert_eq!(detail.reviews, Known::Unknown);
        assert_eq!(detail.checks, Known::Unknown);
    }

    #[test]
    fn a_pull_request_github_refuses_does_not_hold_the_host() {
        let (url, _) = serve(|_| {
            ok(
                r#"{"data": {"node": null}, "errors": [{"type": "FORBIDDEN", "path": ["node"],
                "message": "Resource protected by organization SAML enforcement"}]}"#,
            )
        });
        let error = provider_error(provider(&url).detail(&detail_key(), "PR_kw1").unwrap_err());
        assert_eq!(error.kind, ProviderErrorKind::Other);
        assert!(!crate::review_queue::run::ends_host(&error));
        assert!(error.message.contains("SAML"), "{}", error.message);
    }

    #[test]
    fn detail_with_errors_it_cannot_read_keeps_every_list_unknown() {
        let answer = DETAIL_ANSWER.replace(r#""data": {"#, r#""errors": "oops", "data": {"#);
        let (url, _) = serve(move |_| ok(answer.clone()));
        let detail = provider(&url).detail(&detail_key(), "PR_kw1").unwrap();
        assert_eq!(detail.reviews, Known::Unknown);
        assert_eq!(detail.closing_issues, Known::Unknown);
        assert_eq!(detail.checks, Known::Unknown);
    }

    #[test]
    fn a_null_node_with_errors_it_cannot_read_is_not_taken_for_a_deleted_one() {
        let (url, _) = serve(|_| ok(r#"{"data": {"node": null}, "errors": "oops"}"#));
        let error = provider_error(provider(&url).detail(&detail_key(), "PR_kw1").unwrap_err());
        assert_ne!(error.kind, ProviderErrorKind::NotFound);
        assert_ne!(error.message, "GitHub no longer has acme/app #412.");

        let (url, _) = serve(|_| ok(r#"{"data": {"node": null}}"#));
        let error = provider_error(provider(&url).detail(&detail_key(), "PR_kw1").unwrap_err());
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
    }

    #[test]
    fn the_detail_query_asks_for_as_much_as_is_kept() {
        for (field, cap) in [
            ("closingIssuesReferences", MAX_CLOSING_ISSUES),
            ("latestReviews", MAX_DETAIL_REVIEWS),
            ("contexts", MAX_DETAIL_CHECKS),
        ] {
            assert!(
                DETAIL_QUERY.contains(&format!("{field}(first: {cap})")),
                "{field} asks for {cap}"
            );
        }
    }

    #[test]
    fn enrich_sends_at_most_ten_ids_per_request() {
        let (url, seen) =
            serve(|body| enrichment_answer(body["variables"]["ids"].as_array().unwrap()));
        let ids: Vec<String> = (0..23).map(|n| format!("PR_{n}")).collect();
        let enriched = provider(&url).enrich(&ids).unwrap();
        assert_eq!(enriched.len(), 23);
        let sizes: Vec<usize> = requests(&seen)
            .iter()
            .map(|request| request.body["variables"]["ids"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, vec![10, 10, 3]);
        assert!(provider(&url).enrich(&[]).unwrap().is_empty());
        assert_eq!(requests(&seen).len(), 3);
    }

    #[test]
    fn a_recorded_enrichment_batch_is_read() {
        let (url, seen) = serve(|_| ok(ENRICH));
        let ids: Vec<String> = [
            "PR_kwDOAcmeApp412",
            "PR_kwDOAcmeApp411",
            "PR_kwDOAcmeApp398",
        ]
        .iter()
        .map(|id| id.to_string())
        .collect();
        let enriched = provider(&url).enrich(&ids).unwrap();
        // The answer also holds an id that was not asked about; it is left out.
        assert_eq!(enriched.len(), 3);
        let (id, threads) = (&enriched[1].0, &enriched[1].1);
        assert_eq!(id, "PR_kwDOAcmeApp411");
        assert_eq!(
            threads.threads,
            Known::Known(ThreadCount {
                unresolved: 1,
                total: 1
            })
        );
        assert_eq!(threads.ci, Known::Known(CiRollup::Passing));
        let query = requests(&seen)[0].body["query"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(query.contains("reviewThreads(first: 100)"));
        assert!(query.contains("rateLimit { remaining resetAt }"));
    }

    #[test]
    fn a_failing_enrichment_batch_fails_the_call() {
        let (url, _) = serve(|_| {
            (
                502,
                vec![("Content-Type".into(), "text/html".into())],
                "<html>bad gateway</html>".into(),
            )
        });
        let ids = vec!["PR_1".to_string()];
        let error = provider_error(provider(&url).enrich(&ids).unwrap_err());
        assert_eq!(error.kind, ProviderErrorKind::Unreachable);
    }

    #[test]
    fn viewer_names_the_login() {
        let (url, seen) = serve(|_| {
            ok(
                r#"{"data":{"viewer":{"login":"maintainer"},"rateLimit":{"remaining":4999,"resetAt":"2026-12-09T08:00:00Z"}}}"#,
            )
        });
        assert_eq!(provider(&url).viewer().unwrap(), "maintainer");
        let sent = requests(&seen);
        assert!(
            sent[0].body["query"]
                .as_str()
                .unwrap()
                .contains("viewer { login }")
        );
        assert_eq!(sent[0].authorization.as_deref(), Some("Bearer test-token"));
    }

    #[test]
    fn a_host_that_is_not_github_is_refused_before_any_request() {
        let (url, seen) = serve(|_| ok("{}"));
        let error = provider_error(
            GitHubQueueProvider::with_endpoints("gitlab.example.com", url, Some("secret".into()))
                .err()
                .unwrap(),
        );
        assert_eq!(error.kind, ProviderErrorKind::Unsupported);
        assert_eq!(
            error.message,
            "gitlab.example.com is not a GitHub host, so the Review Queue does not ask it for \
             pull requests or send it a GitHub login."
        );
        assert!(!error.message.contains("secret"));

        // Neither its name nor `gh` says it is GitHub's: no login is looked up for it.
        let error = provider_error(
            GitHubQueueProvider::from_config_with(
                "gitlab.example.com",
                &GitHubConfig::default(),
                || vec!["github.com".to_string()],
                |_, _| panic!("no login is looked up for a host that is not GitHub's"),
            )
            .err()
            .unwrap(),
        );
        assert_eq!(error.kind, ProviderErrorKind::Unsupported);
        assert!(requests(&seen).is_empty());
    }

    #[test]
    fn a_missing_token_and_the_mcp_backend_are_refused_with_their_sentences() {
        let (url, seen) = serve(|_| ok("{}"));
        let error = provider_error(
            GitHubQueueProvider::with_endpoints("github.com", url, None)
                .err()
                .unwrap(),
        );
        assert_eq!(error.kind, ProviderErrorKind::Unauthenticated);
        assert_eq!(error.message, GITHUB_SIGN_IN);

        let cfg = GitHubConfig {
            backend: GitHubBackend::Mcp,
            ..GitHubConfig::default()
        };
        let error = provider_error(
            GitHubQueueProvider::from_config_with(
                "github.com",
                &cfg,
                || panic!("the MCP backend is refused before gh is asked"),
                |_, _| panic!("the MCP backend is refused before a login is looked up"),
            )
            .err()
            .unwrap(),
        );
        assert_eq!(error.kind, ProviderErrorKind::Unsupported);
        assert_eq!(error.message, MCP_BACKEND);

        // No login found through `from_config`: the sign-in sentence.
        let error = provider_error(
            GitHubQueueProvider::from_config_with(
                "github.com",
                &GitHubConfig::default(),
                Vec::new,
                |_, _| None,
            )
            .err()
            .unwrap(),
        );
        assert_eq!(error.kind, ProviderErrorKind::Unauthenticated);
        assert_eq!(error.message, GITHUB_SIGN_IN);
        assert!(requests(&seen).is_empty());
    }

    #[test]
    fn queue_hosts_is_github_com_alone_without_gh_and_never_repeats_a_host() {
        let missing = OsStr::new("/nonexistent/glintdiff-test/gh");
        let plain = GitHubConfig::default();
        assert_eq!(
            hosts_in_order(&plain, gh_auth_hosts(missing, GH_STATUS_LIMIT)),
            vec!["github.com"]
        );

        let same = GitHubConfig {
            host: Some(" GitHub.com ".into()),
            ..GitHubConfig::default()
        };
        assert_eq!(
            hosts_in_order(&same, gh_auth_hosts(missing, GH_STATUS_LIMIT)),
            vec!["github.com"]
        );

        let ghes = GitHubConfig {
            host: Some("git.corp.example".into()),
            ..GitHubConfig::default()
        };
        // GHES-only config when `gh` answers cleanly without github.com skips github.com
        // instead of surfacing a permanent sign-in error banner above GHES rows.
        assert_eq!(
            hosts_in_order(&ghes, Some(vec!["git.corp.example".into()])),
            vec!["git.corp.example"]
        );
        assert_eq!(
            hosts_in_order(&ghes, Some(Vec::new())),
            vec!["git.corp.example"]
        );
        // When `gh` is missing, times out, or fails to parse (`None`), github.com is kept so
        // a slow `gh auth status` never drops github.com rows from `QueueEvent::Hosts`.
        assert_eq!(
            hosts_in_order(&ghes, gh_auth_hosts(missing, GH_STATUS_LIMIT)),
            vec!["github.com", "git.corp.example"]
        );
        assert_eq!(
            hosts_in_order(&ghes, None),
            vec!["github.com", "git.corp.example"]
        );
        assert_eq!(
            hosts_in_order(
                &ghes,
                Some(vec![
                    "github.com".into(),
                    "GIT.corp.example".into(),
                    "github.acme.test".into(),
                    "github.acme.test".into(),
                ])
            ),
            vec!["github.com", "git.corp.example", "github.acme.test"]
        );

        let config = AppConfig {
            github: GitHubConfig {
                backend: GitHubBackend::Mcp,
                ..GitHubConfig::default()
            },
            ..AppConfig::default()
        };
        let providers = queue_providers_with(&config, missing, GH_STATUS_LIMIT);
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].0, "github.com");
        assert!(providers[0].1.is_err());
    }

    #[test]
    fn gh_auth_status_is_read_by_its_host_names() {
        let listed = r#"{"hosts":{
            "github.com":[{"state":"success","active":true,"host":"github.com","login":"maintainer","tokenSource":"keyring","gitProtocol":"https"}],
            "GitHub.Acme.Test":[{"state":"error","active":true,"host":"github.acme.test","login":"contributor","tokenSource":"keyring"}],
            "bad host/../x":[]
        }}"#;
        let mut hosts = parse_gh_auth_hosts(listed).unwrap();
        hosts.sort();
        assert_eq!(hosts, vec!["github.acme.test", "github.com"]);
        assert_eq!(parse_gh_auth_hosts(r#"{"hosts":{}}"#), Some(Vec::new()));
        assert_eq!(parse_gh_auth_hosts(""), None);
        assert_eq!(parse_gh_auth_hosts("not json"), None);
        assert_eq!(parse_gh_auth_hosts(r#"{"hosts":[]}"#), None);
    }

    #[test]
    fn a_configured_or_gh_listed_host_is_a_github_host_for_the_queue() {
        let cfg = GitHubConfig {
            host: Some("git.corp.example".into()),
            ..GitHubConfig::default()
        };
        for (host, listed) in [
            ("git.corp.example", Vec::new()),
            ("code.acme.test", vec!["code.acme.test".to_string()]),
        ] {
            let provider = GitHubQueueProvider::from_config_with(
                host,
                &cfg,
                || listed,
                |asked, _| Some(format!("token-for-{asked}")),
            )
            .unwrap();
            assert_eq!(provider.host(), host);
        }
    }

    #[test]
    fn a_fact_github_refused_stays_unknown_and_a_null_node_is_skipped() {
        let (url, _) = serve(|_| {
            ok(json!({
                "data": {
                    "rateLimit": { "remaining": 4000, "resetAt": "2026-12-09T08:00:00Z" },
                    "nodes": [
                        {
                            "id": "PR_refused_ci",
                            "reviewThreads": { "totalCount": 1, "pageInfo": { "hasNextPage": false }, "nodes": [{ "isResolved": false }] },
                            "commits": { "nodes": [{ "commit": { "statusCheckRollup": null } }] },
                        },
                        {
                            "id": "PR_no_ci",
                            "reviewThreads": { "totalCount": 0, "pageInfo": { "hasNextPage": false }, "nodes": [] },
                            "commits": { "nodes": [{ "commit": { "statusCheckRollup": null } }] },
                        },
                        {
                            "id": "PR_refused_threads",
                            "reviewThreads": null,
                            "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] },
                        },
                        null,
                    ],
                },
                "errors": [
                    {
                        "type": "FORBIDDEN",
                        "path": ["nodes", 0, "commits", "nodes", 0, "commit", "statusCheckRollup"],
                        "message": "Resource not accessible by personal access token",
                    },
                    {
                        "type": "FORBIDDEN",
                        "path": ["nodes", 2, "reviewThreads"],
                        "message": "Resource not accessible by personal access token",
                    },
                    { "type": "NOT_FOUND", "path": ["nodes", 3], "message": "Could not resolve to a node" },
                ],
            })
            .to_string())
        });
        let ids: Vec<String> = ["PR_refused_ci", "PR_no_ci", "PR_refused_threads", "PR_gone"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let enriched = provider(&url).enrich(&ids).unwrap();
        // The `null` node of an id GitHub could not resolve is left out: it stays unknown.
        assert_eq!(enriched.len(), 3);
        let by_id = |id: &str| {
            enriched
                .iter()
                .find(|(found, _)| found == id)
                .map(|(_, enrichment)| enrichment.clone())
                .unwrap()
        };
        let refused_ci = by_id("PR_refused_ci");
        assert_eq!(refused_ci.ci, Known::Unknown);
        assert_eq!(
            refused_ci.threads,
            Known::Known(ThreadCount {
                unresolved: 1,
                total: 1
            })
        );
        assert_eq!(by_id("PR_no_ci").ci, Known::Known(CiRollup::None));
        let refused_threads = by_id("PR_refused_threads");
        assert_eq!(refused_threads.threads, Known::Unknown);
        assert_eq!(refused_threads.ci, Known::Known(CiRollup::Passing));

        // An error that names no path could be about anything.
        let anywhere = [json!({ "type": "FORBIDDEN", "message": "Forbidden" })];
        assert_eq!(
            Refused::of(&anywhere, 0),
            Refused {
                threads: true,
                ci: true
            }
        );
    }

    #[test]
    fn rows_without_an_author_with_a_pending_review_or_seen_twice() {
        let (url, seen) = serve(|body| {
            if body["variables"].get("after").is_none() {
                let mut page: Value = serde_json::from_str(PAGE_1).unwrap();
                page["data"]["search"]["nodes"][0]["author"] = Value::Null;
                page["data"]["search"]["nodes"][1]["viewerLatestReview"] = json!({
                    "state": "PENDING",
                    "submittedAt": null,
                    "commit": { "oid": "9f8e7d6c5b4a39281706f5e4d3c2b1a098f7e6d5" },
                });
                ok(page.to_string())
            } else {
                // The search shifted: the first row again, a row that is gone, then a new one.
                let first: Value = serde_json::from_str(PAGE_1).unwrap();
                let mut page: Value = serde_json::from_str(PAGE_2).unwrap();
                let fresh = page["data"]["search"]["nodes"][0].clone();
                page["data"]["search"]["nodes"] =
                    json!([first["data"]["search"]["nodes"][0], Value::Null, fresh]);
                page["data"]["search"]["pageInfo"] =
                    json!({ "hasNextPage": false, "endCursor": null });
                ok(page.to_string())
            }
        });
        let listing = provider(&url)
            .list(&QueueSearch::ReviewRequested, 3)
            .unwrap();
        let numbers: Vec<u64> = listing.items.iter().map(|item| item.key.number).collect();
        assert_eq!(numbers, vec![412, 411, 398]);
        // The repeated and the `null` row did not count against the cap, so nothing was cut.
        assert!(!listing.truncated);
        assert_eq!(requests(&seen)[1].body["variables"]["first"], json!(1));

        let ghost = &listing.items[0];
        assert_eq!(ghost.author.login, "ghost");
        assert!(!ghost.author.is_bot);
        // A pending review is the viewer's draft, not a review.
        assert_eq!(listing.items[1].my_review, None);
    }

    #[test]
    fn missing_scopes_are_forbidden() {
        let (url, _) = serve(|_| {
            ok(
                r#"{"data":null,"errors":[{"type":"INSUFFICIENT_SCOPES","message":"Your token has not been granted the required scopes to execute this query."}]}"#,
            )
        });
        let error = provider_error(provider(&url).viewer().unwrap_err());
        assert_eq!(error.kind, ProviderErrorKind::Forbidden);
    }

    #[test]
    fn a_secondary_rate_limit_without_retry_after_waits_a_minute() {
        let reset = (Utc::now() + chrono::Duration::minutes(55))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let first = PAGE_1.replace("2026-12-09T07:27:59Z", &reset);
        let (url, _) = serve(move |body| match body["variables"].get("after") {
            None => ok(first.clone()),
            Some(_) => (
                429,
                Vec::new(),
                r#"{"message":"You have exceeded a secondary rate limit."}"#.into(),
            ),
        });
        let error = provider_error(
            provider(&url)
                .list(&QueueSearch::ReviewRequested, 50)
                .unwrap_err(),
        );
        assert_eq!(error.kind, ProviderErrorKind::RateLimited);
        // A minute from the classifier's own rule for a secondary limit, never the reset of
        // the hour's budget.
        let retry_at = error.retry_at.unwrap();
        assert!(retry_at >= Utc::now() + chrono::Duration::seconds(50));
        assert!(retry_at <= Utc::now() + chrono::Duration::seconds(61));
    }

    #[test]
    fn gh_is_asked_for_its_stored_login_without_the_token_variables() {
        let command = gh_stored_token_command(OsStr::new("gh"), "git.corp.example");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["auth", "token", "--hostname", "git.corp.example"]);
        let envs: Vec<_> = command.get_envs().collect();
        for variable in GH_TOKEN_VARIABLES {
            assert!(
                envs.contains(&(OsStr::new(variable), None)),
                "{variable} is taken out of gh's environment"
            );
        }
        assert!(envs.contains(&(OsStr::new("GH_PROMPT_DISABLED"), Some(OsStr::new("1")))));
    }

    #[test]
    fn another_host_without_a_gh_login_is_told_to_sign_in_to_it() {
        let error = provider_error(
            GitHubQueueProvider::from_config_with(
                "github.acme.test",
                &GitHubConfig::default(),
                Vec::new,
                |_, _| None,
            )
            .err()
            .unwrap(),
        );
        assert_eq!(error.kind, ProviderErrorKind::Unauthenticated);
        assert_eq!(error.host.as_deref(), Some("github.acme.test"));
        assert!(
            error
                .message
                .contains("gh auth login --hostname github.acme.test")
        );
        assert!(!error.message.contains("GITHUB_TOKEN"));
    }

    #[test]
    fn a_login_goes_only_to_the_host_it_belongs_to() {
        let configured = |host: &str, _: &GitHubConfig| Some(format!("configured:{host}"));
        let gh_only = |host: &str| Some(format!("gh:{host}"));

        let plain = GitHubConfig::default();
        assert_eq!(
            queue_token_with("github.com", &plain, configured, |_| panic!("not gh alone")),
            Some("configured:github.com".into())
        );
        assert_eq!(
            queue_token_with(
                "github.acme.test",
                &plain,
                |_, _| panic!("not the configured login"),
                gh_only
            ),
            Some("gh:github.acme.test".into())
        );

        let ghes = GitHubConfig {
            host: Some("Git.Corp.Example/".into()),
            token_env: Some("CORP_TOKEN".into()),
            ..GitHubConfig::default()
        };
        assert_eq!(
            queue_token_with("git.corp.example", &ghes, configured, |_| panic!(
                "not gh alone"
            )),
            Some("configured:git.corp.example".into())
        );
        // github.com is not the configured host here: the corporate token never goes there.
        assert_eq!(
            queue_token_with(
                "github.com",
                &ghes,
                |_, _| panic!("not the configured login"),
                gh_only
            ),
            Some("gh:github.com".into())
        );
        // Without a `gh` login for it, another host has none, whatever the environment holds.
        assert_eq!(
            queue_token_with(
                "github.acme.test",
                &ghes,
                |_, _| panic!("not the configured login"),
                |_| None
            ),
            None
        );
        assert!(is_github_host(
            "git.corp.example",
            Some("git.corp.example/")
        ));
    }

    #[test]
    fn the_mcp_backend_is_one_refusal_for_the_configured_host() {
        let config = AppConfig {
            github: GitHubConfig {
                backend: GitHubBackend::Mcp,
                host: Some("git.corp.example".into()),
                ..GitHubConfig::default()
            },
            ..AppConfig::default()
        };
        let providers = queue_providers_with(
            &config,
            OsStr::new("/nonexistent/glintdiff-test/gh"),
            GH_STATUS_LIMIT,
        );
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].0, "git.corp.example");
        let error = providers.into_iter().next().unwrap().1.err().unwrap();
        let error = provider_error(error);
        assert_eq!(error.kind, ProviderErrorKind::Unsupported);
        assert_eq!(error.message, MCP_BACKEND);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_takes_too_long_is_stopped_and_gives_nothing() {
        let started = Instant::now();
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "exec sleep 30"]);
        assert_eq!(output_within(&mut slow, Duration::from_millis(200)), None);
        assert!(started.elapsed() < Duration::from_secs(5));

        let mut quick = Command::new("/bin/sh");
        quick.args(["-c", "printf '{\"hosts\":{\"github.com\":[]}}'"]);
        let (status, out) = output_within(&mut quick, Duration::from_secs(5)).unwrap();
        assert!(status.success());
        assert_eq!(
            parse_gh_auth_hosts(&String::from_utf8_lossy(&out)),
            Some(vec!["github.com".to_string()])
        );
    }
}
