//! The details of one listed pull request, read from its host alone: no clone, no fetch, no
//! checkout. Both apps show them next to the queue's rows.
//!
//! - [`PullRequestDetail`] is what one request to the host adds to a [`QueueRow`]: the title
//!   and description, the head branch, the state, the issues it closes, the latest review of
//!   each reviewer and the checks of its head commit. A fact the host refused to give is
//!   `Unknown`, never "none".
//! - [`PreparedDetail`] is that answer made ready to show, once, on the fetch thread: the
//!   description through [`Description::prepare`], the linked issues through the
//!   [`LinkResolver`] of the pull request's repository with the issue link patterns for all
//!   repositories, and every text from the host made one plain line.
//! - [`DetailCache`] keeps them in memory, per pull request, with the request on its way and a
//!   failure, and says when a row must be asked about: nothing was read, or it was read
//!   before the row last changed, and no request is on its way and no failure is waiting for
//!   its retry time. A failure that says the host will not answer for now holds every row of
//!   that host until then.
//! - [`DetailFetch`] asks on a thread of its own, one pull request at a time, always the one
//!   asked for last, and answers every request exactly once; the requests it passes over are
//!   answered as [`DetailOutcome::Skipped`].
//! - [`DetailView`] is what both apps draw: the prepared details with the row's own facts,
//!   cheap to build again when the row changes.
//!
//! The fetcher and the cache are the one seam for a shared issue and pull request detail
//! fetcher: they hold no frontend type, and the view is built from a [`PreparedDetail`]
//! whatever filled it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::provider::ReviewQueueProvider;
use super::run::{ProviderSlots, ends_host};
use super::text;
use super::{CiRollup, Known, QueueItemKey, QueueRow, ReviewDecision, Reviewer};
use crate::description::Description;
use crate::error::{CoreError, Result as CoreResult};
use crate::issue_links::{IssueLinks, IssueLinksConfig};
use crate::issues::{IssueLink, IssueState, TrackerDescriptor, TrackerKind};
use crate::link_preview::HostHold;
use crate::providers::ReviewState;
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::providers::github::GitHubRepoRef;
use crate::references::{LinkResolver, collect_references, is_http_url};
use crate::worker::WorkerNotify;

/// Pull requests whose details are kept in memory; the oldest asked about goes first.
pub const DETAIL_CACHE_CAP: usize = 64;

/// How long a failure is kept before the row may be asked about again, unless the host named
/// a later time.
pub const DETAIL_RETRY_AFTER: Duration = Duration::seconds(60);
/// At most this many characters of a host's reason stand in [`DetailView::status_sentence`],
/// which a frontend shows in a part of the details that does not scroll.
pub const MAX_REASON_CHARS: usize = 300;

/// Checks of the head commit listed in the details at most.
pub const MAX_DETAIL_CHECKS: usize = 30;

/// Issues a pull request closes, listed at most.
pub const MAX_CLOSING_ISSUES: usize = 10;

/// Latest reviews listed at most.
pub const MAX_DETAIL_REVIEWS: usize = 30;

/// How one check of the head commit ended, or that it has not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckOutcome {
    Passed,
    Failed,
    Pending,
    /// Skipped or neutral: neither a pass nor a failure.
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

/// What one request to the host adds to a listed pull request, as the host said it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestDetail {
    pub key: QueueItemKey,
    pub title: String,
    pub state: IssueState,
    pub head_ref: String,
    pub base_ref: String,
    /// The description as the host has it: untrusted Markdown, prepared before it is shown.
    pub body: String,
    /// The issues the pull request closes when it is merged, at most [`MAX_CLOSING_ISSUES`].
    pub closing_issues: Known<Vec<IssueLink>>,
    /// At most [`MAX_DETAIL_REVIEWS`].
    pub reviews: Known<Vec<LatestReview>>,
    /// The host's own verdict over every check of the head commit.
    pub checks_state: Known<CiRollup>,
    /// The checks of the head commit, at most [`MAX_DETAIL_CHECKS`].
    pub checks: Known<Vec<CheckLine>>,
    /// How many checks there are in all, more than `checks` holds when it was cut.
    pub checks_total: u32,
    /// The pull request's `updated_at` when it was read: a row updated later is read again.
    pub updated_at: DateTime<Utc>,
    pub fetched_at: DateTime<Utc>,
}

/// One issue the pull request links to, whatever tracker holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedIssue {
    pub display_key: String,
    /// An `http(s)` address, or none.
    pub url: Option<String>,
    pub title: Option<String>,
    pub state: Option<IssueState>,
    /// The tracker's short tag, `GH`, `JIRA`.
    pub badge: String,
    /// "closes", or where the reference was found ("PR title, branch name").
    pub origin: String,
}

/// The details of one pull request made ready to show.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedDetail {
    pub detail: PullRequestDetail,
    pub description: Description,
    /// The issues it closes first, then the references of its title, description and branch,
    /// each once.
    pub linked_issues: Vec<LinkedIssue>,
    /// The checks with their names made one plain line.
    pub check_lines: Vec<CheckLine>,
    /// The patterns the links were made from.
    links: LinkResolver,
}

impl PreparedDetail {
    /// Prepares `detail`, its links made from the patterns of `links`. It parses the
    /// description, so it is done once per answer, off the UI thread, and once more for the
    /// details that are looked at after the patterns changed.
    pub fn prepare(detail: PullRequestDetail, links: &LinkResolver) -> Self {
        let resolver = repository_resolver(links, &detail.key);
        let description = Description::prepare(&detail.body, &resolver);
        let mut linked_issues = closing_issues(&detail);
        add_references(
            &mut linked_issues,
            &resolver,
            &detail.key,
            &detail.head_ref,
            &detail.title,
            Some(&detail.body),
        );
        let check_lines = match &detail.checks {
            Known::Known(lines) => lines
                .iter()
                .map(|line| CheckLine {
                    name: text::one_line(&line.name),
                    outcome: line.outcome,
                })
                .collect(),
            Known::Unknown => Vec::new(),
        };
        Self {
            detail,
            description,
            linked_issues,
            check_lines,
            links: links.clone(),
        }
    }
}

/// A request that failed, and when the row may be asked about again.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailFailure {
    pub error: ProviderError,
    pub retry_at: DateTime<Utc>,
}

/// Where the details of one pull request stand.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetailEntry {
    /// What was read last, kept while a newer answer is on its way or failed.
    pub detail: Option<Arc<PreparedDetail>>,
    /// A request is on its way.
    pub loading: bool,
    /// The last request failed; nothing is asked before its `retry_at`.
    pub failure: Option<DetailFailure>,
    /// The row's `updated_at` that the request on its way was asked for.
    pending_for: Option<DateTime<Utc>>,
    /// The row's `updated_at` that the last answer read was asked for.
    asked_for: Option<DateTime<Utc>>,
    /// When the last answer was read.
    read_at: Option<DateTime<Utc>>,
}

impl DetailEntry {
    fn is_empty(&self) -> bool {
        self.detail.is_none() && !self.loading && self.failure.is_none()
    }
}

/// The details read so far, per pull request, in memory only.
#[derive(Debug, Default)]
pub struct DetailCache {
    entries: HashMap<QueueItemKey, DetailEntry>,
    /// Keys in the order they were last asked about, oldest first.
    order: VecDeque<QueueItemKey>,
    /// Hosts that said they will not answer for now, by lowercase name.
    holds: HashMap<String, DetailFailure>,
    /// Hosts found out of reach here that the link cards are to hear about
    /// ([`Self::take_holds`]).
    shared: Vec<HostHold>,
    /// The issue link patterns for all repositories, which the links of the details are made
    /// from, and the settings they are of.
    links: LinkResolver,
    links_of: IssueLinksConfig,
}

impl DetailCache {
    /// Takes the issue link patterns for all repositories from `config`, for what is read from
    /// now on and for what was read before, the next time it is looked at. No host is asked.
    pub fn use_issue_links(&mut self, config: &IssueLinksConfig) {
        if self.links_of == *config {
            return;
        }
        self.links_of = config.clone();
        let all = IssueLinks {
            all: config.clone(),
            ..IssueLinks::default()
        };
        self.links = LinkResolver::of(&all, None);
    }

    /// The request for the details of `row`, which are on their way from now on.
    pub fn request(&mut self, row: &QueueRow) -> DetailRequest {
        self.mark_loading(row);
        DetailRequest {
            key: row.item.key.clone(),
            node_id: row.item.node_id.clone(),
            links: self.links.clone(),
        }
    }

