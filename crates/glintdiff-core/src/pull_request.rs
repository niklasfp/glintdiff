//! Reviewing a pull request without checking it out.
//!
//! A pull request named by number or URL ([`PullRequestRef`]) is matched to one of the
//! repository's remotes ([`match_remote`]), looked up at its host, and fetched into a ref
//! namespace GlintDiff owns ([`PullRequestKey`]):
//!
//! - `refs/glintdiff/pr/<remote>/<number>/head`: the pull request's head commit,
//! - `refs/glintdiff/pr/<remote>/<number>/base`: the commit of the base branch it is compared
//!   with.
//!
//! The review then diffs ref to ref ([`DiffTarget::Range`]) and reads every file from the head
//! commit's tree. Fetching writes objects and those refs; the working tree, the index, `HEAD`,
//! `FETCH_HEAD`, tags, remote-tracking refs and the user's branches are never written.
//!
//! The network fetch runs the user's own `git`, so credentials, proxies, URL rewrites and SSH
//! configuration behave as they do for `git fetch`. It never waits for input: prompts are
//! disabled, it is stopped after [`FETCH_TIMEOUT`], and it can be cancelled.

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::ReviewWorkspace;
use crate::activity::{Activity, ActivityKind};
use crate::config::AppConfig;
use crate::error::{CoreError, Result};
use crate::git::{DiffTarget, GitRepository, OWNED_REF_NAMESPACE, RepoContext};
use crate::providers::github::{GitHubRepoRef, parse_github_remote};
use crate::providers::{
    PullRequestInfo, PullRequestLookup, PullRequestProvider, build_github_provider,
};
use crate::store::ReviewStore;

/// Where fetched pull requests live. It is inside [`OWNED_REF_NAMESPACE`].
pub const PR_REF_NAMESPACE: &str = "refs/glintdiff/pr/";

/// How long a fetch may run before it is stopped.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// A fetched pull request that has not been opened for this long is pruned: its refs are
/// deleted the next time any pull request is opened. Its review state is kept.
pub const PRUNE_AFTER_DAYS: i64 = 30;

/// Most `git` error output kept for a failure message.
const MAX_STDERR_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------------------------
// The reference a user types
// ---------------------------------------------------------------------------------------------

/// A pull request as named on the command line or in the "Open pull request" prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestRef {
    /// The repository the reference names; `None` for a bare number.
    pub repo: Option<PullRequestRepo>,
    pub number: u64,
}

/// The repository part of a [`PullRequestRef`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestRepo {
    /// The host of a URL, lower-cased and without a port; `None` for `owner/repo#123`.
    pub host: Option<String>,
    pub owner: String,
    pub repo: String,
}

impl PullRequestRepo {
    /// `owner/repo`, the way the host writes it.
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// The repository as a message names it: `github.com/owner/repo`, or `owner/repo` when
    /// the reference gave no host.
    pub fn label(&self) -> String {
        match &self.host {
            Some(host) => format!("{host}/{}", self.slug()),
            None => self.slug(),
        }
    }
}

/// Text that is not a pull request reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestRefError {
    input: String,
}

impl fmt::Display for PullRequestRefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "'{}' is not a pull request: give its number (123 or #123), owner/repo#123, or its \
             URL (https://github.com/owner/repo/pull/123)",
            self.input
        )
    }
}

impl std::error::Error for PullRequestRefError {}

impl FromStr for PullRequestRef {
    type Err = PullRequestRefError;

    /// Accepts `123`, `#123`, `owner/repo#123` and `https://<host>/owner/repo/pull/123`, the
    /// URL with any trailing path (`/files`, `/changes`, `/commits/<sha>`), query or fragment.
    /// Any host is accepted, so GitHub Enterprise URLs work.
    fn from_str(input: &str) -> std::result::Result<Self, Self::Err> {
        let text = input.trim();
        let invalid = || PullRequestRefError {
            input: text.to_string(),
        };

        if let Some(number) = parse_number(text.strip_prefix('#').unwrap_or(text)) {
            return Ok(Self { repo: None, number });
        }
        if let Some(rest) = strip_scheme(text) {
            return parse_url(rest).ok_or_else(invalid);
        }
        if let Some((slug, number)) = text.rsplit_once('#')
            && let Some(number) = parse_number(number)
        {
            let (owner, repo) = slug.split_once('/').ok_or_else(invalid)?;
            if !is_name(owner) || !is_name(repo) {
                return Err(invalid());
            }
            return Ok(Self {
                repo: Some(PullRequestRepo {
                    host: None,
                    owner: owner.to_string(),
                    repo: repo.to_string(),
                }),
                number,
            });
        }
        // A URL pasted without its scheme.
        if text.contains("/pull/") {
            return parse_url(text).ok_or_else(invalid);
        }
        Err(invalid())
    }
}

impl fmt::Display for PullRequestRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repo {
            None => write!(f, "#{}", self.number),
            Some(repo) => match &repo.host {
                None => write!(f, "{}#{}", repo.slug(), self.number),
                Some(host) => write!(f, "https://{host}/{}/pull/{}", repo.slug(), self.number),
            },
        }
    }
}

fn parse_number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok().filter(|n| *n > 0)
}

fn strip_scheme(text: &str) -> Option<&str> {
    let lower = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    if lower.starts_with("https://") {
        text.get(8..)
    } else if lower.starts_with("http://") {
        text.get(7..)
    } else {
        None
    }
}

/// An owner or repository name: one path segment that is safe to print and compare.
fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Parses `<host>/<owner>/<repo>/pull/<number>[/...][?query][#fragment]`.
fn parse_url(rest: &str) -> Option<PullRequestRef> {
    let path = rest.split(['?', '#']).next()?;
    let mut segments = path.split('/');
    let authority = segments.next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split_once(':').map_or(host, |(h, _)| h);
    let owner = segments.next()?;
    let repo = segments.next()?;
    if segments.next()? != "pull" {
        return None;
    }
    let number = parse_number(segments.next()?)?;
    if host.is_empty() || !is_name(host) || !is_name(owner) || !is_name(repo) {
        return None;
    }
    Some(PullRequestRef {
        repo: Some(PullRequestRepo {
            host: Some(host.to_ascii_lowercase()),
            owner: owner.to_string(),
            repo: repo.to_string(),
        }),
        number,
    })
}

// ---------------------------------------------------------------------------------------------
// Matching a reference to a remote
// ---------------------------------------------------------------------------------------------

/// A Git remote whose URL names a repository on a pull request host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedRemote {
    /// The Git remote name, such as `origin`.
    pub name: String,
    /// The remote's fetch URL.
    pub url: String,
    pub repo: GitHubRepoRef,
}

impl HostedRemote {
    fn slug(&self) -> String {
        format!("{}/{}", self.repo.owner, self.repo.repo)
    }
}

/// The remotes of `git` that name a hosted repository, `origin` first.
pub fn hosted_remotes(git: &GitRepository) -> Vec<HostedRemote> {
    git.remotes()
        .into_iter()
        .filter_map(|(name, url)| {
            let repo = parse_github_remote(&url)?;
            Some(HostedRemote { name, url, repo })
        })
        .collect()
}

/// Picks the remote a reference belongs to.
///
/// A bare number belongs to the first remote (`origin` when there is one). A reference that
/// names a repository must match a remote's owner and repository, and its host when it has one;
/// `host_override` is the `[github] host` setting, which stands in for a remote's host when the
/// remote URL uses an SSH alias.
pub fn match_remote<'a>(
    reference: &PullRequestRef,
    remotes: &'a [HostedRemote],
    host_override: Option<&str>,
) -> Result<&'a HostedRemote> {
    let Some(first) = remotes.first() else {
        return Err(CoreError::PullRequest(format!(
            "Cannot open pull request {reference}: this repository has no remote that points \
             to a GitHub repository. Add the repository's GitHub URL as a Git remote, then try \
             again."
        )));
    };
    let Some(wanted) = &reference.repo else {
        return Ok(first);
    };

    let host_override = host_override.map(str::trim).filter(|h| !h.is_empty());
    let found = remotes.iter().find(|remote| {
        let same_repo = remote.repo.owner.eq_ignore_ascii_case(&wanted.owner)
            && remote.repo.repo.eq_ignore_ascii_case(&wanted.repo);
        let same_host = wanted.host.as_deref().is_none_or(|host| {
            remote.repo.host.eq_ignore_ascii_case(host)
                || host_override.is_some_and(|o| o.eq_ignore_ascii_case(host))
        });
        same_repo && same_host
    });
    found.ok_or_else(|| {
        let wanted_name = wanted.label();
        let actual = remotes
            .iter()
            .map(|r| format!("{}/{} (remote '{}')", r.repo.host, r.slug(), r.name))
            .collect::<Vec<_>>()
            .join(", ");
        CoreError::PullRequest(format!(
            "Pull request {reference} belongs to {wanted_name}, but this repository is \
             {actual}. Open it from a clone of {wanted_name}, or add that repository as a Git \
             remote here."
        ))
    })
}