    /// Makes the links of the details of `key` again when they are of patterns that have
    /// changed since.
    fn follow_links(&mut self, key: &QueueItemKey) {
        if let Some(entry) = self.entries.get_mut(key)
            && let Some(prepared) = &entry.detail
            && prepared.links != self.links
        {
            let again = PreparedDetail::prepare(prepared.detail.clone(), &self.links);
            entry.detail = Some(Arc::new(again));
        }
    }

    pub fn get(&self, key: &QueueItemKey) -> Option<&DetailEntry> {
        self.entries.get(key)
    }

    /// The details of `key`, when they were read.
    pub fn detail(&self, key: &QueueItemKey) -> Option<&Arc<PreparedDetail>> {
        self.entries
            .get(key)
            .and_then(|entry| entry.detail.as_ref())
    }

    /// The details read of the pull request `number` of `repo_path` on `host`. Hosts and
    /// repository paths compare without regard to case.
    pub fn find(&self, host: &str, repo_path: &str, number: u64) -> Option<&PreparedDetail> {
        self.entries.iter().find_map(|(key, entry)| {
            (key.number == number
                && key.host.eq_ignore_ascii_case(host)
                && key.repo_path.eq_ignore_ascii_case(repo_path))
            .then_some(entry.detail.as_deref())
            .flatten()
        })
    }

    /// The pull requests whose details are on their way.
    pub fn loading(&self) -> impl Iterator<Item = &QueueItemKey> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.loading)
            .map(|(key, _)| key)
    }

    /// The hosts found out of reach here since the last call, for the link cards.
    pub fn take_holds(&mut self) -> Vec<HostHold> {
        std::mem::take(&mut self.shared)
    }

    /// Holds back every row of a host the link cards found signed out or out of reach, for
    /// [`DETAIL_RETRY_AFTER`] from `now`; a longer hold already kept stays.
    pub fn hold(&mut self, hold: &HostHold, now: DateTime<Utc>) {
        if HostHold::of(&hold.host, hold.kind).is_none() {
            return;
        }
        let retry_at = now + DETAIL_RETRY_AFTER;
        let host = hold.host.to_ascii_lowercase();
        if self
            .holds
            .get(&host)
            .is_some_and(|held| held.retry_at >= retry_at)
        {
            return;
        }
        let error = ProviderError {
            provider: "github".to_string(),
            host: Some(hold.host.clone()),
            kind: hold.kind,
            retry_at: None,
            message: hold.sentence(),
        };
        self.holds.insert(host, DetailFailure { error, retry_at });
    }

    /// The failure that holds every row of `host` at `now`, if one does.
    pub fn host_hold(&self, host: &str, now: DateTime<Utc>) -> Option<&DetailFailure> {
        self.holds
            .get(&host.to_ascii_lowercase())
            .filter(|hold| hold.retry_at > now)
    }

    /// Whether `row` must be asked about at `now`: nothing is kept for it or what is kept was
    /// read before the row last changed, no request is on its way, no failure of the row
    /// waits for its retry time and no failure holds its host. A row whose answer was still
    /// older than the row it was asked for (the host lags behind its own listing) is asked
    /// again only after [`DETAIL_RETRY_AFTER`].
    pub fn wants(&self, row: &QueueRow, now: DateTime<Utc>) -> bool {
        if self.host_hold(&row.item.key.host, now).is_some() {
            return false;
        }
        let Some(entry) = self.entries.get(&row.item.key) else {
            return true;
        };
        if entry.loading {
            return false;
        }
        if entry.failure.as_ref().is_some_and(|f| f.retry_at > now) {
            return false;
        }
        let Some(prepared) = &entry.detail else {
            return true;
        };
        if row.item.updated_at <= prepared.detail.updated_at {
            return false;
        }
        let answered_this_change = entry
            .asked_for
            .is_some_and(|asked| asked >= row.item.updated_at);
        let lately = entry
            .read_at
            .is_some_and(|read| now < read + DETAIL_RETRY_AFTER);
        !(answered_this_change && lately)
    }

    /// Notes that `row` was asked about. What was read stays shown while the new answer is on
    /// its way, so moving back to a row never blanks it.
    pub fn mark_loading(&mut self, row: &QueueRow) {
        let key = &row.item.key;
        self.touch(key);
        let entry = self.entries.entry(key.clone()).or_default();
        entry.loading = true;
        entry.pending_for = Some(row.item.updated_at);
    }

    /// Takes an answer in. A failure keeps what was read before, which is still worth
    /// showing, and waits for the host's own retry time or [`DETAIL_RETRY_AFTER`]; one that
    /// says the host will not answer for now holds every row of that host as long.
    pub fn apply(&mut self, answer: DetailAnswer, now: DateTime<Utc>) {
        let DetailAnswer { key, outcome } = answer;
        match outcome {
            DetailOutcome::Skipped => {
                if let Some(entry) = self.entries.get_mut(&key) {
                    // The host was not asked, so nothing is known about this change of the row.
                    entry.loading = false;
                    entry.pending_for = None;
                    if entry.is_empty() {
                        self.forget(&key);
                    }
                }
            }
            DetailOutcome::Read(Ok(prepared)) => {
                self.touch(&key);
                self.holds.remove(&key.host.to_ascii_lowercase());
                let entry = self.entries.entry(key).or_default();
                entry.detail = Some(Arc::new(*prepared));
                entry.loading = false;
                entry.failure = None;
                entry.asked_for = entry.pending_for.take();
                entry.read_at = Some(now);
            }
            DetailOutcome::Read(Err(error)) => {
                self.touch(&key);
                let retry_at = error
                    .retry_at
                    .filter(|at| *at > now)
                    .unwrap_or(now + DETAIL_RETRY_AFTER);
                let failure = DetailFailure { error, retry_at };
                if ends_host(&failure.error) {
                    // Only a host out of reach is told to the link cards. The details need a
                    // login and the cards do not (a public repository answers anonymous REST),
                    // so a missing or refused login here says nothing about the cards.
                    if failure.error.provider == "github"
                        && failure.error.kind == ProviderErrorKind::Unreachable
                        && let Some(hold) = HostHold::of(&key.host, failure.error.kind)
                    {
                        self.shared.push(hold);
                    }
                    let host = key.host.to_ascii_lowercase();
                    // A later hold is never shortened by a shorter one.
                    if self
                        .holds
                        .get(&host)
                        .is_none_or(|held| held.retry_at <= failure.retry_at)
                    {
                        self.holds.insert(host, failure.clone());
                    }
                }
                let entry = self.entries.entry(key).or_default();
                entry.loading = false;
                entry.pending_for = None;
                entry.failure = Some(failure);
            }
        }
    }

    /// Forgets every request on its way: its fetch was dropped and will not answer.
    pub fn cancel_loading(&mut self) {
        for entry in self.entries.values_mut() {
            entry.loading = false;
            entry.pending_for = None;
        }
        self.drop_empty();
    }

    /// Forgets every failure, of rows and hosts: the accounts or the settings changed, so
    /// what failed may work now. What was read stays.
    pub fn forget_failures(&mut self) {
        self.holds.clear();
        self.shared.clear();
        for entry in self.entries.values_mut() {
            entry.failure = None;
        }
        self.drop_empty();
    }

    fn drop_empty(&mut self) {
        let empty: Vec<QueueItemKey> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.is_empty())
            .map(|(key, _)| key.clone())
            .collect();
        for key in empty {
            self.forget(&key);
        }
    }

    fn forget(&mut self, key: &QueueItemKey) {
        self.entries.remove(key);
        self.order.retain(|k| k != key);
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
    /// The patterns its links are made from.
    pub links: LinkResolver,
}

/// What became of one [`DetailRequest`].
#[derive(Clone, Debug, PartialEq)]
pub enum DetailOutcome {
    Read(Result<Box<PreparedDetail>, ProviderError>),
    /// A later request was read in its place; nothing was asked of the host.
    Skipped,
}

/// The answer to one [`DetailRequest`].
#[derive(Clone, Debug, PartialEq)]
pub struct DetailAnswer {
    pub key: QueueItemKey,
    pub outcome: DetailOutcome,
}

enum Message {
    Read(Box<DetailRequest>),
    /// Build the providers again before the next request.
    Reset,
}