// ---------------------------------------------------------------------------------------------
// Finding the repository of a reference among known ones
// ---------------------------------------------------------------------------------------------

/// The first of `repositories` that has the repository `reference` names as a Git remote, by
/// the rule of [`match_remote`]. The order of `repositories` decides between several that
/// have it (a caller lists the most recently opened first).
///
/// Each path must be the working tree of its repository itself (not merely a subfolder of a
/// parent repository), so a listed folder whose `.git` was removed cannot match a parent
/// repository.
///
/// `None` when none has it, and for a reference that names no repository: a bare number
/// belongs to whichever repository is open, and no list can say which one that should be.
/// Reads the Git configuration of each repository; no network.
pub fn repository_for(
    reference: &PullRequestRef,
    repositories: &[PathBuf],
    host_override: Option<&str>,
) -> Option<PathBuf> {
    reference.repo.as_ref()?;
    repositories
        .iter()
        .find(|path| {
            open_working_tree(path).is_some_and(|git| {
                match_remote(reference, &hosted_remotes(&git), host_override).is_ok()
            })
        })
        .cloned()
}

/// The repository whose working tree `path` is itself: not one that `path` merely lies inside
/// (a listed folder whose `.git` was removed must not match a parent repository). `None` for a
/// folder that is not there or is no such working tree. Reads; writes nothing.
pub(crate) fn open_working_tree(path: &Path) -> Option<GitRepository> {
    if !path.is_dir() {
        return None;
    }
    let git = GitRepository::discover(path).ok()?;
    let same_workdir = match (
        std::fs::canonicalize(path),
        std::fs::canonicalize(git.workdir()),
    ) {
        (Ok(listed), Ok(found)) => listed == found,
        _ => false,
    };
    same_workdir.then_some(git)
}

/// What to say when a reference names a repository that none of the known ones is: which
/// repository it belongs to and what has to happen first. For a bare number, which names no
/// repository, it says what a number needs.
pub fn unknown_repository_message(reference: &PullRequestRef) -> String {
    match &reference.repo {
        Some(repo) => format!(
            "Pull request {reference} belongs to {name}. None of the repositories opened \
             before has it as a Git remote: open a clone of {name} first (clone it if you \
             have none), then open the pull request again.",
            name = repo.label()
        ),
        None => format!(
            "Pull request {reference} is a number, and a number needs a repository: open the \
             repository first, or give the pull request's URL."
        ),
    }
}

/// [`repository_for`] on a background thread, for a caller that must not wait while the
/// remotes of several repositories are read.
pub struct RepositorySearch {
    reference: PullRequestRef,
    result: mpsc::Receiver<Option<PathBuf>>,
}

impl RepositorySearch {
    /// Starts looking for the repository of `reference` among `repositories`. `notify`, when
    /// given, is called on the thread once the answer is there.
    pub fn start(
        reference: PullRequestRef,
        repositories: Vec<PathBuf>,
        config: &AppConfig,
        notify: Option<crate::worker::WorkerNotify>,
    ) -> Self {
        let (tx, result) = mpsc::channel();
        let (wanted, host) = (reference.clone(), config.github.host.clone());
        // Without a thread there is no answer, which `poll` reports as no repository found.
        let _ = thread::Builder::new()
            .name("glintdiff-find-repo".to_string())
            .spawn(move || {
                let found = repository_for(&wanted, &repositories, host.as_deref());
                let _ = tx.send(found);
                if let Some(notify) = notify {
                    notify();
                }
            });
        Self { reference, result }
    }

    /// The pull request whose repository is looked for.
    pub fn reference(&self) -> &PullRequestRef {
        &self.reference
    }

    /// The answer once it is there: the repository, or `None` in it when none has the pull
    /// request's repository as a remote. `None` while the search runs.
    pub fn poll(&self) -> Option<Option<PathBuf>> {
        match self.result.try_recv() {
            Ok(found) => Some(found),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
        }
    }

    /// Waits for the answer: for a caller that shows the result and not the search (a
    /// headless render, a test).
    pub fn wait(self) -> Option<PathBuf> {
        self.result.recv().ok().flatten()
    }
}

// ---------------------------------------------------------------------------------------------
// The fetched pull request and its refs
// ---------------------------------------------------------------------------------------------

/// A pull request fetched (or about to be fetched) into `refs/glintdiff/pr/`: the Git remote it
/// belongs to and its number. Two remotes can each have a pull request with the same number.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PullRequestKey {
    remote: String,
    number: u64,
}

impl PullRequestKey {
    /// `remote` is a Git remote name. It becomes part of a ref name and an argument of `git`,
    /// so it must be a valid ref name and must not look like a command-line option.
    pub fn new(remote: &str, number: u64) -> Result<Self> {
        let valid_remote = !remote.is_empty()
            && !remote.starts_with('-')
            && !remote.chars().any(|c| c.is_whitespace() || c.is_control())
            && gix::validate::reference::name_partial(remote.into()).is_ok();
        if !valid_remote {
            return Err(CoreError::PullRequest(format!(
                "The Git remote name '{remote}' cannot be used to fetch a pull request: rename \
                 the remote to a plain name such as 'origin'."
            )));
        }
        if number == 0 {
            return Err(CoreError::PullRequest(
                "Pull request numbers start at 1.".to_string(),
            ));
        }
        Ok(Self {
            remote: remote.to_string(),
            number,
        })
    }

    pub fn remote(&self) -> &str {
        &self.remote
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// The ref that holds the pull request's head commit.
    pub fn head_ref(&self) -> String {
        format!("{PR_REF_NAMESPACE}{}/{}/head", self.remote, self.number)
    }

    /// The ref that holds the commit of the base branch the pull request is compared with.
    pub fn base_ref(&self) -> String {
        format!("{PR_REF_NAMESPACE}{}/{}/base", self.remote, self.number)
    }

    /// The pull request a head or base ref under `refs/glintdiff/pr/` belongs to.
    pub fn from_ref_name(name: &str) -> Option<Self> {
        let rest = name.strip_prefix(PR_REF_NAMESPACE)?;
        let rest = rest
            .strip_suffix("/head")
            .or_else(|| rest.strip_suffix("/base"))?;
        let (remote, number) = rest.rsplit_once('/')?;
        Self::new(remote, parse_number(number)?).ok()
    }

    /// The pull request whose head ref `name` is.
    pub fn from_head_ref(name: &str) -> Option<Self> {
        name.ends_with("/head")
            .then(|| Self::from_ref_name(name))
            .flatten()
    }

    /// The pull request a diff target reviews, if it reviews one.
    pub fn from_target(target: &DiffTarget) -> Option<Self> {
        match target {
            DiffTarget::Range { head, .. } => Self::from_head_ref(head),
            _ => None,
        }
    }

    /// The diff target that reviews this pull request from its fetched refs.
    pub fn target(&self) -> DiffTarget {
        DiffTarget::Range {
            base: self.base_ref(),
            head: self.head_ref(),
            name: None,
            part: crate::review_scope::RangePart::All,
        }
    }

    /// What the review is called, and the key of its review session in `.git/glintdiff.db`.
    ///
    /// It is not a branch name and must never be treated as one: it contains spaces, which no
    /// branch name can, so it cannot collide with the session of a real branch. Changing the
    /// format would orphan stored pull request reviews.
    pub fn review_name(&self) -> String {
        format!("PR #{} ({})", self.number, self.remote)
    }

    /// The pull request a review name ([`PullRequestKey::review_name`]) stands for; `None` for
    /// a branch name.
    pub fn from_review_name(name: &str) -> Option<Self> {
        let (number, remote) = name.strip_prefix("PR #")?.split_once(" (")?;
        Self::new(remote.strip_suffix(')')?, parse_number(number)?).ok()
    }
}

/// At most how many fetched pull requests are listed.
pub const MAX_FETCHED_PULL_REQUESTS: usize = 200;

/// A pull request whose commits are in this repository: it was opened here before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedPullRequest {
    pub key: PullRequestKey,
    pub head_oid: String,
    /// Its title when a review of it read it from the host, else the subject of its head commit.
    pub title: String,
    /// The branch it goes into, when a review of it read it from the host.
    pub base_branch: Option<String>,
    /// The commit time of its head.
    pub tip_time: Option<i64>,
    /// How far it is from the default branch, once counted ([`crate::refs::ahead_behind`], by
    /// the name of its head ref).
    pub ahead: Option<crate::refs::AheadBehind>,
    pub counts_unavailable: bool,
}