/// Reads details on a thread of its own (`glintdiff-pr-detail`). The providers are built on
/// that thread, since building one can run `gh`, and built again after a request found its
/// host without a working provider or after [`Self::reset`]. Requests that arrive while one
/// is read replace each other: the next one read is the one asked for last, and the others
/// are answered as skipped, as is a request for a host that said it will not answer for now.
/// Every request is answered exactly once: when the thread could not start, stopped or
/// panicked, [`Self::poll`] answers what it left with a failure, and [`Self::is_alive`] says
/// that a new fetch is needed. A failure read before the last [`Self::reset`] comes back as
/// skipped, since it was read with the accounts as they were. Dropping it stops the thread
/// once the request it is reading returns.
pub struct DetailFetch {
    requests: mpsc::Sender<Message>,
    answers: mpsc::Receiver<(u64, DetailAnswer)>,
    /// Requests asked for and not answered yet, with how many of each key are open. Only the
    /// owner touches them: the type is not `Sync`, since it holds a `Receiver`.
    outstanding: RefCell<HashMap<QueueItemKey, usize>>,
    /// How many times [`Self::reset`] was called. The thread stamps each answer with how many
    /// resets it had read when it read the request, so an answer is from before a reset
    /// exactly when it was read with the providers that reset replaced.
    generation: Cell<u64>,
    notify: Option<WorkerNotify>,
    alive: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl DetailFetch {
    pub fn start(
        providers: impl Fn() -> ProviderSlots + Send + 'static,
        notify: Option<WorkerNotify>,
    ) -> Self {
        let (requests, inbox) = mpsc::channel::<Message>();
        let (outbox, answers) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let stopped = Arc::clone(&stop);
        let thread_alive = Arc::clone(&alive);
        let thread_notify = notify.clone();
        let spawned = thread::Builder::new()
            .name("glintdiff-pr-detail".to_string())
            .spawn(move || {
                let _alive = Alive {
                    alive: thread_alive,
                    stopped: Arc::clone(&stopped),
                    notify: thread_notify.clone(),
                };
                let send = |generation: u64, answer: DetailAnswer| -> bool {
                    if outbox.send((generation, answer)).is_err() {
                        return false;
                    }
                    if let Some(notify) = &thread_notify {
                        notify();
                    }
                    true
                };
                let mut slots: Option<ProviderSlots> = None;
                // Hosts that said they will not answer for now, until when.
                let mut held: HashMap<String, DateTime<Utc>> = HashMap::new();
                // The resets read so far: the generation of the providers in `slots`.
                let mut generation: u64 = 0;
                while let Ok(first) = inbox.recv() {
                    let mut reset = false;
                    let mut read: Vec<DetailRequest> = Vec::new();
                    for message in std::iter::once(first).chain(inbox.try_iter()) {
                        match message {
                            Message::Read(request) => read.push(*request),
                            Message::Reset => {
                                reset = true;
                                generation += 1;
                            }
                        }
                    }
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    if reset {
                        slots = None;
                        held.clear();
                    }
                    // The latest request wins over every one that waited behind it.
                    let Some(request) = read.pop() else {
                        continue;
                    };
                    for skipped in read {
                        if skipped.key != request.key {
                            let answer = DetailAnswer {
                                key: skipped.key,
                                outcome: DetailOutcome::Skipped,
                            };
                            if !send(generation, answer) {
                                return;
                            }
                        }
                    }
                    let host = request.key.host.to_ascii_lowercase();
                    if held.get(&host).is_some_and(|until| *until > Utc::now()) {
                        let answer = DetailAnswer {
                            key: request.key,
                            outcome: DetailOutcome::Skipped,
                        };
                        if !send(generation, answer) {
                            return;
                        }
                        continue;
                    }
                    let usable = slots.as_ref().is_some_and(|slots| {
                        slot_of(slots, &request.key.host).is_some_and(|slot| slot.is_ok())
                    });
                    if !usable {
                        slots = None;
                    }
                    let slots = slots.get_or_insert_with(&providers);
                    let result = fetch_from(slots, &request);
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Err(error) = &result
                        && ends_host(error)
                    {
                        let until = error
                            .retry_at
                            .unwrap_or_else(|| Utc::now() + DETAIL_RETRY_AFTER);
                        held.insert(host, until);
                    }
                    let answer = DetailAnswer {
                        key: request.key,
                        outcome: DetailOutcome::Read(result),
                    };
                    if !send(generation, answer) {
                        return;
                    }
                }
            });
        if spawned.is_err() {
            alive.store(false, Ordering::Release);
        }
        Self {
            requests,
            answers,
            outstanding: RefCell::new(HashMap::new()),
            generation: Cell::new(0),
            notify,
            alive,
            stop,
        }
    }

    /// Asks for `request`; it replaces any request not yet started.
    pub fn request(&self, request: DetailRequest) {
        *self
            .outstanding
            .borrow_mut()
            .entry(request.key.clone())
            .or_default() += 1;
        if !self.is_alive()
            || self
                .requests
                .send(Message::Read(Box::new(request)))
                .is_err()
        {
            // `poll` answers it.
            if let Some(notify) = &self.notify {
                notify();
            }
        }
    }

    /// Builds the providers again before the next request, and forgets the hosts that said
    /// they would not answer: the accounts or the `[github]` settings changed.
    pub fn reset(&self) {
        self.generation.set(self.generation.get() + 1);
        let _ = self.requests.send(Message::Reset);
    }

    /// Whether the thread still reads requests. Once it does not, every request is answered
    /// with a failure, and a caller starts a new fetch.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// The answers that arrived since the last call. Never waits.
    pub fn poll(&self) -> Vec<DetailAnswer> {
        // Read before the answers: the thread is marked gone only after its last answer was
        // sent, so once it is gone every answer it sent is already waiting.
        let gone = !self.is_alive();
        let current = self.generation.get();
        // Details read with the providers a reset replaced are kept: they are what the host
        // said, and the next look at the row asks again if it changed. Only a failure from
        // then is put aside, since the new accounts may not fail.
        let mut out: Vec<DetailAnswer> = self
            .answers
            .try_iter()
            .map(|(generation, mut answer)| {
                if generation < current && matches!(answer.outcome, DetailOutcome::Read(Err(_))) {
                    answer.outcome = DetailOutcome::Skipped;
                }
                answer
            })
            .collect();
        let mut outstanding = self.outstanding.borrow_mut();
        for answer in &out {
            if let Some(open) = outstanding.get_mut(&answer.key) {
                *open -= 1;
                if *open == 0 {
                    outstanding.remove(&answer.key);
                }
            }
        }
        if gone {
            for (key, open) in outstanding.drain() {
                for _ in 0..open {
                    out.push(DetailAnswer {
                        outcome: DetailOutcome::Read(Err(stopped_error(&key.host))),
                        key: key.clone(),
                    });
                }
            }
        }
        out
    }
}

impl Drop for DetailFetch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Marks the fetch as gone when the thread ends, however it ends, and wakes its owner, whose
/// next [`DetailFetch::poll`] answers what the thread left. A fetch that was dropped has no
/// owner left to wake.
struct Alive {
    alive: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    notify: Option<WorkerNotify>,
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if !self.stopped.load(Ordering::Relaxed)
            && let Some(notify) = &self.notify
        {
            notify();
        }
    }
}

fn stopped_error(host: &str) -> ProviderError {
    ProviderError {
        provider: "review-queue".to_string(),
        host: Some(host.to_string()),
        kind: ProviderErrorKind::Other,
        retry_at: None,
        message: "Reading the details of this pull request stopped unexpectedly.".to_string(),
    }
}

fn slot_of<'a>(
    slots: &'a ProviderSlots,
    host: &str,
) -> Option<&'a CoreResult<Box<dyn ReviewQueueProvider>>> {
    slots
        .iter()
        .find(|(h, _)| h.eq_ignore_ascii_case(host))
        .map(|(_, slot)| slot)
}

/// Reads `request` from the provider of its host and prepares the answer.
fn fetch_from(
    slots: &ProviderSlots,
    request: &DetailRequest,
) -> Result<Box<PreparedDetail>, ProviderError> {
    let host = &request.key.host;
    let Some(slot) = slot_of(slots, host) else {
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
        .map(|detail| Box::new(PreparedDetail::prepare(detail, &request.links)))
        .map_err(|error| provider_error(&error, host))
}

fn provider_error(error: &CoreError, host: &str) -> ProviderError {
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
    /// Read, and the row has not changed since.
    Loaded,
    /// On their way; what the row knows is shown meanwhile.
    Loading,
    /// The row changed since they were read; newer ones are on their way.
    Refreshing,
    /// The row changed since they were read, and reading them again failed: the sentence
    /// says why.
    Outdated(String),
    /// They could not be read: the sentence says why, and what the row knows is shown.
    Unavailable(String),
}

/// A reviewer and what they did or were asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerLine {
    pub name: String,
    /// "approved", "requested changes", "reviewed", "requested", "requested · code owner",
    /// "approved · re-requested".
    pub status: String,
}

/// The details of one pull request as both apps show them.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailView {
    pub key: QueueItemKey,
    /// The pull request's `http(s)` address, or empty.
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
    /// What the host would not say, one sentence each: a list it refused is never shown as
    /// empty.
    pub notes: Vec<&'static str>,
    pub status: DetailStatus,
    /// When the details were read, if they were.
    pub fetched_at: Option<DateTime<Utc>>,
}

impl DetailView {
    /// The view of `row` with what `cache` holds for it at `now`; `viewer` is the account's
    /// login. Cheap: the expensive part was prepared when the answer arrived, and is done here
    /// only once after the issue link patterns changed.
    pub fn build(
        row: &QueueRow,
        cache: &mut DetailCache,
        viewer: &str,
        now: DateTime<Utc>,
    ) -> Self {
        let item = &row.item;
        cache.follow_links(&item.key);
        let entry = cache.get(&item.key);
        let prepared = entry.and_then(|entry| entry.detail.as_deref());
        let failure = entry
            .and_then(|entry| entry.failure.as_ref())
            .or_else(|| cache.host_hold(&item.key.host, now));
        let loading = entry.is_some_and(|entry| entry.loading);
        let status = match prepared {
            Some(p) if item.updated_at > p.detail.updated_at => {
                if loading {
                    DetailStatus::Refreshing
                } else if let Some(failure) = failure {
                    DetailStatus::Outdated(failure.error.message.clone())
                } else {
                    DetailStatus::Loaded
                }
            }
            Some(_) => DetailStatus::Loaded,
            None if loading => DetailStatus::Loading,
            None => match failure {
                Some(failure) => DetailStatus::Unavailable(failure.error.message.clone()),
                None => DetailStatus::Loading,
            },
        };
        let detail = prepared.map(|p| &p.detail);
        let state = detail.map_or_else(
            || crate::issues::state::github_pull_state("open", item.is_draft, false),
            |d| d.state.clone(),
        );
        let branches = match detail {
            Some(d) if !d.head_ref.is_empty() => format!(
                "{} ← {}",
                text::one_line(&d.base_ref),
                text::one_line(&d.head_ref)
            ),
            _ => text::one_line(&item.base_ref),
        };
        let linked_issues = match prepared {
            Some(p) => p.linked_issues.clone(),
            None => {
                let mut out = Vec::new();
                add_references(
                    &mut out,
                    &repository_resolver(&cache.links, &item.key),
                    &item.key,
                    "",
                    &item.title,
                    None,
                );
                out
            }
        };
        let (checks, check_lines) = match prepared {
            Some(p) => (
                checks_text(
                    &p.detail.checks_state,
                    &p.check_lines,
                    p.detail.checks_total,
                ),
                p.check_lines.clone(),
            ),
            None => (ci_text(&item.ci), Vec::new()),
        };
        Self {
            key: item.key.clone(),
            url: if is_http_url(&item.url) {
                item.url.clone()
            } else {
                String::new()
            },
            title: text::one_line(&item.title),
            label: item.key.label(),
            state,
            author: text::one_line(&item.author.login),
            branches,
            labels: item.labels.iter().map(|l| text::one_line(l)).collect(),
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
            // A row says `?` in its badge; the details have room for words.
            threads: match &item.threads {
                Known::Unknown => "not known yet".to_string(),
                known => text::threads_text(known),
            },
            local: text::local_line(row, None),
            description: prepared.map_or(Description::Empty, |p| p.description.clone()),
            linked_issues,
            notes: detail.map_or_else(Vec::new, unknown_notes),
            status,
            fetched_at: detail.map(|d| d.fetched_at),
        }
    }

    /// The sentence the pane says under its header while the details shown are not the
    /// latest: `None` once they are.
    pub fn status_sentence(&self) -> Option<String> {
        match &self.status {
            DetailStatus::Loaded => None,
            DetailStatus::Loading => Some("Reading the pull request from the host…".to_string()),
            DetailStatus::Refreshing => Some(
                "The pull request changed since these details were read. Reading it again…"
                    .to_string(),
            ),
            DetailStatus::Outdated(why) => Some(format!(
                "{} These details were read before the pull request last changed.",
                text::clipped_line(why, MAX_REASON_CHARS)
            )),
            DetailStatus::Unavailable(why) => Some(format!(
                "{} What the queue already knows is shown.",
                text::clipped_line(why, MAX_REASON_CHARS)
            )),
        }
    }
}

/// What the host would not say about `detail`.
fn unknown_notes(detail: &PullRequestDetail) -> Vec<&'static str> {
    let mut notes = Vec::new();
    if matches!(detail.reviews, Known::Unknown) {
        notes.push("GitHub did not say who has reviewed it.");
    }
    if matches!(detail.closing_issues, Known::Unknown) {
        notes.push("GitHub did not say which issues it closes.");
    }
    notes
}

/// The resolver of the pull request's own repository: `#123` links to it, and the patterns of
/// `links`, the ones for all repositories, count. The ones of a repository and of its host are
/// in the review database of a clone, and none is read here.
fn repository_resolver(links: &LinkResolver, key: &QueueItemKey) -> LinkResolver {
    let (owner, repo) = key
        .repo_path
        .split_once('/')
        .unwrap_or((&key.repo_path, ""));
    let github = (!owner.is_empty() && !repo.is_empty()).then(|| GitHubRepoRef {
        host: key.host.clone(),
        owner: owner.to_string(),
        repo: repo.to_string(),
    });
    links.in_repository(github)
}

/// The tag of the tracker the queue's pull requests are on. The queue reads GitHub only.
fn tracker_badge(key: &QueueItemKey) -> String {
    TrackerDescriptor::new(TrackerKind::GitHub, &key.host, "github").badge
}

/// The issues the pull request closes, as the host linked them: every text one plain line and
/// an address only when it is `http(s)`.
fn closing_issues(detail: &PullRequestDetail) -> Vec<LinkedIssue> {
    let Known::Known(issues) = &detail.closing_issues else {
        return Vec::new();
    };
    let badge = tracker_badge(&detail.key);
    issues
        .iter()
        .filter_map(|issue| {
            let display_key = text::one_line(&issue.display_key);
            if display_key.is_empty() {
                return None;
            }
            let title = text::one_line(&issue.title);
            Some(LinkedIssue {
                display_key,
                url: is_http_url(&issue.url).then(|| issue.url.clone()),
                title: (!title.is_empty()).then_some(title),
                state: issue.state.clone(),
                badge: badge.clone(),
                origin: "closes".to_string(),
            })
        })
        .collect()
}