/// The pull requests fetched into `refs/glintdiff/pr/`, the newest number of each remote first,
/// at most [`MAX_FETCHED_PULL_REQUESTS`]. Reads the refs and, where `store` has a review of one,
/// what the host said of it. Never asks a host.
pub fn fetched_pull_requests(
    git: &GitRepository,
    store: Option<&ReviewStore>,
) -> Result<Vec<FetchedPullRequest>> {
    let mut keys: Vec<PullRequestKey> = git
        .ref_names_under(PR_REF_NAMESPACE)?
        .iter()
        .filter_map(|name| PullRequestKey::from_head_ref(name))
        .collect();
    keys.sort_by(|a, b| (&a.remote, b.number).cmp(&(&b.remote, a.number)));
    keys.truncate(MAX_FETCHED_PULL_REQUESTS);
    let repo = git.handle();
    let read = |key: PullRequestKey| {
        let head_oid = git.resolve_commit(&key.head_ref())?;
        let id = head_oid.parse::<gix::ObjectId>().ok()?;
        let commit = repo.find_commit(id).ok()?;
        let known = store.and_then(|store| {
            let session = store.get_session_by_branch(&key.review_name()).ok()??;
            store.get_pr_cache(session.id).ok()?
        });
        let subject = || crate::refs::first_line(&commit.message_raw_sloppy().to_string());
        let title = known.as_ref().map(|pr| pr.title.trim().to_string());
        Some(FetchedPullRequest {
            head_oid,
            title: title
                .filter(|title| !title.is_empty())
                .unwrap_or_else(subject),
            base_branch: known.map(|pr| pr.base_ref).filter(|base| !base.is_empty()),
            tip_time: commit.time().ok().map(|time| time.seconds),
            ahead: None,
            counts_unavailable: false,
            key,
        })
    };
    Ok(keys.into_iter().filter_map(read).collect())
}

/// The branch a review is of: the checked-out branch, or the head branch of the reviewed pull
/// request, which is empty until the host has been asked about it.
///
/// [`RepoContext::branch_name`] is the review's name, and for a pull request that is not a
/// branch. Whatever shows, exports or matches a branch name takes it from here instead; `pr`
/// is the review's cached pull request.
pub fn review_branch<'a>(ctx: &'a RepoContext, pr: Option<&'a PullRequestInfo>) -> &'a str {
    match PullRequestKey::from_review_name(&ctx.branch_name) {
        Some(_) => pr.map_or("", |p| p.head_ref.as_str()),
        None => ctx.branch(),
    }
}

/// What a review is headed with: its branch, or the review's name when it is a pull request
/// whose head branch is not known.
pub fn review_title<'a>(ctx: &'a RepoContext, pr: Option<&'a PullRequestInfo>) -> &'a str {
    match review_branch(ctx, pr) {
        "" => &ctx.branch_name,
        branch => branch,
    }
}

/// What a review is of, for a sentence: ``branch `feat/x` ``, ``tag `v1.4` `` or
/// ``pull request #123``.
pub fn review_phrase(ctx: &RepoContext) -> String {
    match PullRequestKey::from_review_name(&ctx.branch_name) {
        Some(key) => format!("pull request #{}", key.number()),
        // A tag is shown with the word in front, which no branch name can have.
        None => match ctx.branch().strip_prefix("tag ") {
            Some(tag) => format!("tag `{tag}`"),
            None => format!("branch `{}`", ctx.branch()),
        },
    }
}

/// Why the review of `target` has no pull request to look for, show or send a review to; `None`
/// when it can have one.
///
/// A branch review's pull request is looked up at the host by the name of its branch, so only a
/// branch of this repository has one: the checked-out branch, or a local one that is compared.
/// What a remote branch is shown as (`alice/fix`) can be the name of a branch the host has too,
/// with a pull request that is somebody else's.
pub fn without_pull_request(ctx: &RepoContext, target: &DiffTarget) -> Option<String> {
    let head = target.range_head()?;
    if PullRequestKey::from_target(target).is_some() {
        return None;
    }
    let local = head.strip_prefix("refs/heads/").unwrap_or(head);
    if ctx.head_branch.as_deref() == Some(local) {
        return None;
    }
    let what = if let Some(branch) = head.strip_prefix("refs/remotes/") {
        format!("the remote branch `{branch}`")
    } else if let Some(tag) = head.strip_prefix("refs/tags/") {
        format!("the tag `{tag}`")
    } else {
        format!("`{}`", ctx.branch())
    };
    Some(format!(
        "Only a local branch has its pull request looked up, and this review is of {what}. Open \
         the pull request by its number to review it there."
    ))
}

/// What a diff target reviews, for a sentence: a pull request, or a revision range (a fetched
/// commit, a comparison with another worktree's branch).
pub fn review_noun(target: &DiffTarget) -> &'static str {
    if PullRequestKey::from_target(target).is_some() {
        "pull request"
    } else {
        "revision range"
    }
}

// ---------------------------------------------------------------------------------------------
// Opening
// ---------------------------------------------------------------------------------------------

/// A pull request that has been looked up and fetched, ready to review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedPullRequest {
    pub key: PullRequestKey,
    /// The diff target that reviews it; hand it to [`ReviewWorkspace::open`].
    pub target: DiffTarget,
    pub pull_request: PullRequestInfo,
    /// The commit the fetched head is at.
    pub head_oid: String,
    /// Whether the head branch lives in a fork of the repository.
    pub head_in_fork: bool,
    /// Things the reviewer should know: the pull request is merged or closed, or its base could
    /// not be fetched.
    pub notices: Vec<String>,
}

impl OpenedPullRequest {
    /// One line saying what was opened, for a status bar or the terminal.
    pub fn summary(&self) -> String {
        let pr = &self.pull_request;
        let origin = if self.head_in_fork {
            " from a fork"
        } else {
            ""
        };
        let mut line = format!(
            "Reviewing PR #{}{origin}: {} [{}]",
            pr.number, pr.title, pr.state
        );
        for notice in &self.notices {
            line.push_str(" · ");
            line.push_str(notice);
        }
        line
    }
}

/// Which step of opening a pull request is under way, for the indicator of both frontends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenStage {
    /// Finding its remote and the login for its host, which can run `gh`.
    Preparing = 0,
    /// Looking it up at its host.
    LookingUp = 1,
    /// Fetching its commits with `git fetch`.
    Fetching = 2,
}

impl OpenStage {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::LookingUp,
            2 => Self::Fetching,
            _ => Self::Preparing,
        }
    }

    /// What the indicator says while `reference` is at this step.
    pub fn activity(self, reference: &PullRequestRef) -> Activity {
        let label = match self {
            Self::Preparing => format!("Preparing to open pull request {reference}"),
            Self::LookingUp => format!("Looking up pull request {reference} at its host"),
            Self::Fetching => format!("Fetching the commits of pull request {reference}"),
        };
        Activity::new(ActivityKind::OpenPullRequest, label)
    }
}

/// Looks a pull request up at its host and fetches it for review.
///
/// This is the only step that uses the network. It writes fetched objects, the two refs of the
/// pull request under `refs/glintdiff/pr/`, and the pull request's metadata in the review
/// database; nothing else in the repository changes. Set `cancel` to stop a fetch in progress.
pub fn open_pull_request(
    repo_path: &Path,
    reference: &PullRequestRef,
    config: &AppConfig,
    cancel: &AtomicBool,
) -> Result<OpenedPullRequest> {
    open_pull_request_with(repo_path, reference, config, cancel, &|_| {})
}

/// [`open_pull_request`], telling `stage` each step as it starts.
pub fn open_pull_request_with(
    repo_path: &Path,
    reference: &PullRequestRef,
    config: &AppConfig,
    cancel: &AtomicBool,
    stage: &dyn Fn(OpenStage),
) -> Result<OpenedPullRequest> {
    stage(OpenStage::Preparing);
    let git = GitRepository::discover(repo_path)?;
    let remotes = hosted_remotes(&git);
    let remote = match_remote(reference, &remotes, config.github.host.as_deref())?;
    let key = PullRequestKey::new(&remote.name, reference.number)?;
    let provider = build_github_provider(&remote.url, config, git.workdir()).map_err(|e| {
        CoreError::PullRequest(format!(
            "Cannot look up PR #{} in {}: {}",
            reference.number,
            remote.slug(),
            without_error_prefix(&e)
        ))
    })?;
    let store = ReviewStore::open(&ReviewStore::default_db_path(git.git_common_dir()))?;
    fetch_for_review_with(
        &git,
        &store,
        &key,
        &remote.slug(),
        provider.as_ref(),
        cancel,
        stage,
    )
}

/// The part of [`open_pull_request`] after the remote and its provider are known. `repo_name`
/// is how messages name the hosted repository.
pub fn fetch_for_review(
    git: &GitRepository,
    store: &ReviewStore,
    key: &PullRequestKey,
    repo_name: &str,
    provider: &dyn PullRequestProvider,
    cancel: &AtomicBool,
) -> Result<OpenedPullRequest> {
    fetch_for_review_with(git, store, key, repo_name, provider, cancel, &|_| {})
}

/// [`fetch_for_review`], telling `stage` each step as it starts.
pub fn fetch_for_review_with(
    git: &GitRepository,
    store: &ReviewStore,
    key: &PullRequestKey,
    repo_name: &str,
    provider: &dyn PullRequestProvider,
    cancel: &AtomicBool,
    stage: &dyn Fn(OpenStage),
) -> Result<OpenedPullRequest> {
    let number = key.number();
    stage(OpenStage::LookingUp);
    let mut lookup = provider
        .fetch_by_number(number)
        .map_err(|e| {
            CoreError::PullRequest(format!(
                "Cannot look up PR #{number} in {repo_name}: {}",
                without_error_prefix(&e)
            ))
        })?
        .ok_or_else(|| {
            CoreError::PullRequest(format!(
                "PR #{number} was not found in {repo_name}. Check the number. If the repository \
                 is private, sign in first: run `gh auth login`, or set GITHUB_TOKEN to a token \
                 that can read it."
            ))
        })?;

    // The session exists before the refs do, so another GlintDiff pruning at this moment sees
    // a pull request that is in use.
    let session = store.ensure_session(&key.review_name(), None, None)?;

    stage(OpenStage::Fetching);
    let fetched = fetch_pull_request(git, key, &lookup, cancel, FETCH_TIMEOUT)?;
    lookup.info = store.upsert_pr_cache(session.id, &lookup.info)?;
    // Pruning is housekeeping: a failure must not stop the review that was just fetched.
    let _ = prune_stale_refs(git, store, key, Utc::now());

    let mut notices = Vec::new();
    match lookup.info.state.as_str() {
        "merged" => notices.push("already merged".to_string()),
        "closed" => notices.push("closed without being merged".to_string()),
        _ => {}
    }
    if !fetched.base_fetched {
        notices.push(format!(
            "its base '{}' could not be fetched, so it is compared with the closest local \
             base branch (choose one with --base)",
            lookup.info.base_ref
        ));
    }

    Ok(OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: lookup.info,
        head_oid: fetched.head_oid,
        head_in_fork: lookup.head_in_fork,
        notices,
    })
}

/// What the indicator says about a fetch of `reference` whose thread it cannot ask (a scene,
/// a test, a frame before the thread has said anything): at its first step that asks the
/// host, or plainly fetching when `reference` does not parse.
pub fn fetch_activity(reference: &str) -> Activity {
    match reference.parse::<PullRequestRef>() {
        Ok(parsed) => OpenStage::LookingUp.activity(&parsed),
        Err(_) => Activity::fetching_pull_request(reference),
    }
}

/// A pull request being opened on a background thread, for the "Open pull request" prompt of
/// both frontends: the UI stays responsive, polls for the result, and can cancel.
pub struct PullRequestOpening {
    reference: PullRequestRef,
    cancel: Arc<AtomicBool>,
    /// The [`OpenStage`] the thread is at.
    stage: Arc<AtomicU8>,
    /// Called on each new stage and once the result is sent, so a window that draws only on
    /// demand shows the step as it changes.
    notify: Arc<Mutex<Option<crate::worker::WorkerNotify>>>,
    result: mpsc::Receiver<Result<OpenedPullRequest>>,
}

impl PullRequestOpening {
    /// Starts [`open_pull_request`] for `reference` in the repository at `repo_path`.
    pub fn start(repo_path: &Path, reference: PullRequestRef, config: &AppConfig) -> Self {
        let (path, config) = (repo_path.to_path_buf(), config.clone());
        let wanted = reference.clone();
        Self::run_staged(reference, OpenStage::Preparing, move |cancel, step| {
            open_pull_request_with(&path, &wanted, &config, cancel, step)
        })
    }

    /// Runs `open`, which opens `reference`, on a background thread. It is handed the flag
    /// that [`Self::cancel`] sets. For a caller that opens the pull request in its own way:
    /// [`Self::start`] is [`Self::run_staged`] with [`open_pull_request`]. The opening says it
    /// is looking the pull request up throughout.
    pub fn run(
        reference: PullRequestRef,
        open: impl FnOnce(&AtomicBool) -> Result<OpenedPullRequest> + Send + 'static,
    ) -> Self {
        Self::run_staged(reference, OpenStage::LookingUp, move |cancel, _| {
            open(cancel)
        })
    }

    /// [`Self::run`] for an `open` that also says each [`OpenStage`] it comes to, starting at
    /// `first`. A new stage wakes the caller (see [`Self::set_notify`]).
    pub fn run_staged(
        reference: PullRequestRef,
        first: OpenStage,
        open: impl FnOnce(&AtomicBool, &dyn Fn(OpenStage)) -> Result<OpenedPullRequest> + Send + 'static,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(AtomicU8::new(first as u8));
        let notify: Arc<Mutex<Option<crate::worker::WorkerNotify>>> = Arc::default();
        let (tx, result) = mpsc::channel();
        let (thread_cancel, at, wake) =
            (Arc::clone(&cancel), Arc::clone(&stage), Arc::clone(&notify));
        thread::Builder::new()
            .name("glintdiff-open-pr".to_string())
            .spawn(move || {
                let step = |next: OpenStage| {
                    if at.swap(next as u8, Ordering::Relaxed) != next as u8 {
                        call(&wake);
                    }
                };
                let _ = tx.send(open(&thread_cancel, &step));
                call(&wake);
            })
            .expect("spawn the pull request thread");
        Self {
            reference,
            cancel,
            stage,
            notify,
            result,
        }
    }

    /// Wakes the caller through `notify` on each new stage and once the result is there.
    pub fn set_notify(&self, notify: crate::worker::WorkerNotify) {
        if let Ok(mut slot) = self.notify.lock() {
            *slot = Some(notify);
        }
    }

    /// The pull request being opened.
    pub fn reference(&self) -> &PullRequestRef {
        &self.reference
    }

    /// The step the opening is at.
    pub fn stage(&self) -> OpenStage {
        OpenStage::from_u8(self.stage.load(Ordering::Relaxed))
    }

    /// What the indicator says about this opening now.
    pub fn activity(&self) -> Activity {
        self.stage().activity(&self.reference)
    }

    /// Stops the fetch. The result that follows is the cancellation error.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// The outcome once it is there; `None` while the pull request is still being opened.
    pub fn poll(&self) -> Option<Result<OpenedPullRequest>> {
        match self.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(CoreError::PullRequest(format!(
                "Opening pull request {} stopped unexpectedly. Try again.",
                self.reference
            )))),
        }
    }
}

/// Calls the waker in `slot`, if one is set.
fn call(slot: &Mutex<Option<crate::worker::WorkerNotify>>) {
    let notify = slot.lock().ok().and_then(|guard| guard.clone());
    if let Some(notify) = notify {
        notify();
    }
}

impl Drop for PullRequestOpening {
    fn drop(&mut self) {
        // Nobody is waiting for the result any more: do not leave a fetch running.
        self.cancel();
    }
}

impl ReviewWorkspace {
    /// The pull request this workspace reviews, when it was opened for one.
    pub fn pull_request_key(&self) -> Option<PullRequestKey> {
        PullRequestKey::from_target(&self.target)
    }

    /// The URL of the remote that hosts what is reviewed: the pull request's remote in a pull
    /// request review, else the repository's primary remote. Read from the configuration as it
    /// is now: a sync and a write go where the remote leads at that moment, so a caller that
    /// checks the address and then uses it asks once.
    pub fn review_remote_url(&self) -> Option<String> {
        self.git
            .current_remote_url(self.pull_request_key().as_ref().map(PullRequestKey::remote))
    }

    /// Looks the reviewed pull request up again, for a sync: its title, state, checks and
    /// review threads are refreshed in the review database.
    ///
    /// A sync never fetches. When the host reports a head other than the one under review, the
    /// returned notice says so; opening the pull request again fetches it. A pull request of
    /// another repository, where the remote leads by now, is an error and changes nothing,
    /// unless its head is the commit under review: then the repository has a new name.
    pub fn sync_pull_request(
        &self,
        key: &PullRequestKey,
        provider: &dyn PullRequestProvider,
    ) -> Result<(PullRequestInfo, Option<String>)> {
        let number = key.number();
        let lookup = provider.fetch_by_number(number)?.ok_or_else(|| {
            CoreError::PullRequest(format!("PR #{number} was not found at its host any more."))
        })?;
        let heads = (lookup.head_sha.as_deref(), self.context.head_oid.as_deref());
        let same_head =
            matches!(heads, (Some(theirs), Some(ours)) if theirs.eq_ignore_ascii_case(ours));
        let stored = self.store.get_pr_cache(self.session.id)?;
        if let Some(why) =
            crate::providers::not_the_fetched_one(stored.as_ref(), &lookup.info, same_head)
        {
            return Err(CoreError::PullRequest(why));
        }
        let info = self.store.upsert_pr_cache(self.session.id, &lookup.info)?;
        let moved = match heads {
            (Some(theirs), Some(_)) if !same_head => Some(format!(
                "PR #{number} has new commits ({}): open it again to fetch them",
                theirs.chars().take(8).collect::<String>()
            )),
            _ => None,
        };
        Ok((info, moved))
    }
}