/// Adds the references of the branch, title and description that `out` does not hold yet.
fn add_references(
    out: &mut Vec<LinkedIssue>,
    resolver: &LinkResolver,
    key: &QueueItemKey,
    branch: &str,
    title: &str,
    body: Option<&str>,
) {
    let badge = tracker_badge(key);
    for reference in collect_references(resolver, branch, Some(title), body, &[], Some(key.number))
    {
        if out
            .iter()
            .any(|known| known.display_key.eq_ignore_ascii_case(&reference.key))
        {
            continue;
        }
        // A `#123` reference is the repository's own. Which tracker a key such as `PROJ-1234`
        // is of, a pattern does not say.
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
}

fn reviewer_lines(row: &QueueRow, detail: Option<&PullRequestDetail>) -> Vec<ReviewerLine> {
    let mut out: Vec<ReviewerLine> = Vec::new();
    if let Some(Known::Known(reviews)) = detail.map(|d| &d.reviews) {
        for review in reviews {
            out.push(ReviewerLine {
                name: text::one_line(&review.login),
                status: review.state.phrase().to_string(),
            });
        }
    }
    for request in &row.item.requested {
        let name = match &request.who {
            Reviewer::User(login) => text::one_line(login),
            Reviewer::Team(team) => format!("team: {}", text::one_line(team)),
        };
        if let Some(line) = out.iter_mut().find(|line| line.name == name) {
            line.status.push_str(" · re-requested");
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
pub fn ci_text(ci: &Known<CiRollup>) -> String {
    match ci {
        Known::Unknown => "checks not known yet".to_string(),
        Known::Known(CiRollup::Passing) => "checks passing".to_string(),
        Known::Known(CiRollup::Failing) => "checks failing".to_string(),
        Known::Known(CiRollup::Pending) => "checks running".to_string(),
        Known::Known(CiRollup::None) => "no checks".to_string(),
    }
}

/// The checks of the details, as words: the host's verdict over all of them, and the
/// failing or running ones counted among the lines that were read, which says so when not all
/// were: `2 of 9 checks failing`, `2 of the 30 shown failing · 41 checks`.
fn checks_text(state: &Known<CiRollup>, lines: &[CheckLine], total: u32) -> String {
    let total = (total as usize).max(lines.len());
    let cut = lines.len() < total;
    let word = if total == 1 { "check" } else { "checks" };
    let count = |outcome| lines.iter().filter(|l| l.outcome == outcome).count();
    let counted = |n: usize, doing: &str| {
        if cut {
            format!("{n} of the {} shown {doing} · {total} {word}", lines.len())
        } else {
            format!("{n} of {total} {word} {doing}")
        }
    };
    match state {
        Known::Unknown => "checks not known".to_string(),
        Known::Known(CiRollup::None) => "no checks".to_string(),
        Known::Known(CiRollup::Failing) => match count(CheckOutcome::Failed) {
            0 if total == 0 => "checks failing".to_string(),
            0 => format!("checks failing · {total} {word}"),
            failed => counted(failed, "failing"),
        },
        Known::Known(CiRollup::Pending) => match count(CheckOutcome::Pending) {
            0 if total == 0 => "checks running".to_string(),
            0 => format!("checks running · {total} {word}"),
            pending => counted(pending, "running"),
        },
        Known::Known(CiRollup::Passing) if total == 0 => "checks passing".to_string(),
        Known::Known(CiRollup::Passing) => format!("{total} {word} passing"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration as StdDuration, Instant};

    use chrono::TimeZone;

    use super::*;
    use crate::error::Result;
    use crate::issues::StateCategory;
    use crate::issues::state::{github_issue_state, github_pull_state};
    use crate::review_queue::RequestedReviewer;
    use crate::review_queue::provider::{QueueEnrichment, QueueListing, QueueSearch};
    use crate::review_queue::run::tests::item;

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
            title: row.item.title.clone(),
            state: github_pull_state("open", false, false),
            head_ref: "feature/PROJ-1234-login".to_string(),
            base_ref: "main".to_string(),
            body: "Fixes the login.\n\nSee #38 and <b>bold</b>.".to_string(),
            closing_issues: Known::Known(vec![IssueLink {
                display_key: "#38".to_string(),
                url: "https://github.com/acme/app/issues/38".to_string(),
                title: "Login\nfails".to_string(),
                state: Some(github_issue_state("open", None)),
            }]),
            reviews: Known::Known(vec![LatestReview {
                login: "maria".to_string(),
                state: ReviewState::Approved,
            }]),
            checks_state: Known::Known(CiRollup::Failing),
            checks: Known::Known(vec![
                CheckLine {
                    name: "build".to_string(),
                    outcome: CheckOutcome::Passed,
                },
                CheckLine {
                    name: "test\u{202e}\nx".to_string(),
                    outcome: CheckOutcome::Failed,
                },
            ]),
            checks_total: 2,
            updated_at: row.item.updated_at,
            fetched_at: now(),
        }
    }

    fn loaded(row: &QueueRow) -> DetailAnswer {
        DetailAnswer {
            key: row.item.key.clone(),
            outcome: DetailOutcome::Read(Ok(Box::new(PreparedDetail::prepare(
                detail_of(row),
                &LinkResolver::default(),
            )))),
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

    fn failed(row: &QueueRow, kind: ProviderErrorKind, at: Option<DateTime<Utc>>) -> DetailAnswer {
        DetailAnswer {
            key: row.item.key.clone(),
            outcome: DetailOutcome::Read(Err(error(kind, at))),
        }
    }

    #[test]
    fn a_row_is_asked_about_once_until_it_changes() {
        let mut cache = DetailCache::default();
        let mut r = row(1);
        assert!(cache.wants(&r, now()));
        cache.mark_loading(&r);
        assert!(
            !cache.wants(&r, now()),
            "never while a request is on its way"
        );
        cache.apply(loaded(&r), now());
        assert!(!cache.wants(&r, now()));
        assert!(cache.detail(&r.item.key).is_some());
        r.item.updated_at += Duration::minutes(5);
        assert!(cache.wants(&r, now()), "updated after it was read");
        cache.mark_loading(&r);
        assert!(
            !cache.wants(&r, now()),
            "not while the newer details are on their way"
        );
    }

    #[test]
    fn a_failed_refresh_keeps_the_details_and_waits_for_its_retry() {
        let mut cache = DetailCache::default();
        let mut r = row(1);
        cache.apply(loaded(&r), now());
        r.item.updated_at += Duration::minutes(5);
        cache.mark_loading(&r);
        assert!(
            cache.detail(&r.item.key).is_some(),
            "shown while on its way"
        );
        cache.apply(failed(&r, ProviderErrorKind::Other, None), now());
        assert!(
            cache.detail(&r.item.key).is_some(),
            "a failure keeps what was read"
        );
        assert!(!cache.wants(&r, now()));
        assert!(!cache.wants(&r, now() + Duration::seconds(59)));
        assert!(cache.wants(&r, now() + DETAIL_RETRY_AFTER));
    }

    #[test]
    fn a_failure_waits_for_the_hosts_own_retry_time() {
        let mut cache = DetailCache::default();
        let r = row(1);
        let limited = now() + Duration::minutes(10);
        cache.apply(failed(&r, ProviderErrorKind::Other, Some(limited)), now());
        assert!(!cache.wants(&r, now() + DETAIL_RETRY_AFTER));
        assert!(cache.wants(&r, limited));
        // A retry time already past is no reason to wait less than the default.
        cache.apply(
            failed(
                &r,
                ProviderErrorKind::Other,
                Some(now() - Duration::minutes(1)),
            ),
            now(),
        );
        assert!(!cache.wants(&r, now()));
    }

    #[test]
    fn a_long_reason_from_the_host_is_cut_and_the_sentence_still_says_what_is_shown() {
        let mut cache = DetailCache::default();
        let a = row(1);
        let mut long = error(ProviderErrorKind::Other, None);
        long.message = "x".repeat(2000);
        cache.apply(
            DetailAnswer {
                key: a.item.key.clone(),
                outcome: DetailOutcome::Read(Err(long)),
            },
            now(),
        );
        let sentence = DetailView::build(&a, &mut cache, "acme-reviewer", now())
            .status_sentence()
            .unwrap();
        assert!(sentence.ends_with("What the queue already knows is shown."));
        assert!(sentence.chars().count() < MAX_REASON_CHARS + 60);
    }

    #[test]
    fn only_a_host_out_of_reach_is_told_to_the_link_cards() {
        let mut cache = DetailCache::default();
        let a = row(1);
        cache.apply(failed(&a, ProviderErrorKind::RateLimited, None), now());
        assert_eq!(
            cache.take_holds(),
            Vec::new(),
            "GraphQL's budget is not REST's"
        );
        cache.apply(failed(&a, ProviderErrorKind::Unauthenticated, None), now());
        assert_eq!(
            cache.take_holds(),
            Vec::new(),
            "the details need a login, the cards of a public repository do not"
        );
        cache.apply(failed(&a, ProviderErrorKind::Unreachable, None), now());
        assert_eq!(
            cache.take_holds(),
            vec![HostHold {
                host: "github.com".to_string(),
                kind: ProviderErrorKind::Unreachable,
            }]
        );
        assert_eq!(cache.take_holds(), Vec::new(), "said once");
        cache.apply(failed(&a, ProviderErrorKind::NotFound, None), now());
        assert_eq!(cache.take_holds(), Vec::new(), "about one pull request");
    }

    #[test]
    fn a_hold_the_link_cards_found_keeps_the_rows_of_that_host_for_the_retry_time_only() {
        let mut cache = DetailCache::default();
        let (a, mut other) = (row(1), row(2));
        other.item.key.host = "ghe.acme.test".to_string();
        let offline = HostHold::of("GitHub.com", ProviderErrorKind::Unreachable).unwrap();
        cache.hold(&offline, now());
        assert!(!cache.wants(&a, now()));
        assert!(cache.wants(&other, now()), "another host");
        assert_eq!(
            DetailView::build(&a, &mut cache, "acme-reviewer", now()).status,
            DetailStatus::Unavailable("github.com could not be reached: offline?".to_string())
        );
        assert!(cache.wants(&a, now() + DETAIL_RETRY_AFTER));
        assert_eq!(cache.take_holds(), Vec::new(), "never told back");

        // A rate limit is not taken from the link cards.
        let mut cache = DetailCache::default();
        let limited = HostHold {
            host: "github.com".to_string(),
            kind: ProviderErrorKind::RateLimited,
        };
        cache.hold(&limited, now());
        assert!(cache.wants(&a, now()));

        // A longer hold of the host's own stays.
        let mut cache = DetailCache::default();
        let reset = now() + Duration::minutes(30);
        cache.apply(
            failed(&a, ProviderErrorKind::RateLimited, Some(reset)),
            now(),
        );
        cache.hold(&offline, now());
        assert_eq!(
            cache.host_hold("github.com", now()).map(|h| h.retry_at),
            Some(reset)
        );
    }

    #[test]
    fn the_details_read_are_found_by_host_path_and_number_and_the_rows_on_their_way_listed() {
        let mut cache = DetailCache::default();
        let (a, b) = (row(1), row(2));
        cache.apply(loaded(&a), now());
        cache.mark_loading(&b);
        assert!(cache.find("GitHub.com", "ACME/app", 1).is_some());
        assert!(
            cache.find("github.com", "acme/app", 2).is_none(),
            "not read yet"
        );
        assert_eq!(cache.loading().collect::<Vec<_>>(), vec![&b.item.key]);
    }

    #[test]
    fn a_host_that_will_not_answer_holds_every_row_of_it() {
        let mut cache = DetailCache::default();
        let (a, b) = (row(1), row(2));
        let mut other = row(3);
        other.item.key.host = "ghe.acme.test".to_string();
        let limited = now() + Duration::minutes(10);
        cache.apply(
            failed(&a, ProviderErrorKind::RateLimited, Some(limited)),
            now(),
        );
        assert!(!cache.wants(&b, now()), "another row of the same host");
        assert!(cache.wants(&other, now()), "another host");
        assert!(cache.host_hold("GitHub.com", now()).is_some());
        let view = DetailView::build(&b, &mut cache, "acme-reviewer", now());
        assert_eq!(
            view.status,
            DetailStatus::Unavailable("GitHub could not be reached.".to_string())
        );
        assert!(cache.wants(&b, limited));

        // A row-only failure holds nothing else.
        let mut cache = DetailCache::default();
        cache.apply(failed(&a, ProviderErrorKind::NotFound, None), now());
        assert!(cache.wants(&b, now()));

        // An answer from the host ends its hold.
        let mut cache = DetailCache::default();
        cache.apply(failed(&a, ProviderErrorKind::Unreachable, None), now());
        cache.apply(loaded(&a), now());
        assert!(cache.wants(&b, now()));

        // So does a change of accounts or settings.
        let mut cache = DetailCache::default();
        cache.apply(failed(&a, ProviderErrorKind::Unauthenticated, None), now());
        cache.forget_failures();
        assert!(cache.wants(&a, now()) && cache.wants(&b, now()));
    }

    #[test]
    fn a_skipped_request_can_be_asked_again() {
        let mut cache = DetailCache::default();
        let (a, b) = (row(1), row(2));
        cache.apply(loaded(&b), now());
        let mut changed = b.clone();
        changed.item.updated_at += Duration::minutes(1);
        cache.mark_loading(&a);
        cache.mark_loading(&b);
        for r in [&a, &b] {
            cache.apply(
                DetailAnswer {
                    key: r.item.key.clone(),
                    outcome: DetailOutcome::Skipped,
                },
                now(),
            );
        }
        assert!(cache.get(&a.item.key).is_none());
        assert!(cache.wants(&a, now()));
        assert!(cache.detail(&b.item.key).is_some(), "what was read stays");
        assert!(cache.wants(&changed, now()));
    }

    #[test]
    fn a_change_of_the_row_that_was_never_read_is_asked_about_at_once() {
        let mut cache = DetailCache::default();
        let mut r = row(1);
        cache.apply(loaded(&r), now());
        r.item.updated_at += Duration::minutes(5);
        for outcome in [
            DetailOutcome::Skipped,
            DetailOutcome::Read(Err(error(ProviderErrorKind::Other, Some(now())))),
        ] {
            cache.mark_loading(&r);
            cache.apply(
                DetailAnswer {
                    key: r.item.key.clone(),
                    outcome,
                },
                now(),
            );
            // A failure waits for its retry time, unless the accounts changed.
            cache.forget_failures();
            assert!(
                cache.wants(&r, now() + Duration::seconds(1)),
                "the host was never asked about this change"
            );
        }
    }

    #[test]
    fn a_later_hold_is_not_shortened() {
        let mut cache = DetailCache::default();
        let (a, b) = (row(1), row(2));
        let limited = now() + Duration::minutes(10);
        cache.apply(
            failed(&a, ProviderErrorKind::RateLimited, Some(limited)),
            now(),
        );
        cache.apply(failed(&b, ProviderErrorKind::Unreachable, None), now());
        assert!(
            cache
                .host_hold("github.com", now() + Duration::minutes(5))
                .is_some()
        );
    }

    #[test]
    fn a_host_that_lags_behind_its_listing_is_not_asked_at_once_again() {
        let mut cache = DetailCache::default();
        let mut r = row(1);
        cache.apply(loaded(&r), now());
        r.item.updated_at += Duration::minutes(5);
        cache.mark_loading(&r);
        // The answer is as old as the first one: the host has not caught up.
        cache.apply(loaded(&row(1)), now());
        assert!(!cache.wants(&r, now()));
        assert!(cache.wants(&r, now() + DETAIL_RETRY_AFTER));
        r.item.updated_at += Duration::minutes(1);
        assert!(
            cache.wants(&r, now()),
            "a newer change is asked about at once"
        );
    }

    #[test]
    fn the_oldest_row_asked_about_goes_first() {
        let mut cache = DetailCache::default();
        let rows: Vec<QueueRow> = (1..=DETAIL_CACHE_CAP as u64 + 1).map(row).collect();
        for r in &rows[..DETAIL_CACHE_CAP] {
            cache.apply(loaded(r), now());
        }
        // Asking about the first again makes the second the oldest.
        cache.mark_loading(&rows[0]);
        let last = &rows[DETAIL_CACHE_CAP];
        cache.apply(loaded(last), now());
        assert!(cache.detail(&rows[0].item.key).is_some());
        assert!(cache.get(&rows[1].item.key).is_none());
        assert!(cache.detail(&last.item.key).is_some());
    }

    #[test]
    fn a_dropped_fetch_leaves_nothing_loading() {
        let mut cache = DetailCache::default();
        let (a, b) = (row(1), row(2));
        cache.mark_loading(&a);
        cache.apply(loaded(&b), now());
        cache.mark_loading(&b);
        cache.cancel_loading();
        assert!(cache.get(&a.item.key).is_none());
        assert!(!cache.get(&b.item.key).unwrap().loading);
        assert!(cache.detail(&b.item.key).is_some());
    }

    /// The gate a [`DetailProvider`] waits at before it answers.
    type Gate = Arc<(Mutex<bool>, Condvar)>;

    fn open(gate: &Gate) {
        let (open, wake) = &**gate;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }

    /// Records each `detail` call, waits for the gate, then answers from [`detail_of`]; #13 is
    /// gone, and #66 panics.
    struct DetailProvider {
        calls: Arc<Mutex<Vec<u64>>>,
        gate: Gate,
    }

    impl ReviewQueueProvider for DetailProvider {
        fn provider_name(&self) -> &'static str {
            "fake"
        }
        fn host(&self) -> &str {
            "github.com"
        }
        fn viewer(&self) -> Result<String> {
            Ok("acme-reviewer".to_string())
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
            match key.number {
                13 => Err(CoreError::ProviderRequest(error(
                    ProviderErrorKind::NotFound,
                    None,
                ))),
                66 => panic!("a provider that panics"),
                n => Ok(detail_of(&row(n))),
            }
        }
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + StdDuration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what} in time");
            thread::sleep(StdDuration::from_millis(5));
        }
    }

    fn wait_for(fetch: &DetailFetch, count: usize) -> Vec<DetailAnswer> {
        let mut answers = Vec::new();
        until("answers", || {
            answers.extend(fetch.poll());
            answers.len() >= count
        });
        answers
    }

    fn request(number: u64) -> DetailRequest {
        let r = row(number);
        DetailRequest {
            key: r.item.key,
            node_id: r.item.node_id,
            links: LinkResolver::default(),
        }
    }

    struct Started {
        fetch: DetailFetch,
        calls: Arc<Mutex<Vec<u64>>>,
        gate: Gate,
        builds: Arc<Mutex<u32>>,
        notified: Arc<Mutex<u32>>,
    }

    fn start() -> Started {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let gate: Gate = Arc::new((Mutex::new(false), Condvar::new()));
        let builds = Arc::new(Mutex::new(0));
        let notified = Arc::new(Mutex::new(0));
        let (provider_calls, provider_gate, built) =
            (Arc::clone(&calls), Arc::clone(&gate), Arc::clone(&builds));
        let counter = Arc::clone(&notified);
        let fetch = DetailFetch::start(
            move || {
                *built.lock().unwrap() += 1;
                let provider = DetailProvider {
                    calls: Arc::clone(&provider_calls),
                    gate: Arc::clone(&provider_gate),
                };
                vec![("GitHub.com".to_string(), Ok(Box::new(provider) as _))]
            },
            Some(Arc::new(move || *counter.lock().unwrap() += 1)),
        );
        Started {
            fetch,
            calls,
            gate,
            builds,
            notified,
        }
    }

    #[test]
    fn the_fetch_reads_the_row_asked_about_last_and_answers_the_others() {
        let s = start();
        let mut cache = DetailCache::default();
        // The first is read while the others wait; of those only the last is read.
        for number in 1..=5 {
            cache.mark_loading(&row(number));
        }
        s.fetch.request(request(1));
        until("the first request read", || {
            !s.calls.lock().unwrap().is_empty()
        });
        for number in 2..=5 {
            s.fetch.request(request(number));
        }
        open(&s.gate);
        let answers = wait_for(&s.fetch, 5);
        let read: Vec<u64> = answers
            .iter()
            .filter(|a| matches!(a.outcome, DetailOutcome::Read(Ok(_))))
            .map(|a| a.key.number)
            .collect();
        assert_eq!(read, [1, 5]);
        assert_eq!(*s.calls.lock().unwrap(), [1, 5]);
        for answer in answers {
            cache.apply(answer, now());
        }
        for number in 1..=5 {
            assert!(
                !cache.get(&row(number).item.key).is_some_and(|e| e.loading),
                "#{number} is not left loading"
            );
        }
        assert!(cache.wants(&row(3), now()), "a skipped row is asked again");
        until("every answer notified", || *s.notified.lock().unwrap() == 5);

        s.fetch.request(request(13));
        let answers = wait_for(&s.fetch, 1);
        let DetailOutcome::Read(Err(error)) = &answers[0].outcome else {
            panic!("a failure, not {:?}", answers[0].outcome);
        };
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        assert_eq!(*s.builds.lock().unwrap(), 1, "the providers are kept");
    }

    #[test]
    fn a_reset_builds_the_providers_again() {
        let s = start();
        open(&s.gate);
        s.fetch.request(request(1));
        wait_for(&s.fetch, 1);
        s.fetch.reset();
        s.fetch.request(request(2));
        wait_for(&s.fetch, 1);
        assert_eq!(*s.builds.lock().unwrap(), 2);
    }

    #[test]
    fn a_panicking_provider_answers_and_later_requests_are_answered_too() {
        let s = start();
        open(&s.gate);
        s.fetch.request(request(66));
        let answers = wait_for(&s.fetch, 1);
        assert!(matches!(answers[0].outcome, DetailOutcome::Read(Err(_))));
        until("the fetch to be gone", || !s.fetch.is_alive());
        s.fetch.request(request(2));
        let answers = wait_for(&s.fetch, 1);
        let DetailOutcome::Read(Err(error)) = &answers[0].outcome else {
            panic!("a failure");
        };
        assert_eq!(answers[0].key.number, 2);
        assert!(error.message.contains("stopped"), "{}", error.message);
    }

    #[test]
    fn a_panic_answers_the_requests_queued_behind_it() {
        let s = start();
        let mut cache = DetailCache::default();
        cache.mark_loading(&row(66));
        s.fetch.request(request(66));
        until("the request read", || !s.calls.lock().unwrap().is_empty());
        cache.mark_loading(&row(2));
        s.fetch.request(request(2));
        s.fetch.request(request(2));
        open(&s.gate);
        until("the fetch to be gone", || !s.fetch.is_alive());
        until("the owner woken", || *s.notified.lock().unwrap() >= 1);
        let answers = s.fetch.poll();
        let mut keys: Vec<u64> = answers.iter().map(|a| a.key.number).collect();
        keys.sort_unstable();
        assert_eq!(keys, [2, 2, 66], "each request answered once");
        for answer in answers {
            assert!(matches!(answer.outcome, DetailOutcome::Read(Err(_))));
            cache.apply(answer, now());
        }
        assert!(!cache.get(&row(2).item.key).unwrap().loading);
        assert!(s.fetch.poll().is_empty(), "nothing answered twice");
    }

    #[test]
    fn a_panic_while_building_the_providers_answers_the_request() {
        let fetch = DetailFetch::start(|| panic!("providers that panic"), None);
        fetch.request(request(1));
        until("the fetch to be gone", || !fetch.is_alive());
        let answers = wait_for(&fetch, 1);
        assert_eq!(answers[0].key.number, 1);
        assert!(matches!(answers[0].outcome, DetailOutcome::Read(Err(_))));
    }

    #[test]
    fn a_failure_read_before_a_reset_comes_back_skipped() {
        let s = start();
        s.fetch.request(request(13));
        until("the request read", || !s.calls.lock().unwrap().is_empty());
        s.fetch.reset();
        open(&s.gate);
        let answers = wait_for(&s.fetch, 1);
        assert_eq!(answers[0].outcome, DetailOutcome::Skipped);
    }

    #[test]
    fn a_request_queued_before_a_reset_is_read_with_the_new_accounts() {
        let s = start();
        s.fetch.request(request(1));
        until("the first request read", || {
            !s.calls.lock().unwrap().is_empty()
        });
        s.fetch.request(request(13));
        s.fetch.reset();
        open(&s.gate);
        let answers = wait_for(&s.fetch, 2);
        let gone = answers.iter().find(|a| a.key.number == 13).unwrap();
        let DetailOutcome::Read(Err(error)) = &gone.outcome else {
            panic!("the failure of the new accounts, not {:?}", gone.outcome);
        };
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        assert_eq!(*s.builds.lock().unwrap(), 2);
    }

    #[test]
    fn the_fetch_does_not_ask_a_host_that_said_it_will_not_answer() {
        let calls = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&calls);
        struct Limited(Arc<Mutex<u32>>);
        impl ReviewQueueProvider for Limited {
            fn provider_name(&self) -> &'static str {
                "fake"
            }
            fn host(&self) -> &str {
                "github.com"
            }
            fn viewer(&self) -> Result<String> {
                Ok("acme-reviewer".to_string())
            }
            fn list(&self, _: &QueueSearch, _: usize) -> Result<QueueListing> {
                unreachable!()
            }
            fn enrich(&self, _: &[String]) -> Result<Vec<(String, QueueEnrichment)>> {
                unreachable!()
            }
            fn detail(&self, _: &QueueItemKey, _: &str) -> Result<PullRequestDetail> {
                *self.0.lock().unwrap() += 1;
                Err(CoreError::ProviderRequest(error(
                    ProviderErrorKind::RateLimited,
                    Some(Utc::now() + Duration::minutes(5)),
                )))
            }
        }
        let fetch = DetailFetch::start(
            move || {
                vec![(
                    "github.com".to_string(),
                    Ok(Box::new(Limited(Arc::clone(&counted))) as _),
                )]
            },
            None,
        );
        fetch.request(request(1));
        wait_for(&fetch, 1);
        fetch.request(request(2));
        let answers = wait_for(&fetch, 1);
        assert_eq!(answers[0].outcome, DetailOutcome::Skipped);
        assert_eq!(*calls.lock().unwrap(), 1);
        fetch.reset();
        fetch.request(request(3));
        wait_for(&fetch, 1);
        assert_eq!(*calls.lock().unwrap(), 2, "a reset asks again");
    }

    #[test]
    fn a_fetch_dropped_while_reading_ends_quietly() {
        let s = start();
        s.fetch.request(request(1));
        until("the request read", || !s.calls.lock().unwrap().is_empty());
        let Started { fetch, gate, .. } = s;
        drop(fetch);
        open(&gate);
    }

    #[test]
    fn a_host_without_a_working_provider_is_asked_to_build_again() {
        let builds = Arc::new(Mutex::new(0));
        let built = Arc::clone(&builds);
        let fetch = DetailFetch::start(
            move || {
                *built.lock().unwrap() += 1;
                vec![(
                    "github.com".to_string(),
                    Err(CoreError::ProviderRequest(error(
                        ProviderErrorKind::Other,
                        None,
                    ))),
                )]
            },
            None,
        );
        fetch.request(request(1));
        let answers = wait_for(&fetch, 1);
        let DetailOutcome::Read(Err(error)) = &answers[0].outcome else {
            panic!("a failure");
        };
        assert_eq!(error.kind, ProviderErrorKind::Other);
        fetch.request(request(2));
        wait_for(&fetch, 1);
        assert_eq!(
            *builds.lock().unwrap(),
            2,
            "a slot that failed is built again"
        );
    }

    #[test]
    fn a_host_without_an_account_is_said_so() {
        let fetch = DetailFetch::start(Vec::new, None);
        fetch.request(request(1));
        let answers = wait_for(&fetch, 1);
        let DetailOutcome::Read(Err(error)) = &answers[0].outcome else {
            panic!("a failure");
        };
        assert_eq!(error.kind, ProviderErrorKind::NotConfigured);
        assert!(error.message.contains("github.com"), "{}", error.message);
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
                who: Reviewer::User("acme-reviewer".to_string()),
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
        let mut cache = DetailCache::default();
        cache.apply(loaded(&r), now());
        let view = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        assert_eq!(view.status, DetailStatus::Loaded);
        assert_eq!(view.status_sentence(), None);
        assert_eq!(view.title, "PROJ-1234 Fix the login");
        assert_eq!(view.label, "acme/app #7");
        assert_eq!(view.branches, "main ← feature/PROJ-1234-login");
        assert_eq!(view.decision, Some("Review required"));
        assert_eq!(view.checks, "1 of 2 checks failing");
        assert_eq!(view.check_lines[1].name, "test x", "a plain line");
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
                ("maria", "approved · re-requested"),
                ("acme-reviewer", "requested · code owner"),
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
        assert_eq!(view.linked_issues.len(), 2, "{:?}", view.linked_issues);
        let key = &view.linked_issues[1];
        assert_eq!(
            (
                key.display_key.as_str(),
                key.badge.as_str(),
                key.url.as_deref()
            ),
            ("PROJ-1234", "ISSUE", None),
            "a tracker key without the clone's patterns has no link and no tracker"
        );
        assert_eq!(key.origin, "branch name, PR title");
    }

    #[test]
    fn the_view_says_what_the_host_would_not() {
        let r = requested_row();
        let mut detail = detail_of(&r);
        detail.reviews = Known::Unknown;
        detail.closing_issues = Known::Unknown;
        let mut cache = DetailCache::default();
        cache.apply(
            DetailAnswer {
                key: r.item.key.clone(),
                outcome: DetailOutcome::Read(Ok(Box::new(PreparedDetail::prepare(
                    detail,
                    &LinkResolver::default(),
                )))),
            },
            now(),
        );
        let view = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        assert_eq!(
            view.notes,
            [
                "GitHub did not say who has reviewed it.",
                "GitHub did not say which issues it closes."
            ]
        );
        assert!(view.linked_issues.iter().all(|i| i.origin != "closes"));
        let mut r = r;
        r.item.url = "javascript:alert(1)".to_string();
        r.item.author.login = "maria\u{202e}".to_string();
        let view = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        assert_eq!(view.url, "");
        assert_eq!(view.author, "maria");
    }

    fn for_all_repositories(prefix: &str, template: &str) -> IssueLinksConfig {
        let link = crate::autolinks::Autolink {
            key_prefix: prefix.to_string(),
            url_template: template.to_string(),
            is_alphanumeric: true,
        };
        let mut config = IssueLinksConfig::default();
        config.store(&link).unwrap();
        config
    }

    #[test]
    fn the_patterns_for_all_repositories_make_links_in_the_details() {
        let r = requested_row();
        let tracker = |view: &DetailView| {
            view.linked_issues
                .iter()
                .find(|issue| issue.display_key == "PROJ-1234")
                .map(|issue| issue.url.clone())
        };
        let link = |host: &str| Some(Some(format!("https://{host}/PROJ-1234")));
        let mut cache = DetailCache::default();
        cache.use_issue_links(&for_all_repositories(
            "PROJ-",
            "https://one.example/PROJ-<num>",
        ));
        let build = |cache: &mut DetailCache| DetailView::build(&r, cache, "acme-reviewer", now());
        assert_eq!(tracker(&build(&mut cache)), link("one.example"), "of a row");

        // The request takes them along to the thread that prepares the answer.
        let request = cache.request(&r);
        let answer = |links: &LinkResolver| DetailAnswer {
            key: r.item.key.clone(),
            outcome: DetailOutcome::Read(Ok(Box::new(PreparedDetail::prepare(
                detail_of(&r),
                links,
            )))),
        };
        cache.apply(answer(&request.links), now());
        let view = build(&mut cache);
        assert_eq!(tracker(&view), link("one.example"));
        assert_eq!(view.linked_issues[0].display_key, "#38");

        // Changed since, also while an answer made from the old ones was on its way.
        cache.use_issue_links(&for_all_repositories(
            "PROJ-",
            "https://two.example/PROJ-<num>",
        ));
        assert_eq!(tracker(&build(&mut cache)), link("two.example"));
        cache.apply(answer(&request.links), now());
        assert_eq!(tracker(&build(&mut cache)), link("two.example"));
        assert!(!cache.wants(&r, now()), "no host is asked for that");

        // One for another tracker leaves the key what it was: known, without a link.
        cache.use_issue_links(&for_all_repositories("TICKET-", "https://t.example/<num>"));
        assert_eq!(tracker(&build(&mut cache)), Some(None));
    }

    #[test]
    fn a_closing_issue_keeps_only_a_web_address() {
        let r = row(1);
        let mut detail = detail_of(&r);
        detail.closing_issues = Known::Known(vec![
            IssueLink {
                display_key: "#5\u{0007}".to_string(),
                url: "javascript:alert(1)".to_string(),
                title: String::new(),
                state: None,
            },
            IssueLink {
                display_key: "\n".to_string(),
                url: "https://github.com/acme/app/issues/6".to_string(),
                title: "Dropped: no key".to_string(),
                state: None,
            },
        ]);
        let prepared = PreparedDetail::prepare(detail, &LinkResolver::default());
        let first = &prepared.linked_issues[0];
        assert_eq!(first.display_key, "#5");
        assert_eq!(first.url, None);
        assert_eq!(first.title, None);
        assert!(
            prepared
                .linked_issues
                .iter()
                .all(|issue| issue.title.as_deref() != Some("Dropped: no key"))
        );
    }

    #[test]
    fn the_view_while_the_details_are_on_their_way() {
        let r = requested_row();
        let mut cache = DetailCache::default();
        let empty = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        cache.mark_loading(&r);
        let loading = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        for view in [empty, loading] {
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
    fn the_view_of_details_older_than_the_row() {
        let mut r = requested_row();
        let mut cache = DetailCache::default();
        cache.apply(loaded(&r), now());
        r.item.updated_at += Duration::minutes(3);
        assert_eq!(
            DetailView::build(&r, &mut cache, "acme-reviewer", now()).status,
            DetailStatus::Loaded,
            "not asked yet"
        );
        cache.mark_loading(&r);
        let view = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        assert_eq!(view.status, DetailStatus::Refreshing);
        assert!(view.status_sentence().is_some());
        cache.apply(failed(&r, ProviderErrorKind::Other, None), now());
        let view = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        assert_eq!(
            view.status_sentence().as_deref(),
            Some(
                "GitHub could not be reached. These details were read before the pull request \
                 last changed."
            )
        );
        assert_eq!(
            view.branches, "main ← feature/PROJ-1234-login",
            "still shown"
        );
    }

    #[test]
    fn the_view_of_details_that_could_not_be_read() {
        let r = requested_row();
        let mut cache = DetailCache::default();
        cache.apply(failed(&r, ProviderErrorKind::NotFound, None), now());
        let view = DetailView::build(&r, &mut cache, "acme-reviewer", now());
        assert_eq!(
            view.status_sentence().as_deref(),
            Some("GitHub could not be reached. What the queue already knows is shown.")
        );
        assert_eq!(view.state.category, StateCategory::Open);
    }

    #[test]
    fn checks_in_words() {
        let line = |outcome| CheckLine {
            name: "ci".to_string(),
            outcome,
        };
        let known = Known::Known;
        assert_eq!(checks_text(&Known::Unknown, &[], 0), "checks not known");
        assert_eq!(checks_text(&known(CiRollup::None), &[], 0), "no checks");
        assert_eq!(
            checks_text(&known(CiRollup::Passing), &[line(CheckOutcome::Passed)], 1),
            "1 check passing"
        );
        assert_eq!(
            checks_text(
                &known(CiRollup::Pending),
                &[line(CheckOutcome::Pending), line(CheckOutcome::Neutral)],
                2
            ),
            "1 of 2 checks running"
        );
        // The failing check is among those not read: the host's verdict still says so.
        let passed = vec![line(CheckOutcome::Passed); 30];
        assert_eq!(
            checks_text(&known(CiRollup::Failing), &passed, 41),
            "checks failing · 41 checks"
        );
        let mut lines = passed.clone();
        lines[3] = line(CheckOutcome::Failed);
        assert_eq!(
            checks_text(&known(CiRollup::Failing), &lines, 41),
            "1 of the 30 shown failing · 41 checks"
        );
        // A count the host left out is never less than the lines read.
        assert_eq!(
            checks_text(&known(CiRollup::Passing), &passed[..2], 0),
            "2 checks passing"
        );
    }
}