/// How to name a reviewed pull request to open it again: the URL its host gave for it, when
/// that is a pull request URL. Both frontends put it in the "Open pull request" prompt of a
/// pull request review, so fetching its new commits is opening the prompt and pressing Enter.
pub fn reopen_reference(pull_request: Option<&PullRequestInfo>) -> Option<String> {
    let url = pull_request?.url.trim();
    url.parse::<PullRequestRef>().ok().map(|_| url.to_string())
}

/// An error's message without the `"kind error: "` prefix [`CoreError`] puts in front of it, for
/// use inside a sentence.
fn without_error_prefix(error: &CoreError) -> String {
    match error {
        CoreError::Config(m)
        | CoreError::Provider(m)
        | CoreError::Http(m)
        | CoreError::Mcp(m)
        | CoreError::PullRequest(m) => m.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Fetching
// ---------------------------------------------------------------------------------------------

struct FetchedRefs {
    head_oid: String,
    base_fetched: bool,
}

/// Fetches the pull request's head, and its base when the host named one, into the refs of
/// `key`. A base that cannot be fetched (its branch was deleted) does not fail the fetch.
fn fetch_pull_request(
    git: &GitRepository,
    key: &PullRequestKey,
    lookup: &PullRequestLookup,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<FetchedRefs> {
    let head_spec = format!("+refs/pull/{}/head:{}", key.number(), key.head_ref());
    let base_spec = base_source(lookup).map(|source| format!("+{source}:{}", key.base_ref()));
    // One deadline for everything: a retry gets what the first attempt left.
    let deadline = Instant::now() + timeout;

    let mut base_fetched = false;
    let first = match &base_spec {
        Some(base_spec) => run_fetch(git, key, &[&head_spec, base_spec], cancel, deadline),
        None => run_fetch(git, key, &[&head_spec], cancel, deadline),
    };
    match first {
        Ok(()) => base_fetched = base_spec.is_some(),
        // Only a failure of the fetch itself can be the base's fault. Retry without it.
        Err(FetchFailure::Failed(stderr))
            if base_spec.is_some() && !is_authentication_failure(&stderr) =>
        {
            run_fetch(git, key, &[&head_spec], cancel, deadline)
                .map_err(|failure| failure.into_error(key))?;
        }
        Err(failure) => return Err(failure.into_error(key)),
    }

    if !base_fetched {
        // A base left over from an earlier fetch would describe an older pull request state.
        let _ = git.delete_owned_refs(&[key.base_ref()]);
    }
    let head_oid = git.resolve_commit(&key.head_ref()).ok_or_else(|| {
        CoreError::PullRequest(format!(
            "Fetching PR #{} from the remote '{}' finished, but its head commit is not in the \
             repository afterwards.",
            key.number(),
            key.remote()
        ))
    })?;
    Ok(FetchedRefs {
        head_oid,
        base_fetched,
    })
}

/// What to fetch as the base: the base commit the host reported, else the base branch. Neither
/// is used unless it is safe as part of a refspec.
fn base_source(lookup: &PullRequestLookup) -> Option<String> {
    if let Some(sha) = lookup.base_sha.as_deref()
        && matches!(sha.len(), 40 | 64)
        && sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Some(sha.to_ascii_lowercase());
    }
    let branch = lookup.info.base_ref.as_str();
    let safe = !branch.is_empty()
        && !branch.starts_with('-')
        && !branch.contains(':')
        && gix::validate::reference::name_partial(branch.into()).is_ok();
    safe.then(|| format!("refs/heads/{branch}"))
}

enum FetchFailure {
    GitMissing,
    Cancelled,
    TimedOut,
    /// `git` ran and failed; this is its error output.
    Failed(String),
}

impl FetchFailure {
    fn into_error(self, key: &PullRequestKey) -> CoreError {
        let (number, remote) = (key.number(), key.remote());
        let message = match self {
            Self::GitMissing => format!(
                "Fetching PR #{number} needs the `git` command, and it was not found on PATH. \
                 Install Git and try again."
            ),
            Self::Cancelled => format!("Fetching PR #{number} was cancelled."),
            Self::TimedOut => format!(
                "Fetching PR #{number} from the remote '{remote}' did not finish within {} \
                 seconds and was stopped. Check the network connection and try again.",
                FETCH_TIMEOUT.as_secs()
            ),
            Self::Failed(stderr) if is_authentication_failure(&stderr) => format!(
                "Git could not sign in to the remote '{remote}' to fetch PR #{number}. GlintDiff \
                 never asks for a password while fetching, so the credentials must already work: \
                 check that `git fetch {remote}` succeeds in a terminal (for HTTPS remotes, \
                 `gh auth setup-git` makes Git use your GitHub login). Git said: {}",
                last_lines(&stderr)
            ),
            Self::Failed(stderr) if stderr.contains("unknown option") => format!(
                "Fetching PR #{number} needs Git 2.29 or newer; the installed `git` is older. \
                 Git said: {}",
                last_lines(&stderr)
            ),
            Self::Failed(stderr) if stderr.contains("couldn't find remote ref") => format!(
                "The remote '{remote}' does not publish PR #{number} as refs/pull/{number}/head, \
                 so it cannot be fetched. Git said: {}",
                last_lines(&stderr)
            ),
            Self::Failed(stderr) => format!(
                "Fetching PR #{number} from the remote '{remote}' failed. Git said: {}",
                last_lines(&stderr)
            ),
        };
        CoreError::PullRequest(message)
    }
}

fn is_authentication_failure(stderr: &str) -> bool {
    let text = stderr.to_ascii_lowercase();
    [
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        // The SSH refusal, "Permission denied (publickey).": a bare "Permission denied" is also
        // what a ref that cannot be written locally says.
        "permission denied (",
        "host key verification failed",
        "repository not found",
        "returned error: 401",
        "returned error: 403",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// The last few lines of `git`'s error output, on one line, without credentials.
fn last_lines(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = &lines[lines.len().saturating_sub(5)..];
    if tail.is_empty() {
        return "(no error output)".to_string();
    }
    redact_credentials(&tail.join(" | "))
}

/// Replaces the `user:password@` of every URL in `text`. A remote URL can carry a token, and
/// Git may quote the URL in an error.
fn redact_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("://") {
        let (before, after) = rest.split_at(idx + 3);
        out.push_str(before);
        let end = after
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(after.len());
        let authority = &after[..end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str("***@");
                out.push_str(&authority[at + 1..]);
            }
            None => out.push_str(authority),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Runs `git fetch` for `refspecs` from the remote of `key`.
///
/// The options keep the fetch to what was asked for: `--refmap=` stops Git from also updating
/// the remote-tracking branches the refspecs happen to cover, `--no-tags` stops it from
/// following tags, `--no-write-fetch-head` leaves `FETCH_HEAD` alone, and `--no-prune` keeps a
/// `fetch.prune` setting from deleting anything. The remote and the refspecs come after `--`,
/// as separate arguments, and no shell is involved.
fn run_fetch(
    git: &GitRepository,
    key: &PullRequestKey,
    refspecs: &[&String],
    cancel: &AtomicBool,
    deadline: Instant,
) -> std::result::Result<(), FetchFailure> {
    // Nothing is started for a fetch that was already stopped.
    if cancel.load(Ordering::Relaxed) {
        return Err(FetchFailure::Cancelled);
    }
    let mut command = Command::new("git");
    command
        .current_dir(git.workdir())
        .args([
            "-c",
            "core.askPass=",
            "fetch",
            "--refmap=",
            "--no-prune",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--no-recurse-submodules",
            "--quiet",
            "--",
        ])
        .arg(key.remote())
        .args(refspecs.iter().map(|spec| spec.as_str()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // Never wait for a person: no terminal prompt, no credential dialog, no askpass helper.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        // Error output is matched against English messages.
        .env("LC_ALL", "C")
        // The repository is the one that was discovered, whatever the environment says.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    if let Some(ssh) = non_interactive_ssh_command(git) {
        command.env("GIT_SSH_COMMAND", ssh);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(FetchFailure::GitMissing);
        }
        Err(e) => return Err(FetchFailure::Failed(format!("could not start git: {e}"))),
    };

    // Error output is collected on a thread so a full pipe never stalls Git. It is shared
    // rather than returned, because a helper Git started can keep the pipe open after Git
    // itself has gone.
    let collected = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    if let Some(mut stderr) = child.stderr.take() {
        let sink = Arc::clone(&collected);
        thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut buf) = sink.lock()
                    && buf.len() < MAX_STDERR_BYTES
                {
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
            let _ = done_tx.send(());
        });
    }

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err(FetchFailure::Failed(format!("could not wait for git: {e}"))),
        }
        let stop = if cancel.load(Ordering::Relaxed) {
            Some(FetchFailure::Cancelled)
        } else if Instant::now() >= deadline {
            Some(FetchFailure::TimedOut)
        } else {
            None
        };
        if let Some(failure) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failure);
        }
        thread::sleep(Duration::from_millis(20));
    };

    if status.success() {
        return Ok(());
    }
    let _ = done_rx.recv_timeout(Duration::from_millis(500));
    let stderr = collected
        .lock()
        .map(|buf| String::from_utf8_lossy(&buf).into_owned())
        .unwrap_or_default();
    Err(FetchFailure::Failed(stderr))
}

/// The SSH command to fetch with so that OpenSSH fails instead of asking for a passphrase or a
/// host key confirmation. `None` leaves the user's SSH program alone when it is not OpenSSH.
fn non_interactive_ssh_command(git: &GitRepository) -> Option<String> {
    let configured = std::env::var("GIT_SSH_COMMAND")
        .ok()
        .or_else(|| git.config_string("core.sshCommand"));
    batch_mode_ssh_command(std::env::var_os("GIT_SSH").is_some(), configured.as_deref())
}

/// [`non_interactive_ssh_command`] for what the environment and the Git configuration say:
/// whether `GIT_SSH` names an SSH program, and the configured SSH command, if any.
fn batch_mode_ssh_command(git_ssh_set: bool, configured: Option<&str>) -> Option<String> {
    if git_ssh_set {
        return None;
    }
    let command = configured
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .unwrap_or("ssh");
    let program = command.split_whitespace().next()?;
    let name = Path::new(program).file_name()?.to_str()?;
    matches!(name, "ssh" | "ssh.exe").then(|| format!("{command} -o BatchMode=yes"))
}

// ---------------------------------------------------------------------------------------------
// Pruning
// ---------------------------------------------------------------------------------------------

/// Deletes the refs of pull requests that have not been opened for [`PRUNE_AFTER_DAYS`], and of
/// pull requests with no review session at all. `keep` is the pull request being opened.
///
/// Only refs under `refs/glintdiff/pr/` are ever deleted. Review state (statuses, comments, the
/// cached pull request) stays in the database, and opening the pull request again fetches it
/// again. Returns the names of the deleted refs.
pub fn prune_stale_refs(
    git: &GitRepository,
    store: &ReviewStore,
    keep: &PullRequestKey,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    debug_assert!(PR_REF_NAMESPACE.starts_with(OWNED_REF_NAMESPACE));
    let cutoff = now - chrono::Duration::days(PRUNE_AFTER_DAYS);
    let mut stale = Vec::new();
    for name in git.ref_names_under(PR_REF_NAMESPACE)? {
        let in_use = match PullRequestKey::from_ref_name(&name) {
            Some(key) if &key == keep => true,
            Some(key) => store
                .get_session_by_branch(&key.review_name())?
                .is_some_and(|session| session.updated_at >= cutoff),
            // Not a ref this module writes: leave it for whoever made it.
            None => true,
        };
        if !in_use {
            stale.push(name);
        }
    }
    git.delete_owned_refs(&stale)?;
    Ok(stale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_opening_says_each_new_step_and_wakes_its_caller() {
        use std::sync::atomic::AtomicUsize;
        let (go, gate) = mpsc::channel::<()>();
        let opening = PullRequestOpening::run_staged(
            parse("acme/app#7"),
            OpenStage::Preparing,
            move |_, step| {
                let _ = gate.recv();
                step(OpenStage::LookingUp);
                step(OpenStage::LookingUp);
                step(OpenStage::Fetching);
                let _ = gate.recv();
                Err(CoreError::PullRequest("offline".to_string()))
            },
        );
        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&wakes);
        opening.set_notify(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(opening.stage(), OpenStage::Preparing);
        assert_eq!(
            opening.activity().text(),
            "Preparing to open pull request acme/app#7…"
        );
        go.send(()).unwrap();
        let wait_for = |n: usize| {
            let started = std::time::Instant::now();
            while wakes.load(Ordering::SeqCst) < n {
                assert!(started.elapsed() < std::time::Duration::from_secs(10));
                thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        // Two new steps; the repeated one wakes nobody.
        wait_for(2);
        assert_eq!(opening.stage(), OpenStage::Fetching);
        go.send(()).unwrap();
        wait_for(3);
        assert!(opening.poll().is_some_and(|outcome| outcome.is_err()));
        assert_eq!(wakes.load(Ordering::SeqCst), 3);
    }

    fn parse(text: &str) -> PullRequestRef {
        text.parse()
            .unwrap_or_else(|e| panic!("{text} should parse: {e}"))
    }

    fn hosted(host: Option<&str>, owner: &str, repo: &str, number: u64) -> PullRequestRef {
        PullRequestRef {
            repo: Some(PullRequestRepo {
                host: host.map(str::to_string),
                owner: owner.into(),
                repo: repo.into(),
            }),
            number,
        }
    }

    #[test]
    fn parses_numbers() {
        for text in ["123", "#123", "  123 ", " #123", "0123"] {
            assert_eq!(
                parse(text),
                PullRequestRef {
                    repo: None,
                    number: 123
                },
                "{text}"
            );
        }
    }

    #[test]
    fn parses_owner_repo_and_number() {
        assert_eq!(
            parse("niklasfp/glintdiff#39"),
            hosted(None, "niklasfp", "glintdiff", 39)
        );
        assert_eq!(
            parse("my-org/my.repo_2#7"),
            hosted(None, "my-org", "my.repo_2", 7)
        );
    }

    #[test]
    fn parses_urls_with_trailing_segments_query_and_fragment() {
        let expected = hosted(Some("github.com"), "niklasfp", "glintdiff", 45);
        for text in [
            "https://github.com/niklasfp/glintdiff/pull/45",
            "https://github.com/niklasfp/glintdiff/pull/45/",
            "https://github.com/niklasfp/glintdiff/pull/45/files",
            "https://github.com/niklasfp/glintdiff/pull/45/changes",
            "https://github.com/niklasfp/glintdiff/pull/45/commits/0fba5a84f7cc9b6e",
            "https://github.com/niklasfp/glintdiff/pull/45/files?diff=split&w=1",
            "https://github.com/niklasfp/glintdiff/pull/45#discussion_r123",
            "https://github.com/niklasfp/glintdiff/pull/45/files#diff-abc",
            "HTTPS://GitHub.com/niklasfp/glintdiff/pull/45",
            "http://github.com/niklasfp/glintdiff/pull/45",
            "github.com/niklasfp/glintdiff/pull/45/files",
        ] {
            assert_eq!(parse(text), expected, "{text}");
        }
    }

    #[test]
    fn parses_github_enterprise_urls() {
        assert_eq!(
            parse("https://github.corp.example.com/platform/billing/pull/1204/files"),
            hosted(Some("github.corp.example.com"), "platform", "billing", 1204)
        );
        // A port and a user name are not part of the host.
        assert_eq!(
            parse("https://me@ghe.example.com:8443/platform/billing/pull/3"),
            hosted(Some("ghe.example.com"), "platform", "billing", 3)
        );
    }

    #[test]
    fn rejects_what_is_not_a_pull_request() {
        for text in [
            "",
            "   ",
            "#",
            "0",
            "#0",
            "-5",
            "12a",
            "abc",
            "feature/branch",
            "owner/repo",
            "owner/repo#",
            "owner/repo#x",
            "owner#5",
            "a/b/c#5",
            "owner/re po#5",
            "https://github.com/niklasfp/glintdiff",
            "https://github.com/niklasfp/glintdiff/issues/39",
            "https://github.com/niklasfp/glintdiff/pull/",
            "https://github.com/niklasfp/glintdiff/pull/abc",
            "https://github.com/pull/5",
            "99999999999999999999999",
        ] {
            let err = text.parse::<PullRequestRef>().unwrap_err();
            let message = err.to_string();
            assert!(
                message.contains("is not a pull request") && message.contains("owner/repo#123"),
                "{text}: {message}"
            );
        }
    }

    #[test]
    fn a_reference_prints_in_the_form_it_was_given() {
        for text in [
            "#12",
            "acme/app#12",
            "https://github.corp.example.com/acme/app/pull/12",
        ] {
            assert_eq!(parse(text).to_string(), text);
        }
        assert_eq!(parse("12").to_string(), "#12");
    }

    fn remote(name: &str, url: &str) -> HostedRemote {
        HostedRemote {
            name: name.into(),
            url: url.into(),
            repo: parse_github_remote(url).expect("hosted url"),
        }
    }

    fn two_remotes() -> Vec<HostedRemote> {
        vec![
            remote("origin", "git@github.com:me/app.git"),
            remote("upstream", "https://github.com/acme/app.git"),
        ]
    }

    /// A repository in `root/name` with `remotes` as `(name, url)`.
    fn repository_with_remotes(root: &Path, name: &str, remotes: &[(&str, &str)]) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        for (remote, url) in remotes {
            git(&["remote", "add", remote, url]);
        }
        repo
    }

    #[test]
    fn a_url_finds_the_known_repository_it_belongs_to() {
        let dir = tempfile::tempdir().unwrap();
        let app = repository_with_remotes(
            dir.path(),
            "example-app",
            &[("origin", "git@github.com:acme/example-app.git")],
        );
        let fork = repository_with_remotes(
            dir.path(),
            "platform-fork",
            &[
                ("origin", "https://github.com/me/platform.git"),
                ("upstream", "https://github.com/acme/platform.git"),
            ],
        );
        let platform = repository_with_remotes(
            dir.path(),
            "platform",
            &[("origin", "https://github.com/acme/platform.git")],
        );
        let no_remote = repository_with_remotes(dir.path(), "scratch", &[]);
        let gone = dir.path().join("gone");
        let known = [gone, no_remote, app.clone(), fork.clone(), platform.clone()];

        let find = |text: &str| repository_for(&parse(text), &known, None);
        assert_eq!(
            find("https://github.com/acme/example-app/pull/12"),
            Some(app.clone())
        );
        assert_eq!(find("ACME/Example-App#12"), Some(app));
        // Any remote counts, and the first repository in the list that has one wins.
        assert_eq!(
            find("https://github.com/acme/platform/pull/3/files"),
            Some(fork.clone())
        );
        let most_recent_first = [platform.clone(), fork.clone()];
        assert_eq!(
            repository_for(&parse("acme/platform#3"), &most_recent_first, None),
            Some(platform)
        );
        assert_eq!(find("me/platform#3"), Some(fork));

        // Another repository, or the same one on another host: none of them.
        assert_eq!(find("https://github.com/acme/other/pull/1"), None);
        assert_eq!(
            find("https://git.example.com/acme/example-app/pull/1"),
            None
        );
        // A host that `[github] host` stands in for (an SSH alias in the remote URL).
        assert!(
            repository_for(
                &parse("https://git.example.com/acme/example-app/pull/1"),
                &known,
                Some("git.example.com"),
            )
            .is_some()
        );
        // A number names no repository: none is picked for it.
        assert_eq!(find("12"), None);

        // A plain subfolder inside another repository must not match the parent's remote.
        let nested = dir.path().join("example-app").join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            repository_for(
                &parse("https://github.com/acme/example-app/pull/12"),
                &[nested],
                None
            ),
            None
        );
    }

    #[test]
    fn a_search_answers_once_from_its_thread() {
        let dir = tempfile::tempdir().unwrap();
        let app = repository_with_remotes(
            dir.path(),
            "example-app",
            &[("origin", "https://github.com/acme/example-app.git")],
        );
        let config = AppConfig::default();
        let search = RepositorySearch::start(
            parse("acme/example-app#12"),
            vec![app.clone()],
            &config,
            None,
        );
        assert_eq!(search.reference(), &parse("acme/example-app#12"));
        assert_eq!(search.wait(), Some(app.clone()));

        let search = RepositorySearch::start(parse("acme/other#1"), vec![app], &config, None);
        let answer = loop {
            if let Some(answer) = search.poll() {
                break answer;
            }
            thread::yield_now();
        };
        assert_eq!(answer, None);
    }

    #[test]
    fn an_unknown_repository_is_named_with_what_to_do() {
        let message =
            unknown_repository_message(&parse("https://github.com/acme/platform/pull/12"));
        assert!(
            message.contains("belongs to github.com/acme/platform"),
            "{message}"
        );
        assert!(message.contains("open a clone of"), "{message}");
        let message = unknown_repository_message(&parse("12"));
        assert!(message.contains("a number needs a repository"), "{message}");
    }

    #[test]
    fn a_number_belongs_to_the_first_remote() {
        let remotes = two_remotes();
        assert_eq!(
            match_remote(&parse("7"), &remotes, None).unwrap().name,
            "origin"
        );
    }

    #[test]
    fn a_named_repository_picks_the_remote_that_points_to_it() {
        let remotes = two_remotes();
        for text in [
            "acme/app#7",
            "ACME/App#7",
            "https://github.com/acme/app/pull/7/files",
        ] {
            assert_eq!(
                match_remote(&parse(text), &remotes, None).unwrap().name,
                "upstream",
                "{text}"
            );
        }
        assert_eq!(
            match_remote(&parse("me/app#7"), &remotes, None)
                .unwrap()
                .name,
            "origin"
        );
    }

    #[test]
    fn another_repository_is_rejected_naming_both() {
        let remotes = two_remotes();
        let err = match_remote(
            &parse("https://github.com/acme/other/pull/7"),
            &remotes,
            None,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            err,
            "Pull request https://github.com/acme/other/pull/7 belongs to github.com/acme/other, \
             but this repository is github.com/me/app (remote 'origin'), github.com/acme/app \
             (remote 'upstream'). Open it from a clone of github.com/acme/other, or add that \
             repository as a Git remote here."
        );
    }

    #[test]
    fn the_same_repository_on_another_host_is_rejected() {
        let remotes = two_remotes();
        let reference = parse("https://ghe.example.com/acme/app/pull/7");
        let err = match_remote(&reference, &remotes, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("belongs to ghe.example.com/acme/app"), "{err}");
        // The `[github] host` setting names the real host of a remote behind an SSH alias.
        assert_eq!(
            match_remote(&reference, &remotes, Some("ghe.example.com"))
                .unwrap()
                .name,
            "upstream"
        );
    }

    #[test]
    fn no_hosted_remote_is_an_error_that_says_what_to_do() {
        let err = match_remote(&parse("7"), &[], None)
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("Cannot open pull request #7: this repository has no remote"),
            "{err}"
        );
    }

    #[test]
    fn ref_names_round_trip() {
        let key = PullRequestKey::new("origin", 123).unwrap();
        assert_eq!(key.head_ref(), "refs/glintdiff/pr/origin/123/head");
        assert_eq!(key.base_ref(), "refs/glintdiff/pr/origin/123/base");
        assert_eq!(
            PullRequestKey::from_head_ref(&key.head_ref()),
            Some(key.clone())
        );
        assert_eq!(
            PullRequestKey::from_ref_name(&key.base_ref()),
            Some(key.clone())
        );
        assert_eq!(PullRequestKey::from_head_ref(&key.base_ref()), None);
        assert_eq!(PullRequestKey::from_target(&key.target()), Some(key));

        // A remote name may contain a slash.
        let nested = PullRequestKey::new("team/fork", 4).unwrap();
        assert_eq!(
            PullRequestKey::from_head_ref(&nested.head_ref()),
            Some(nested)
        );

        for name in [
            "refs/heads/main",
            "refs/glintdiff/pr/origin/head",
            "refs/glintdiff/pr/origin/x/head",
            "refs/glintdiff/pr/origin/0/head",
            "refs/glintdiff/pr/origin/5/other",
            "refs/glintdiff/pr/5/head",
        ] {
            assert_eq!(PullRequestKey::from_ref_name(name), None, "{name}");
        }
        assert_eq!(
            PullRequestKey::from_target(&DiffTarget::Range {
                base: "main".into(),
                head: "feature".into(),
                name: None,
                part: crate::review_scope::RangePart::All,
            }),
            None
        );
    }

    #[test]
    fn a_remote_name_that_could_be_an_option_or_a_bad_ref_is_refused() {
        for name in [
            "",
            "-upload-pack=x",
            "--all",
            "a b",
            "a\tb",
            "a..b",
            "a:b",
            "a~b",
        ] {
            let err = PullRequestKey::new(name, 1).unwrap_err().to_string();
            assert!(err.contains("cannot be used to fetch"), "{name:?}: {err}");
        }
        assert!(PullRequestKey::new("origin", 0).is_err());
    }

    #[test]
    fn a_comparison_is_named_by_its_branch_but_kept_by_its_session_name() {
        let mut comparison = RepoContext {
            workdir: "/work".into(),
            git_dir: "/work/.git".into(),
            git_common_dir: "/work/.git".into(),
            branch_name: "feat/PROJ-7-login (worktree PROJ-9-old)".into(),
            head_branch: Some("feat/PROJ-7-login".into()),
            head_oid: None,
            base_ref: "main".into(),
            base_oid: None,
            merge_base_oid: None,
            on_base_branch: false,
            commits: Vec::new(),
            commits_cut: false,
            part: crate::review_scope::ResolvedPart::All,
        };
        assert_eq!(review_branch(&comparison, None), "feat/PROJ-7-login");
        assert_eq!(review_title(&comparison, None), "feat/PROJ-7-login");
        assert_eq!(review_phrase(&comparison), "branch `feat/PROJ-7-login`");

        // A detached comparison keeps the label its glance is looked up by.
        comparison.branch_name = "HEAD@deadbeef (worktree old-experiment)".into();
        comparison.head_branch = Some("HEAD@deadbeef".into());
        assert_eq!(review_branch(&comparison, None), "HEAD@deadbeef");
        assert_eq!(review_phrase(&comparison), "branch `HEAD@deadbeef`");
        comparison.head_branch = Some("tag v1.4".into());
        assert_eq!(review_phrase(&comparison), "tag `v1.4`");
    }

    #[test]
    fn a_detached_comparison_has_no_pull_request_and_a_fetched_one_has() {
        let mut ctx = RepoContext {
            workdir: "/work".into(),
            git_dir: "/work/.git".into(),
            git_common_dir: "/work/.git".into(),
            branch_name: "HEAD@deadbeef (worktree old-experiment)".into(),
            head_branch: Some("HEAD@deadbeef".into()),
            head_oid: None,
            base_ref: "main".into(),
            base_oid: None,
            merge_base_oid: None,
            on_base_branch: false,
            commits: Vec::new(),
            commits_cut: false,
            part: crate::review_scope::ResolvedPart::All,
        };
        let range = |head: &str| DiffTarget::Range {
            base: "main".into(),
            head: head.into(),
            name: None,
            part: crate::review_scope::RangePart::All,
        };
        let why = without_pull_request(&ctx, &range(&"deadbeef".repeat(5))).unwrap();
        assert!(why.contains("`HEAD@deadbeef`"), "{why}");
        // The checked-out branch is asked for as it always was.
        assert_eq!(without_pull_request(&ctx, &DiffTarget::default()), None);

        ctx.head_branch = None;
        let fetched = PullRequestKey::new("origin", 7).unwrap().target();
        assert_eq!(without_pull_request(&ctx, &fetched), None);
        ctx.head_branch = Some("feat/x".into());
        for head in ["feat/x", "refs/heads/feat/x"] {
            assert_eq!(without_pull_request(&ctx, &range(head)), None, "{head}");
        }
        assert!(without_pull_request(&ctx, &range("refs/remotes/feat/x")).is_some());
    }

    #[test]
    fn the_review_name_is_never_a_branch_name() {
        let key = PullRequestKey::new("origin", 123).unwrap();
        let name = key.review_name();
        assert_eq!(name, "PR #123 (origin)");
        // A space makes it invalid as a ref name, so no branch can share the session.
        assert!(gix::validate::reference::name_partial(name.as_str().into()).is_err());
        assert_eq!(PullRequestKey::from_review_name(&name), Some(key));
        let nested = PullRequestKey::new("team/fork", 4).unwrap();
        assert_eq!(
            PullRequestKey::from_review_name(&nested.review_name()),
            Some(nested)
        );
        for branch in [
            "main",
            "PR-123",
            "feat/PR#123",
            "PR #x (origin)",
            "PR #0 (origin)",
        ] {
            assert_eq!(PullRequestKey::from_review_name(branch), None, "{branch}");
        }
    }

    #[test]
    fn a_pull_request_review_is_never_shown_or_exported_as_a_branch() {
        let context = |name: &str| RepoContext {
            workdir: "/work".into(),
            git_dir: "/work/.git".into(),
            git_common_dir: "/work/.git".into(),
            branch_name: name.into(),
            head_branch: None,
            head_oid: None,
            base_ref: "main".into(),
            base_oid: None,
            merge_base_oid: None,
            on_base_branch: false,
            commits: Vec::new(),
            commits_cut: false,
            part: crate::review_scope::ResolvedPart::All,
        };
        let pr = PullRequestInfo {
            provider: "github".into(),
            number: 123,
            url: "https://github.com/acme/app/pull/123".into(),
            title: "Fix login".into(),
            body: String::new(),
            base_ref: "main".into(),
            head_ref: "feat/PROJ-7-login".into(),
            state: "open".into(),
            checks: Vec::new(),
            threads: Vec::new(),
            fetched_at: Utc::now(),
            ..Default::default()
        };

        // A branch review is its branch, with or without a pull request.
        let branch = context("feat/x");
        assert_eq!(review_branch(&branch, None), "feat/x");
        assert_eq!(review_branch(&branch, Some(&pr)), "feat/x");
        assert_eq!(review_title(&branch, Some(&pr)), "feat/x");
        assert_eq!(review_phrase(&branch), "branch `feat/x`");

        // A pull request review is its head branch, never its own name.
        let review = context("PR #123 (origin)");
        assert_eq!(review_branch(&review, Some(&pr)), "feat/PROJ-7-login");
        assert_eq!(review_branch(&review, None), "");
        assert_eq!(review_title(&review, Some(&pr)), "feat/PROJ-7-login");
        assert_eq!(review_title(&review, None), "PR #123 (origin)");
        assert_eq!(review_phrase(&review), "pull request #123");
    }

    #[test]
    fn base_source_prefers_the_commit_and_refuses_unsafe_names() {
        let lookup = |base_sha: Option<&str>, base_ref: &str| PullRequestLookup {
            info: PullRequestInfo {
                provider: "github".into(),
                number: 1,
                url: String::new(),
                title: String::new(),
                body: String::new(),
                base_ref: base_ref.into(),
                head_ref: "feature".into(),
                state: "open".into(),
                checks: Vec::new(),
                threads: Vec::new(),
                fetched_at: Utc::now(),
                ..Default::default()
            },
            head_sha: None,
            base_sha: base_sha.map(str::to_string),
            head_in_fork: false,
        };
        let sha = "0FBA5A84F7CC9B6ED0A8A6E9088DCC9566055F6D";
        assert_eq!(
            base_source(&lookup(Some(sha), "main")),
            Some(sha.to_ascii_lowercase())
        );
        assert_eq!(
            base_source(&lookup(None, "release/2.0")).as_deref(),
            Some("refs/heads/release/2.0")
        );
        // Not a commit ID: fall back to the branch.
        assert_eq!(
            base_source(&lookup(Some("--upload-pack=x"), "main")).as_deref(),
            Some("refs/heads/main")
        );
        for branch in ["", "-x", "a:b", "a b", "a..b"] {
            assert_eq!(base_source(&lookup(None, branch)), None, "{branch:?}");
        }
    }

    #[test]
    fn credentials_in_urls_are_redacted() {
        assert_eq!(
            redact_credentials(
                "fatal: unable to access 'https://me:ghp_secret@github.com/acme/app.git/': 403"
            ),
            "fatal: unable to access 'https://***@github.com/acme/app.git/': 403"
        );
        assert_eq!(
            redact_credentials("ssh://git@host/x and https://host/y"),
            "ssh://***@host/x and https://host/y"
        );
        assert_eq!(redact_credentials("no url here"), "no url here");
    }

    #[test]
    fn openssh_is_told_not_to_prompt_and_other_ssh_programs_are_left_alone() {
        // Nothing configured: plain `ssh`.
        assert_eq!(
            batch_mode_ssh_command(false, None).as_deref(),
            Some("ssh -o BatchMode=yes")
        );
        assert_eq!(
            batch_mode_ssh_command(false, Some("  ")).as_deref(),
            Some("ssh -o BatchMode=yes")
        );
        // The user's own OpenSSH command line is kept and extended.
        assert_eq!(
            batch_mode_ssh_command(false, Some("/usr/bin/ssh -i ~/.ssh/work")).as_deref(),
            Some("/usr/bin/ssh -i ~/.ssh/work -o BatchMode=yes")
        );
        // Another program may not know the option, and `GIT_SSH` names a program, not a
        // command line: both are left as they are.
        assert_eq!(batch_mode_ssh_command(false, Some("plink -batch")), None);
        assert_eq!(batch_mode_ssh_command(true, None), None);
    }

    #[test]
    fn authentication_failures_are_recognised() {
        for stderr in [
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            "remote: Repository not found.\nfatal: repository 'https://github.com/a/b/' not found",
            "git@github.com: Permission denied (publickey).",
            "fatal: Authentication failed for 'https://github.com/a/b/'",
            "Host key verification failed.",
        ] {
            assert!(is_authentication_failure(stderr), "{stderr}");
        }
        assert!(!is_authentication_failure(
            "fatal: couldn't find remote ref refs/heads/gone"
        ));
        // A ref that cannot be written locally is not a sign-in problem.
        assert!(!is_authentication_failure(
            "error: cannot lock ref 'refs/glintdiff/pr/origin/7/head': Unable to create \
             '.git/refs/glintdiff/pr/origin/7/head.lock': Permission denied"
        ));
    }
}
