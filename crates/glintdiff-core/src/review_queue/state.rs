//! The Review Queue as both apps draw it: the listings of each account, what is being
//! refreshed, and what went wrong, filled by the events of a [`super::run::ReviewQueueRun`].
//!
//! - A view with [`Source::Involvement`] reads each account's involvement listing; a view with
//!   [`Source::Search`] reads the listing kept under its query text. Rows of all accounts show
//!   together, each evaluated with its own account's login as the viewer. An ad hoc filter
//!   narrows a view's rows in memory and never asks a host for anything.
//! - **A failed refresh never removes rows.** [`QueueEvent::Listed`] replaces a listing;
//!   [`QueueEvent::Failed`] keeps the old one and records the error on the account. The
//!   enrichment and local facts of rows that are listed again are carried over until new ones
//!   arrive, and an enrichment that does not know a fact leaves the one known before.
//! - A custom search cannot say whether a row is requested of the viewer through a team. A row
//!   of a custom-search listing that is also in the same account's involvement listing takes
//!   its involvement flags from there, so `why:` and `review-requested:@me` answer the same in
//!   every view.
//! - Freshness is per account and per source: a source counts as fresh for `refresh_after`
//!   once a run that finished asked for it, whether the host answered or not, so a host that
//!   fails is not asked again on every view switch. A run that finished drops the accounts of
//!   hosts it no longer asks: a host that left the configuration takes its rows with it.
//! - **A snoozed row is left out of every view** whose query and filter do not say
//!   `is:snoozed`, while its snooze holds ([`super::Snooze::holds`]). A snooze until tomorrow
//!   ends when [`ReviewQueue::expire_snoozes`] is told the time is past it; a snooze until the
//!   pull request changes ends as soon as a listing shows it updated. Snoozing asks no host.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};

use crate::activity::{Activity, ActivityKind};
use crate::comment_time::Clock;
use crate::error::Result;
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::review_queue::filters::Leaves;
use crate::review_queue::query::{HostSearch, SortKey, Source, Tri, ViewQuery};
use crate::review_queue::run::{LocalRequest, QueueEvent, QueueRequest, QueueStep};
use crate::review_queue::snooze::{Snooze, SnoozeChanges, SnoozeUntil, Snoozes, same_pull_request};
use crate::review_queue::{
    CiRollup, Involvement, Known, LocalFacts, QueueItem, QueueItemKey, QueueRow, ThreadCount,
};

/// What a header says about one account of a view.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountStatus {
    pub host: String,
    /// The login the account's credentials belong to, once the host said.
    pub login: Option<String>,
    /// When the view's listing of this account was fetched; `None` when it never was.
    pub fetched_at: Option<DateTime<Utc>>,
    /// A run is fetching for this account.
    pub refreshing: bool,
    /// How many rows the view's listing of this account holds, before the view filters them.
    pub listed: usize,
    /// The host had more rows than the queue lists.
    pub truncated: bool,
    /// What the last refresh of this account failed with. The rows from before stay.
    pub error: Option<ProviderError>,
}

/// A row of a view. `uncertain` is set when the view's query could not tell whether the row
/// belongs, because a fact it asks about is not known: such a row shows, marked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleRow<'a> {
    pub row: &'a QueueRow,
    pub uncertain: bool,
}

/// One listing of one account.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Listing {
    pub(super) rows: Vec<QueueRow>,
    /// The involvement flags the host listed each row with, before a custom-search row takes
    /// those of the involvement listing.
    pub(super) own_involvement: Vec<Involvement>,
    pub(super) fetched_at: DateTime<Utc>,
    pub(super) truncated: bool,
    /// Set when `[github]` settings changed so the next view check asks the hosts again while
    /// keeping `fetched_at` accurate for the rows still shown.
    pub(super) stale: bool,
}

impl Listing {
    pub(super) fn new(items: Vec<QueueItem>, fetched_at: DateTime<Utc>, truncated: bool) -> Self {
        let own_involvement = items.iter().map(|item| item.involvement).collect();
        Self {
            rows: items
                .into_iter()
                .map(|item| QueueRow {
                    item,
                    local: Known::Unknown,
                })
                .collect(),
            own_involvement,
            fetched_at,
            truncated,
            stale: false,
        }
    }

    /// The listed items with the involvement the host gave them: what a snapshot keeps.
    pub(super) fn own_items(&self) -> Vec<QueueItem> {
        self.rows
            .iter()
            .zip(&self.own_involvement)
            .map(|(row, own)| QueueItem {
                involvement: *own,
                ..row.item.clone()
            })
            .collect()
    }
}

/// When a run that finished last asked for each source. Kept in memory only.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Attempts {
    involvement: Option<DateTime<Utc>>,
    searches: BTreeMap<String, DateTime<Utc>>,
}

impl Attempts {
    fn of(&self, source: &SourceKey<'_>) -> Option<DateTime<Utc>> {
        match source {
            SourceKey::Involvement | SourceKey::Held => self.involvement,
            SourceKey::Search(text, _) => self.searches.get(*text).copied(),
        }
    }

    fn record(&mut self, run: &InFlight, at: DateTime<Utc>) {
        if run.involvement {
            self.involvement = Some(at);
        }
        for (text, _) in &run.searches {
            self.searches.insert(text.clone(), at);
        }
    }

    fn retain(&mut self, keep: &BTreeSet<&str>) {
        self.searches.retain(|text, _| keep.contains(text.as_str()));
    }
}

/// The queue of one (host, login).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Account {
    pub(super) host: String,
    pub(super) login: Option<String>,
    pub(super) involvement: Option<Listing>,
    /// Custom-search listings by the query text of their view.
    pub(super) searches: BTreeMap<String, Listing>,
    pub(super) refreshing: bool,
    /// The error and the `seq` of the run that reported it: a listing of that same run does
    /// not clear it, a later run's does.
    pub(super) error: Option<(u64, ProviderError)>,
    pub(super) attempts: Attempts,
}

impl Account {
    pub(super) fn new(host: &str, login: Option<String>) -> Self {
        Self {
            host: host.to_string(),
            login,
            involvement: None,
            searches: BTreeMap::new(),
            refreshing: false,
            error: None,
            attempts: Attempts::default(),
        }
    }

    /// The listing `source` reads. For [`SourceKey::Held`], which reads every listing, the
    /// involvement listing is the one whose age and state the header tells.
    fn listing(&self, source: &SourceKey<'_>) -> Option<&Listing> {
        match source {
            SourceKey::Involvement | SourceKey::Held => self.involvement.as_ref(),
            SourceKey::Search(text, _) => self.searches.get(*text),
        }
    }

    fn listings(&self) -> impl Iterator<Item = &Listing> {
        self.involvement.iter().chain(self.searches.values())
    }

    fn listings_mut(&mut self) -> impl Iterator<Item = &mut Listing> {
        self.involvement
            .iter_mut()
            .chain(self.searches.values_mut())
    }

    pub(super) fn is_on(&self, host: &str) -> bool {
        self.host.eq_ignore_ascii_case(host)
    }

    /// Gives the rows of every custom-search listing the involvement flags of the involvement
    /// listing where it has them, and their own where it does not.
    pub(super) fn sync_involvement(&mut self) {
        let shared: HashMap<(String, u64), Involvement> = self
            .involvement
            .as_ref()
            .map(|listing| {
                listing
                    .rows
                    .iter()
                    .map(|row| {
                        (
                            (
                                row.item.key.repo_path.to_ascii_lowercase(),
                                row.item.key.number,
                            ),
                            row.item.involvement,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        for listing in self.searches.values_mut() {
            for (row, own) in listing.rows.iter_mut().zip(&listing.own_involvement) {
                let key = (
                    row.item.key.repo_path.to_ascii_lowercase(),
                    row.item.key.number,
                );
                row.item.involvement = shared.get(&key).copied().unwrap_or(*own);
            }
        }
    }
}

/// A run that asks the hosts, asked for at `requested_at`, that has not finished.
#[derive(Clone, Debug, PartialEq)]
struct InFlight {
    seq: u64,
    requested_at: DateTime<Utc>,
    /// The hosts it said it asks, once it said.
    hosts: Option<Vec<String>>,
    /// The host and step it said it is at last.
    step: Option<(String, QueueStep)>,
    involvement: bool,
    searches: Vec<(String, HostSearch)>,
}

/// Which listing a view reads.
enum SourceKey<'q> {
    Involvement,
    Search(&'q str, HostSearch),
    /// Every listing, each row once: no host is asked for it.
    Held,
}

impl<'q> SourceKey<'q> {
    fn of(view: &'q ViewQuery) -> Option<Self> {
        Some(match view.source().ok()? {
            Source::Involvement => Self::Involvement,
            Source::Search(search) => Self::Search(search_key(view), search),
            Source::Held => Self::Held,
        })
    }
}

/// The key a custom-search view's listing is kept under: its query text.
fn search_key(view: &ViewQuery) -> &str {
    view.text().trim()
}

/// The Review Queue's listings and the state of their refresh, shared by every view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReviewQueue {
    pub(super) accounts: Vec<Account>,
    /// The `seq` of the last request handed out.
    seq: u64,
    inflight: Option<InFlight>,
    /// The `seq` of the local run on its way: it runs beside a network run, neither drops the
    /// other's events.
    local_seq: Option<u64>,
    /// The attempts of runs that found no account at all: no host configured, or none built.
    attempts: Attempts,
    /// The pull requests snoozed here. Kept in a file of their own
    /// ([`Self::save_snoozes`]), never in the snapshot.
    snoozes: Snoozes,
    /// What this process changed about the snoozes since they were last kept.
    snooze_changes: SnoozeChanges,
    /// Snoozed pull requests a listing fetched here stopped listing: their snoozes are dropped
    /// when the snoozes are next kept, if no listing holds them by then.
    unlisted: Vec<QueueItemKey>,
}

/// The answer of two queries a row has to belong to both of.
fn both(a: Tri, b: Tri) -> Tri {
    match (a, b) {
        (Tri::No, _) | (_, Tri::No) => Tri::No,
        (Tri::Yes, Tri::Yes) => Tri::Yes,
        _ => Tri::Unknown,
    }
}

impl ReviewQueue {
    /// The listings kept in `file` ([`crate::config_paths::ConfigPaths::review_queue_file`]),
    /// or none when it is missing, damaged or of another version.
    pub fn load(file: &Path) -> Self {
        super::snapshot::load(file)
    }

    /// Keeps the listings in `file`: never tokens, errors or local facts.
    pub fn save(&self, file: &Path) -> Result<()> {
        super::snapshot::save(self, file)
    }

    /// Removes the file the listings are kept in: for turning the queue off. No file is no
    /// error.
    pub fn delete(file: &Path) -> Result<()> {
        super::snapshot::delete(file)
    }

    /// What to fetch so `view` is fresh, or `None` when it is fresh enough and `force` is off.
    /// Marks the accounts as refreshing and returns a request with a new `seq`; the caller
    /// starts it with [`super::run::ReviewQueueRun::start`].
    ///
    /// A view is fresh when every account has its listing fetched, or its source asked for by
    /// a run that finished, within `refresh_after`, or when a run already fetching it has not
    /// finished. An account whose host said its request limit is used up until a later time
    /// counts as fresh until then. A request asks for the source the view needs, together with
    /// everything a network run that has not finished was asked for: that run's events are
    /// dropped from now on, and the new one fetches all of it again, because a source the old
    /// run already listed can still be waiting for its local join and enrichment, and a source
    /// it was forced to fetch stays forced. A local run on its way is left alone. `None` for a
    /// view whose query names no source.
    pub fn refresh_request(
        &mut self,
        view: &ViewQuery,
        now: DateTime<Utc>,
        refresh_after: Duration,
        force: bool,
    ) -> Option<QueueRequest> {
        let source = SourceKey::of(view)?;
        // The rows the queue holds are not fetched: no host is asked for them.
        if matches!(source, SourceKey::Held) {
            return None;
        }
        if !force {
            let fetching = self.inflight.as_ref().is_some_and(|run| match &source {
                SourceKey::Involvement => run.involvement,
                SourceKey::Held => false,
                SourceKey::Search(text, _) => run.searches.iter().any(|(t, _)| t == text),
            });
            if fetching || self.is_fresh(&source, now, refresh_after) {
                return None;
            }
        }
        let (mut involvement, mut searches) = self
            .inflight
            .take()
            .map(|run| (run.involvement, run.searches))
            .unwrap_or_default();
        match source {
            SourceKey::Involvement => involvement = true,
            SourceKey::Held => {}
            SourceKey::Search(text, search) => {
                if !searches.iter().any(|(t, _)| t == text) {
                    searches.push((text.to_string(), search));
                }
            }
        }
        self.seq += 1;
        self.inflight = Some(InFlight {
            seq: self.seq,
            requested_at: now,
            hosts: None,
            step: None,
            involvement,
            searches: searches.clone(),
        });
        for account in &mut self.accounts {
            account.refreshing = true;
        }
        Some(QueueRequest {
            seq: self.seq,
            involvement,
            searches,
        })
    }

    /// A local join of every row the queue holds, for the caller to start with
    /// [`super::run::ReviewQueueRun::start_local`]: no provider is built and no host is asked,
    /// so a queue loaded from its snapshot shows its local facts before any refresh. `None`
    /// when there are no rows. It runs beside a network run: a network run joins only the rows
    /// it lists, and neither drops the other's events. A local run that has not finished is
    /// dropped for the new one; one whose handle is dropped needs no cancelling. It marks
    /// nothing as refreshing and does not count as an attempt.
    pub fn local_request(&mut self) -> Option<LocalRequest> {
        let mut seen = HashSet::new();
        let keys: Vec<QueueItemKey> = self
            .accounts
            .iter()
            .flat_map(Account::listings)
            .flat_map(|listing| &listing.rows)
            .filter(|row| {
                seen.insert((
                    row.item.key.host.to_ascii_lowercase(),
                    row.item.key.repo_path.to_ascii_lowercase(),
                    row.item.key.number,
                ))
            })
            .map(|row| row.item.key.clone())
            .collect();
        if keys.is_empty() {
            return None;
        }
        self.seq += 1;
        self.local_seq = Some(self.seq);
        Some(LocalRequest {
            seq: self.seq,
            keys,
        })
    }

    fn is_fresh(
        &self,
        source: &SourceKey<'_>,
        now: DateTime<Utc>,
        refresh_after: Duration,
    ) -> bool {
        let refresh_after = TimeDelta::from_std(refresh_after).unwrap_or(TimeDelta::MAX);
        let recent = |at: DateTime<Utc>| {
            at.checked_add_signed(refresh_after)
                .is_none_or(|stale_at| now < stale_at)
        };
        if self.accounts.is_empty() {
            return self.attempts.of(source).is_some_and(recent);
        }
        self.accounts.iter().all(|account| {
            let rate_limited = account.error.as_ref().is_some_and(|(_, error)| {
                error.kind == ProviderErrorKind::RateLimited
                    && error.retry_at.is_some_and(|at| at > now)
            });
            rate_limited
                || account
                    .listing(source)
                    .is_some_and(|listing| !listing.stale && recent(listing.fetched_at))
                || account.attempts.of(source).is_some_and(recent)
        })
    }

    /// Marks every source as stale and clears previous attempt times and errors, so the next
    /// refresh check asks the hosts again: for when `[github]` settings changed (host, backend
    /// or token). Existing rows stay on screen until the new run answers.
    pub fn reset_freshness(&mut self) {
        self.attempts = Attempts::default();
        for account in &mut self.accounts {
            account.attempts = Attempts::default();
            account.error = None;
            for listing in account.listings_mut() {
                listing.stale = true;
            }
        }
    }

    /// For a caller that drops a network run before its [`QueueEvent::Finished`]: the queue
    /// stops saying it refreshes, and the events of that run are dropped from now on. Nothing
    /// counts as attempted and no account is dropped. A local run on its way is left alone.
    pub fn cancel_refresh(&mut self) {
        self.inflight = None;
        for account in &mut self.accounts {
            account.refreshing = false;
        }
    }

    /// Keeps the custom-search listings of `views` only: for after the configured views
    /// changed, so a view that was removed does not leave its listing in the snapshot.
    /// Returns whether a listing was dropped, so the caller saves the snapshot again.
    pub fn retain_views(&mut self, views: &[&ViewQuery]) -> bool {
        let keep: BTreeSet<&str> = views
            .iter()
            .filter(|view| matches!(view.source(), Ok(Source::Search(_))))
            .map(|view| search_key(view))
            .collect();
        let mut dropped = false;
        for account in &mut self.accounts {
            let before = account.searches.len();
            account
                .searches
                .retain(|text, _| keep.contains(text.as_str()));
            dropped |= account.searches.len() != before;
            account.attempts.retain(&keep);
        }
        self.attempts.retain(&keep);
        dropped
    }

    /// Gives `to`, a custom-search view made from the custom-search view `from` with more
    /// terms (Save as view: the view with the filter line), a copy of the listing `from` has,
    /// with when it was asked for. Every term of `to` is evaluated in memory, so the copy shows
    /// the rows that were on screen at once, offline too, and nothing is asked of a host until
    /// `to` is stale. Returns whether anything was copied, so the caller saves the snapshot.
    pub fn copy_search_listing(&mut self, from: &ViewQuery, to: &ViewQuery) -> bool {
        let (Ok(Source::Search(_)), Ok(Source::Search(_))) = (from.source(), to.source()) else {
            return false;
        };
        let (from, to) = (search_key(from).to_string(), search_key(to).to_string());
        if from == to {
            return false;
        }
        let mut copied = false;
        for account in &mut self.accounts {
            if let Some(listing) = account.searches.get(&from).cloned() {
                account.searches.insert(to.clone(), listing);
                copied = true;
            }
            if let Some(at) = account.attempts.searches.get(&from).copied() {
                account.attempts.searches.insert(to.clone(), at);
            }
        }
        if let Some(at) = self.attempts.searches.get(&from).copied() {
            self.attempts.searches.insert(to, at);
        }
        copied
    }

    /// Applies an event of the run with `seq`. Events of an older run are dropped. Returns
    /// whether anything a frontend draws changed.
    pub fn apply(&mut self, seq: u64, event: QueueEvent, now: DateTime<Utc>) -> bool {
        if self.local_seq == Some(seq) {
            return match event {
                QueueEvent::Local { updates } => self.learn_local(updates),
                QueueEvent::Finished => {
                    self.local_seq = None;
                    false
                }
                _ => false,
            };
        }
        let Some(run) = self.inflight.as_mut().filter(|run| run.seq == seq) else {
            return false;
        };
        match event {
            QueueEvent::Hosts { hosts } => {
                run.hosts = Some(hosts);
                false
            }
            QueueEvent::Progress { host, step } => {
                let changed = run.step.as_ref() != Some(&(host.clone(), step));
                run.step = Some((host, step));
                changed
            }
            QueueEvent::Viewer { host, login } => {
                self.account(&host, Some(&login));
                true
            }
            QueueEvent::Listed {
                host,
                login,
                search,
                items,
                truncated,
            } => {
                let account = self.account(&host, Some(&login));
                let mut listing = Listing::new(items, now, truncated);
                carry_over(account, &mut listing);
                let before = match search {
                    None => account.involvement.replace(listing),
                    Some(text) => account.searches.insert(text, listing),
                };
                account.sync_involvement();
                if account.error.as_ref().is_some_and(|(at, _)| *at < seq) {
                    account.error = None;
                }
                if !truncated
                    && let Some(before) = before
                    && !before.truncated
                {
                    self.note_unlisted(&host, &before);
                }
                true
            }
            QueueEvent::Enriched { host, updates } => {
                let Some(account) = self.accounts.iter_mut().find(|a| a.is_on(&host)) else {
                    return false;
                };
                let updates: HashMap<String, _> = updates.into_iter().collect();
                let mut changed = false;
                for listing in account.listings_mut() {
                    for row in &mut listing.rows {
                        let Some(update) = updates.get(&row.item.node_id) else {
                            continue;
                        };
                        changed |= learn(&mut row.item.threads, &update.threads);
                        changed |= learn(&mut row.item.ci, &update.ci);
                    }
                }
                changed
            }
            QueueEvent::Local { updates } => self.learn_local(updates),
            QueueEvent::Failed { host, error, .. } => {
                let account = self.account(&host, None);
                account.error = Some((seq, error));
                true
            }
            QueueEvent::Finished => {
                if let Some(run) = self.inflight.take() {
                    if let Some(hosts) = &run.hosts {
                        self.accounts
                            .retain(|account| hosts.iter().any(|host| account.is_on(host)));
                    }
                    for account in &mut self.accounts {
                        account.attempts.record(&run, run.requested_at);
                    }
                    self.attempts.record(&run, run.requested_at);
                }
                for account in &mut self.accounts {
                    account.refreshing = false;
                }
                true
            }
        }
    }

    /// Notes the snoozed pull requests of `before`, a listing of `host` that one fetched here
    /// took the place of, that no listing of the account holds any more. Only a listing
    /// fetched here says a pull request left: one read from the snapshot says nothing about
    /// what another instance, with other views, still lists.
    fn note_unlisted(&mut self, host: &str, before: &Listing) {
        if before.truncated {
            return;
        }
        let Some(account) = self.accounts.iter().find(|a| a.is_on(host)) else {
            return;
        };
        for row in &before.rows {
            let key = &row.item.key;
            let left = self.snoozes.get(key).is_some()
                && !account
                    .listings()
                    .flat_map(|listing| &listing.rows)
                    .any(|row| same_pull_request(&row.item.key, key))
                && !self.unlisted.iter().any(|k| same_pull_request(k, key));
            if left {
                self.unlisted.push(key.clone());
            }
        }
    }

    /// Gives the rows of `updates` their local facts, in every listing that has them.
    fn learn_local(&mut self, updates: Vec<(QueueItemKey, LocalFacts)>) -> bool {
        let mut changed = false;
        for (key, facts) in updates {
            let Some(account) = self.accounts.iter_mut().find(|a| a.is_on(&key.host)) else {
                continue;
            };
            for listing in account.listings_mut() {
                for row in &mut listing.rows {
                    if same_pull_request(&row.item.key, &key)
                        && row.local != Known::Known(facts.clone())
                    {
                        row.local = Known::Known(facts.clone());
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// Records that no clone of the repository of `key` was found here, the answer of a
    /// lookup made to open one of its rows: until a local join says otherwise the rows of that
    /// repository say so, and [`Self::next_after`] steps over them. Returns whether a row
    /// changed.
    pub fn note_no_clone(&mut self, key: &QueueItemKey) -> bool {
        let Some(account) = self.accounts.iter_mut().find(|a| a.is_on(&key.host)) else {
            return false;
        };
        let mut changed = false;
        for listing in account.listings_mut() {
            for row in &mut listing.rows {
                if !row.item.key.repo_path.eq_ignore_ascii_case(&key.repo_path) {
                    continue;
                }
                match &mut row.local {
                    Known::Known(local) if local.clone.is_none() => {}
                    Known::Known(local) => {
                        local.clone = None;
                        local.remote = None;
                        changed = true;
                    }
                    Known::Unknown => {
                        row.local = Known::Known(LocalFacts {
                            clone: None,
                            remote: None,
                            repository: None,
                            reviewed_files: 0,
                            flagged_files: 0,
                            open_comments: 0,
                            unpublished_comments: 0,
                            last_opened_head: None,
                        });
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// The account of `host`, made when there is none. A login other than the one the account
    /// has is another account: the first release shows the active account of each host only,
    /// so it takes the place of the one before.
    fn account(&mut self, host: &str, login: Option<&str>) -> &mut Account {
        let refreshing = self.inflight.is_some();
        let at = match self.accounts.iter().position(|a| a.is_on(host)) {
            Some(at) => at,
            None => {
                self.accounts.push(Account::new(host, None));
                self.accounts.len() - 1
            }
        };
        let account = &mut self.accounts[at];
        if let Some(login) = login {
            match &account.login {
                Some(known) if known == login => {}
                Some(_) => *account = Account::new(&account.host, Some(login.to_string())),
                None => account.login = Some(login.to_string()),
            }
        }
        account.refreshing = refreshing;
        account
    }

    /// Every row the queue holds, in every listing of every account; a row in two listings
    /// comes twice.
    pub fn all_rows(&self) -> impl Iterator<Item = &QueueRow> {
        self.accounts
            .iter()
            .flat_map(|account| account.listings())
            .flat_map(|listing| &listing.rows)
    }

    /// The row of the pull request `number` of `repo_path` on `host`, if a listing holds it.
    /// Hosts and repository paths compare without regard to case.
    pub fn find(&self, host: &str, repo_path: &str, number: u64) -> Option<&QueueRow> {
        self.all_rows().find(|row| {
            row.item.key.number == number
                && row.item.key.host.eq_ignore_ascii_case(host)
                && row.item.key.repo_path.eq_ignore_ascii_case(repo_path)
        })
    }

    /// The rows of `view`, narrowed by the ad hoc `filter` when there is one, sorted by the
    /// filter's `sort:` when it names one and by the view's otherwise. A row either query
    /// answers `No` for is left out; one that is kept although a query cannot answer for it is
    /// marked `uncertain`. The filter is evaluated in memory: it never asks a host, and its
    /// own source, if it names one, is not read.
    pub fn rows(&self, view: &ViewQuery, filter: Option<&ViewQuery>) -> Vec<VisibleRow<'_>> {
        let mut rows = self.visible(view, filter).unwrap_or_default();
        let (key, descending) = filter
            .and_then(ViewQuery::named_sort)
            .unwrap_or(view.sort());
        rows.sort_by(|a, b| compare(&a.row.item, &b.row.item, key, descending));
        rows
    }

    /// How many rows [`Self::rows`] gives; `None` while the view's listing was never fetched.
    pub fn count(&self, view: &ViewQuery, filter: Option<&ViewQuery>) -> Option<usize> {
        self.visible(view, filter).map(|rows| rows.len())
    }

    /// How many rows [`Self::rows`] would give for `view` with both `filter` and one of
    /// `added`, for each of them, in one pass over the rows the queue holds. No host is asked.
    pub fn leaves(
        &self,
        view: &ViewQuery,
        filter: &ViewQuery,
        added: &[&ViewQuery],
    ) -> Vec<Leaves> {
        let mut leaves = vec![Leaves::default(); added.len()];
        let shows_snoozed = view.shows_snoozed() || filter.shows_snoozed();
        self.each_listed(view, |row, viewer, snoozed| {
            let before = both(
                view.matches_with(row, viewer, snoozed),
                filter.matches_with(row, viewer, snoozed),
            );
            if before == Tri::No {
                return;
            }
            for (added, leaves) in added.iter().zip(&mut leaves) {
                if snoozed && !shows_snoozed && !added.shows_snoozed() {
                    continue;
                }
                match both(before, added.matches_with(row, viewer, snoozed)) {
                    Tri::No => {}
                    Tri::Yes => leaves.rows += 1,
                    Tri::Unknown => {
                        leaves.rows += 1;
                        leaves.unknown += 1;
                        for query in [view, filter, added] {
                            leaves.why.join(query.not_known(row, viewer, snoozed));
                        }
                    }
                }
            }
        });
        leaves
    }

    /// The rows of `view` and `filter`, unsorted; `None` while no account has the listing.
    /// A snoozed row is left out unless the view or the filter asks for snoozed rows.
    fn visible(&self, view: &ViewQuery, filter: Option<&ViewQuery>) -> Option<Vec<VisibleRow<'_>>> {
        let shows_snoozed = view.shows_snoozed() || filter.is_some_and(ViewQuery::shows_snoozed);
        let mut rows = Vec::new();
        let any = self.each_listed(view, |row, viewer, snoozed| {
            if snoozed && !shows_snoozed {
                return;
            }
            let answer = both(
                view.matches_with(row, viewer, snoozed),
                filter.map_or(Tri::Yes, |filter| filter.matches_with(row, viewer, snoozed)),
            );
            if answer != Tri::No {
                rows.push(VisibleRow {
                    row,
                    uncertain: answer == Tri::Unknown,
                });
            }
        });
        any.then_some(rows)
    }

    /// Hands every row of the listings `view` reads to `each`, with the login of its account
    /// and whether it is snoozed; `false` while no account has the listing.
    fn each_listed<'a>(
        &'a self,
        view: &ViewQuery,
        mut each: impl FnMut(&'a QueueRow, &str, bool),
    ) -> bool {
        let Some(source) = SourceKey::of(view) else {
            return false;
        };
        let mut any = false;
        for account in &self.accounts {
            let listed: Vec<&QueueRow> = match &source {
                SourceKey::Held => {
                    let mut seen = HashSet::new();
                    let rows: Vec<&QueueRow> = account
                        .listings()
                        .flat_map(|listing| &listing.rows)
                        .filter(|row| {
                            seen.insert((
                                row.item.key.repo_path.to_ascii_lowercase(),
                                row.item.key.number,
                            ))
                        })
                        .collect();
                    if account.listings().next().is_none() {
                        continue;
                    }
                    rows
                }
                _ => match account.listing(&source) {
                    Some(listing) => listing.rows.iter().collect(),
                    None => continue,
                },
            };
            any = true;
            // Index this account's snoozes and newest `updated_at` once per view instead of
            // scanning snoozes and listings for every row.
            let account_snoozes: HashMap<(String, u64), &Snooze> = if self.snoozes.is_empty() {
                HashMap::new()
            } else {
                self.snoozes
                    .iter()
                    .filter(|snooze| account.is_on(&snooze.key.host))
                    .map(|snooze| {
                        (
                            (snooze.key.repo_path.to_ascii_lowercase(), snooze.key.number),
                            snooze,
                        )
                    })
                    .collect()
            };
            let newest_updated: HashMap<(String, u64), DateTime<Utc>> =
                if account_snoozes.is_empty() {
                    HashMap::new()
                } else {
                    let mut newest: HashMap<(String, u64), DateTime<Utc>> =
                        HashMap::with_capacity(account_snoozes.len());
                    for row in account.listings().flat_map(|listing| &listing.rows) {
                        let key = (
                            row.item.key.repo_path.to_ascii_lowercase(),
                            row.item.key.number,
                        );
                        if account_snoozes.contains_key(&key) {
                            newest
                                .entry(key)
                                .and_modify(|at| {
                                    if row.item.updated_at > *at {
                                        *at = row.item.updated_at;
                                    }
                                })
                                .or_insert(row.item.updated_at);
                        }
                    }
                    newest
                };
            let viewer = account.login.as_deref().unwrap_or_default();
            for row in listed {
                let snoozed = if account_snoozes.is_empty() {
                    false
                } else {
                    let key = (
                        row.item.key.repo_path.to_ascii_lowercase(),
                        row.item.key.number,
                    );
                    account_snoozes.get(&key).is_some_and(|snooze| {
                        let updated_at = newest_updated
                            .get(&key)
                            .copied()
                            .unwrap_or(row.item.updated_at);
                        holds_updated(snooze, updated_at)
                    })
                };
                each(row, viewer, snoozed);
            }
        }
        any
    }

    /// The row after `current` in `view` under `filter`, in the order [`Self::rows`] gives,
    /// that "Next in Review Queue" opens: rows whose repository is known to have no clone here
    /// are skipped, and so is `current` itself. When `current` is not among the rows (it was
    /// snoozed, or the view moved on), the first row that can be opened is next. `None` when
    /// nothing comes after it. Nothing is asked of a host, and the queue does not wrap around.
    pub fn next_after(
        &self,
        view: &ViewQuery,
        filter: Option<&ViewQuery>,
        current: Option<&QueueItemKey>,
    ) -> Option<&QueueRow> {
        let rows = self.rows(view, filter);
        let is_current =
            |row: &QueueRow| current.is_some_and(|key| same_pull_request(&row.item.key, key));
        let start = rows
            .iter()
            .position(|visible| is_current(visible.row))
            .map_or(0, |at| at + 1);
        rows[start..].iter().map(|visible| visible.row).find(|row| {
            !is_current(row) && !matches!(&row.local, Known::Known(local) if local.clone.is_none())
        })
    }

    // ----- Snoozing ------------------------------------------------------------------------

    /// The snoozes the queue holds.
    pub fn snoozes(&self) -> &Snoozes {
        &self.snoozes
    }

    /// Takes the snoozes read from their file ([`Snoozes::load`]) in place of those held.
    pub fn set_snoozes(&mut self, snoozes: Snoozes) {
        self.snoozes = snoozes;
    }

    /// Snoozes the pull request `key` until `until`, worked out from `clock`: it leaves every
    /// view but those that ask for snoozed rows. A snooze until it changes takes the newest
    /// `updated_at` any listing has for it. Returns `false` when no listing holds it. Nothing
    /// is written to its host; the caller keeps the snoozes with [`Self::save_snoozes`].
    pub fn snooze(&mut self, key: &QueueItemKey, until: SnoozeUntil, clock: &Clock) -> bool {
        let Some(item) = self.held_item(key).cloned() else {
            return false;
        };
        self.snoozes.snooze(&item, until, clock);
        self.snooze_changes
            .record(&item.key, self.snoozes.get(&item.key).cloned());
        true
    }

    /// Brings the pull request `key` back into its views. Returns whether it was snoozed.
    pub fn unsnooze(&mut self, key: &QueueItemKey) -> bool {
        if !self.snoozes.remove(key) {
            return false;
        }
        self.snooze_changes.record(key, None);
        true
    }

    /// The snooze of `key` while it holds, for the words a row shows about it.
    pub fn snooze_of(&self, key: &QueueItemKey) -> Option<&Snooze> {
        let snooze = self.snoozes.get(key)?;
        let item = self.held_item(key)?;
        holds_listed(snooze, item).then_some(snooze)
    }

    /// Adopts `snoozes` returned by an off-thread [`SnoozeChanges::save`], reapplying any
    /// changes made here while the save was in flight so neither another instance's snoozes
    /// nor newer local changes are lost. Returns whether the held snoozes changed.
    pub fn adopt_saved_snoozes(&mut self, mut snoozes: Snoozes) -> bool {
        snoozes.apply(&self.snooze_changes);
        if self.snoozes == snoozes {
            return false;
        }
        self.snoozes = snoozes;
        true
    }

    /// Puts `earlier` changes back ahead of any changes made since they were taken, for a
    /// caller whose off-thread [`SnoozeChanges::save`] failed.
    pub fn restore_snooze_changes(&mut self, earlier: SnoozeChanges) {
        self.snooze_changes.after(earlier);
    }

    /// Ends the snoozes that are over at `now`: those until a time that has come, and those
    /// until a change whose pull request a listing shows updated. Returns whether any ended,
    /// so the caller saves the snoozes and works the rows out again.
    pub fn expire_snoozes(&mut self, now: DateTime<Utc>) -> bool {
        let ended: Vec<QueueItemKey> = self
            .snoozes
            .iter()
            .filter(|snooze| match self.held_item(&snooze.key) {
                Some(item) => !snooze.holds(item, now),
                // A pull request no listing holds is not decided here; only its time can end.
                None => matches!(snooze.end, super::SnoozeEnd::At { at } if at <= now),
            })
            .map(|snooze| snooze.key.clone())
            .collect();
        for key in &ended {
            self.snoozes.remove(key);
            self.snooze_changes.record(key, None);
        }
        !ended.is_empty()
    }

    /// Whether the snoozes changed here since they were last kept: one was made, ended or
    /// taken back, or a listing fetched here stopped listing a snoozed pull request.
    pub fn has_snooze_changes(&self) -> bool {
        !self.snooze_changes.is_empty() || !self.unlisted.is_empty()
    }

    /// Hands over what changed about the snoozes since they were last kept, for a caller that
    /// keeps them off its own thread with [`SnoozeChanges::save`]. The snoozes of pull
    /// requests a listing fetched here stopped listing, and no listing holds, end with it.
    pub fn take_snooze_changes(&mut self) -> SnoozeChanges {
        for key in std::mem::take(&mut self.unlisted) {
            if self.held_item(&key).is_none() && self.snoozes.remove(&key) {
                self.snooze_changes.record(&key, None);
            }
        }
        std::mem::take(&mut self.snooze_changes)
    }

    /// Keeps the snoozes in `file` ([`crate::config_paths::ConfigPaths::review_queue_snooze_file`]):
    /// the file is read again and only what changed here is applied to it, so the snoozes
    /// another instance kept meanwhile stay, and the queue takes them. Those whose time has
    /// come at `now` are left out. Nothing is written when nothing changed here.
    pub fn save_snoozes(&mut self, file: &Path, now: DateTime<Utc>) -> Result<()> {
        let changes = self.take_snooze_changes();
        if changes.is_empty() {
            return Ok(());
        }
        match changes.save(file, now) {
            Ok(snoozes) => {
                self.snoozes = snoozes;
                Ok(())
            }
            Err(e) => {
                // Kept for the next try.
                self.snooze_changes.after(changes);
                Err(e)
            }
        }
    }

    /// The item of `key` in the listings of its host: where more than one lists it, the one
    /// with the newest `updated_at`, which is what a snooze until it changes is judged by.
    fn held_item(&self, key: &QueueItemKey) -> Option<&QueueItem> {
        let account = self.accounts.iter().find(|a| a.is_on(&key.host))?;
        account
            .listings()
            .flat_map(|listing| &listing.rows)
            .map(|row| &row.item)
            .filter(|item| same_pull_request(&item.key, key))
            .max_by_key(|item| item.updated_at)
    }

    /// What each account's header says for `view`.
    pub fn accounts(&self, view: &ViewQuery) -> Vec<AccountStatus> {
        let source = SourceKey::of(view);
        self.accounts
            .iter()
            .map(|account| {
                let listing = source.as_ref().and_then(|source| account.listing(source));
                AccountStatus {
                    host: account.host.clone(),
                    login: account.login.clone(),
                    fetched_at: listing.map(|listing| listing.fetched_at),
                    refreshing: account.refreshing,
                    listed: listing.map_or(0, |listing| listing.rows.len()),
                    truncated: listing.is_some_and(|listing| listing.truncated),
                    error: account.error.as_ref().map(|(_, error)| error.clone()),
                }
            })
            .collect()
    }

    /// What the network run on its way is doing, for the indicator of both apps: finding the
    /// accounts (which can run `gh`), then per host the login, the listings, the local join,
    /// and the enrichment counted in rows. `None` when no network run is on its way; a local
    /// run asks no host and has none.
    pub fn activity(&self) -> Option<Activity> {
        let run = self.inflight.as_ref()?;
        let kind = ActivityKind::ReviewQueue;
        Some(match &run.step {
            None => Activity::new(kind, "Finding GitHub accounts"),
            Some((host, QueueStep::Viewer)) => {
                Activity::new(kind, format!("Checking the login for {host}"))
            }
            Some((host, QueueStep::Listing)) => {
                Activity::new(kind, format!("Listing pull requests on {host}"))
            }
            Some((_, QueueStep::Joining)) => {
                Activity::new(kind, "Matching pull requests with local clones")
            }
            Some((host, QueueStep::Enriching { done, total })) => {
                Activity::new(kind, format!("Fetching checks and threads on {host}"))
                    .with_progress(*done, *total)
            }
        })
    }

    /// One line about how fresh `view` is: `updated 4m ago`, `refreshing…`, or why the last
    /// refresh failed and how old the rows shown are. With more than one account each part
    /// names its host.
    pub fn status_line(&self, view: &ViewQuery, clock: &Clock) -> String {
        let accounts = self.accounts(view);
        if accounts.is_empty() {
            return if self.inflight.is_some() {
                "refreshing…".to_string()
            } else {
                "not updated yet".to_string()
            };
        }
        let lines: Vec<String> = accounts
            .iter()
            .map(|account| account_line(account, clock))
            .collect();
        if let [line] = lines.as_slice() {
            return line.clone();
        }
        accounts
            .iter()
            .zip(lines)
            .map(|(account, line)| format!("{}: {line}", account.host))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// Takes what `update` knows into `fact`; a fact it does not know leaves the one known
/// before. Returns whether `fact` changed.
fn learn<T: Clone + PartialEq>(fact: &mut Known<T>, update: &Known<T>) -> bool {
    if *update == Known::Unknown || fact == update {
        return false;
    }
    *fact = update.clone();
    true
}

/// Whether `snooze` still hides a listed `item`. A snooze until tomorrow holds until
/// [`ReviewQueue::expire_snoozes`] ends it: the rows of a view do not depend on the time they
/// are worked out at.
fn holds_listed(snooze: &Snooze, item: &QueueItem) -> bool {
    holds_updated(snooze, item.updated_at)
}

fn holds_updated(snooze: &Snooze, updated_at: DateTime<Utc>) -> bool {
    match snooze.end {
        super::SnoozeEnd::Changed { updated_at: at } => updated_at <= at,
        super::SnoozeEnd::At { .. } => true,
    }
}

/// Gives the rows of `listing` the enrichment and local facts the same rows had in any listing
/// of `account`, where the host did not send new ones. Facts are merged per field across
/// listings so an unenriched row in one listing does not overwrite a known fact from another.
fn carry_over(account: &Account, listing: &mut Listing) {
    struct Carried<'a> {
        threads: Option<&'a Known<ThreadCount>>,
        ci: Option<&'a Known<CiRollup>>,
        local: Option<&'a Known<LocalFacts>>,
    }
    let mut known: HashMap<(String, u64), Carried<'_>> = HashMap::new();
    for existing in account.listings().flat_map(|listing| &listing.rows) {
        let key = (
            existing.item.key.repo_path.to_ascii_lowercase(),
            existing.item.key.number,
        );
        let entry = known.entry(key).or_insert(Carried {
            threads: None,
            ci: None,
            local: None,
        });
        if entry.threads.is_none() && existing.item.threads != Known::Unknown {
            entry.threads = Some(&existing.item.threads);
        }
        if entry.ci.is_none() && existing.item.ci != Known::Unknown {
            entry.ci = Some(&existing.item.ci);
        }
        if entry.local.is_none() && existing.local != Known::Unknown {
            entry.local = Some(&existing.local);
        }
    }
    for row in &mut listing.rows {
        let key = (
            row.item.key.repo_path.to_ascii_lowercase(),
            row.item.key.number,
        );
        let Some(before) = known.get(&key) else {
            continue;
        };
        if row.item.threads == Known::Unknown
            && let Some(threads) = before.threads
        {
            row.item.threads = threads.clone();
        }
        if row.item.ci == Known::Unknown
            && let Some(ci) = before.ci
        {
            row.item.ci = ci.clone();
        }
        if row.local == Known::Unknown
            && let Some(local) = before.local
        {
            row.local = local.clone();
        }
    }
}

/// The order of a view's rows. A row of unknown size sorts after the others whichever way the
/// sizes go; ties go by host, repository and number.
fn compare(a: &QueueItem, b: &QueueItem, key: SortKey, descending: bool) -> Ordering {
    let directed = |ordering: Ordering| {
        if descending {
            ordering.reverse()
        } else {
            ordering
        }
    };
    let primary = match key {
        SortKey::Updated => directed(a.updated_at.cmp(&b.updated_at)),
        SortKey::Created => directed(a.created_at.cmp(&b.created_at)),
        SortKey::Size => {
            let size = |item: &QueueItem| {
                item.size
                    .map(|size| u64::from(size.additions) + u64::from(size.deletions))
            };
            match (size(a), size(b)) {
                (Some(a), Some(b)) => directed(a.cmp(&b)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        SortKey::Repo => directed(
            a.key
                .repo_path
                .to_lowercase()
                .cmp(&b.key.repo_path.to_lowercase())
                .then(a.key.number.cmp(&b.key.number)),
        ),
    };
    primary
        .then_with(|| a.key.host.cmp(&b.key.host))
        .then_with(|| a.key.repo_path.cmp(&b.key.repo_path))
        .then_with(|| a.key.number.cmp(&b.key.number))
}

/// The status of one account as a line.
fn account_line(account: &AccountStatus, clock: &Clock) -> String {
    if account.refreshing {
        return "refreshing…".to_string();
    }
    let mut parts = Vec::new();
    match (&account.error, account.fetched_at) {
        (Some(error), fetched_at) => {
            parts.push(error_text(error, clock));
            if let Some(at) = fetched_at {
                parts.push(format!("showing rows from {}", clock.short(at)));
            }
        }
        (None, Some(at)) => parts.push(format!("updated {}", clock.short(at))),
        (None, None) => parts.push("not updated yet".to_string()),
    }
    if account.truncated {
        parts.push(format!("{} listed, the host has more", account.listed));
    }
    parts.join(" · ")
}

/// What an account's failure says in the status line, without the full stop a line with more
/// after it does not take.
fn error_text(error: &ProviderError, clock: &Clock) -> String {
    if error.kind == ProviderErrorKind::RateLimited {
        let host = host_name(error);
        return match error.retry_at {
            Some(at) if at > clock.now() => format!(
                "{host}'s request limit is used up until {}",
                clock.time_of_day(at)
            ),
            Some(_) => format!("{host}'s request limit was used up"),
            None => format!("{host}'s request limit is used up"),
        };
    }
    error
        .message
        .trim_end()
        .strip_suffix('.')
        .unwrap_or(error.message.trim_end())
        .to_string()
}

/// The host a failure names, the way a sentence names it.
fn host_name(error: &ProviderError) -> String {
    if error.provider.starts_with("github") {
        return "GitHub".to_string();
    }
    error.host.clone().unwrap_or_else(|| error.provider.clone())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::review_queue::local::LocalScan;
    use crate::review_queue::provider::QueueEnrichment;
    use crate::review_queue::run::tests::{enrichment, item};
    use crate::review_queue::run::{QueuePart, ReviewQueueRun};
    use crate::review_queue::{CiRollup, DiffSize, LocalFacts, Snoozes, ThreadCount};

    const FRESH: Duration = Duration::from_secs(30 * 60);

    fn at(minute: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, 10, 0, 0).unwrap() + TimeDelta::minutes(minute)
    }

    fn view(text: &str) -> ViewQuery {
        ViewQuery::parse(text).unwrap()
    }

    fn requested(host: &str, repo: &str, number: u64) -> QueueItem {
        let mut item = item(host, repo, number);
        item.involvement.review_requested = true;
        item
    }

    fn listed(host: &str, search: Option<&str>, items: Vec<QueueItem>) -> QueueEvent {
        QueueEvent::Listed {
            host: host.to_string(),
            login: "acme-reviewer".to_string(),
            search: search.map(str::to_string),
            items,
            truncated: false,
        }
    }

    fn rate_limit(until: Option<DateTime<Utc>>) -> ProviderError {
        ProviderError {
            provider: "github".to_string(),
            host: Some("github.com".to_string()),
            kind: ProviderErrorKind::RateLimited,
            retry_at: until,
            message: "GitHub's request limit is used up until 14:32. Try again then.".to_string(),
        }
    }

    fn failed(host: &str, error: ProviderError) -> QueueEvent {
        QueueEvent::Failed {
            host: host.to_string(),
            part: QueuePart::List,
            error,
        }
    }

    /// A queue whose involvement listing of github.com was fetched at `at(0)`.
    fn filled(items: Vec<QueueItem>) -> ReviewQueue {
        let mut queue = ReviewQueue::default();
        let request = queue
            .refresh_request(&view("review-requested:@me"), at(0), FRESH, false)
            .unwrap();
        for event in [listed("github.com", None, items), QueueEvent::Finished] {
            assert!(queue.apply(request.seq, event, at(0)));
        }
        queue
    }

    fn numbers(rows: &[VisibleRow<'_>]) -> Vec<u64> {
        rows.iter().map(|row| row.row.item.key.number).collect()
    }

    #[test]
    fn the_activity_follows_the_run_and_ends_with_it_or_its_cancellation() {
        let involvement = view("review-requested:@me");
        let mut queue = ReviewQueue::default();
        assert_eq!(queue.activity(), None);
        let request = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        assert_eq!(
            queue.activity().map(|a| a.text()).as_deref(),
            Some("Finding GitHub accounts…")
        );
        let progress = |step| QueueEvent::Progress {
            host: "github.com".to_string(),
            step,
        };
        assert!(queue.apply(request.seq, progress(QueueStep::Listing), at(0)));
        assert_eq!(
            queue.activity().map(|a| a.text()).as_deref(),
            Some("Listing pull requests on github.com…")
        );
        // The same step again changes nothing a frontend draws.
        assert!(!queue.apply(request.seq, progress(QueueStep::Listing), at(0)));
        let enriching = QueueStep::Enriching {
            done: 20,
            total: 45,
        };
        assert!(queue.apply(request.seq, progress(enriching), at(0)));
        let activity = queue.activity().unwrap();
        assert_eq!(activity.kind, ActivityKind::ReviewQueue);
        assert_eq!(
            activity.text(),
            "Fetching checks and threads on github.com 20/45"
        );
        // An older run's progress is dropped.
        assert!(!queue.apply(request.seq - 1, progress(QueueStep::Viewer), at(0)));
        queue.apply(request.seq, QueueEvent::Finished, at(0));
        assert_eq!(queue.activity(), None);

        // A run dropped before it finished leaves nothing on screen.
        let forced = queue
            .refresh_request(&involvement, at(0), FRESH, true)
            .unwrap();
        queue.apply(forced.seq, progress(QueueStep::Viewer), at(0));
        assert!(queue.activity().is_some());
        queue.cancel_refresh();
        assert_eq!(queue.activity(), None);

        // A local run asks no host and shows nothing.
        let _ = queue.local_request();
        assert_eq!(queue.activity(), None);
    }

    #[test]
    fn a_refresh_is_asked_for_when_stale_or_forced_and_only_for_the_view_source() {
        let involvement = view("review-requested:@me");
        let mine = view("author:@me sort:repo");
        let mut queue = ReviewQueue::default();

        // Never fetched: stale.
        let request = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        assert_eq!(request.seq, 1);
        assert!(request.involvement);
        assert!(request.searches.is_empty());
        // The same view while that run is on its way: nothing more.
        assert_eq!(
            queue.refresh_request(&involvement, at(0), FRESH, false),
            None
        );
        queue.apply(
            1,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 1)],
            ),
            at(0),
        );
        queue.apply(1, QueueEvent::Finished, at(0));

        // Inside `refresh_after`: fresh.
        assert_eq!(
            queue.refresh_request(&involvement, at(29), FRESH, false),
            None
        );
        // Stale, and forced.
        let stale = queue
            .refresh_request(&involvement, at(30), FRESH, false)
            .unwrap();
        assert_eq!(stale.seq, 2);
        assert!(stale.involvement && stale.searches.is_empty());
        queue.apply(2, QueueEvent::Finished, at(30));
        let forced = queue
            .refresh_request(&involvement, at(1), FRESH, true)
            .unwrap();
        assert_eq!(forced.seq, 3);
        queue.apply(3, QueueEvent::Finished, at(1));

        // A custom search asks for its own listing only, under its query text.
        let search = queue.refresh_request(&mine, at(1), FRESH, false).unwrap();
        assert!(!search.involvement);
        assert_eq!(search.searches.len(), 1);
        assert_eq!(search.searches[0].0, "author:@me sort:repo");
        assert!(queue.accounts(&mine)[0].refreshing);
        // Another view's refresh while it runs asks for both, and the older run is dropped.
        let both = queue
            .refresh_request(&involvement, at(1), FRESH, true)
            .unwrap();
        assert!(both.involvement);
        assert_eq!(both.searches.len(), 1);
        assert!(!queue.apply(search.seq, QueueEvent::Finished, at(1)));
        assert!(queue.accounts(&mine)[0].refreshing);
        assert!(queue.apply(both.seq, QueueEvent::Finished, at(1)));
        assert!(!queue.accounts(&mine)[0].refreshing);

        // A query that names no source asks for nothing.
        assert_eq!(
            queue.refresh_request(&view("threads:unresolved"), at(1), FRESH, true),
            None
        );
    }

    #[test]
    fn a_rate_limit_waits_for_its_time_unless_forced() {
        let involvement = view("review-requested:@me");
        let mut queue = filled(vec![requested("github.com", "acme/app", 1)]);
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, false)
            .unwrap();
        queue.apply(
            request.seq,
            failed("github.com", rate_limit(Some(at(90)))),
            at(40),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(40));
        assert_eq!(
            queue.refresh_request(&involvement, at(60), FRESH, false),
            None
        );
        assert!(
            queue
                .refresh_request(&involvement, at(60), FRESH, true)
                .is_some()
        );
        queue.cancel_refresh();
        assert!(
            queue
                .refresh_request(&involvement, at(91), FRESH, false)
                .is_some()
        );
    }

    #[test]
    fn events_of_an_older_run_are_dropped() {
        let involvement = view("review-requested:@me");
        let mut queue = ReviewQueue::default();
        let old = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        let new = queue
            .refresh_request(&involvement, at(0), FRESH, true)
            .unwrap();
        assert!(!queue.apply(
            old.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 1)]
            ),
            at(0)
        ));
        assert_eq!(queue.count(&involvement, None), None);
        assert!(queue.apply(
            new.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 2)]
            ),
            at(0)
        ));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [2]);
        // Nor does a finished run take events.
        queue.apply(new.seq, QueueEvent::Finished, at(0));
        assert!(!queue.apply(new.seq, listed("github.com", None, Vec::new()), at(0)));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [2]);
    }

    #[test]
    fn a_failed_listing_keeps_the_rows_and_a_later_listing_clears_the_error() {
        let involvement = view("review-requested:@me");
        let mut queue = filled(vec![requested("github.com", "acme/app", 1)]);
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, false)
            .unwrap();
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(40))),
            "refreshing…"
        );
        queue.apply(
            request.seq,
            failed("github.com", rate_limit(Some(at(60)))),
            at(40),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(40));

        assert_eq!(numbers(&queue.rows(&involvement, None)), [1]);
        let status = &queue.accounts(&involvement)[0];
        assert_eq!(
            status.error.as_ref().unwrap().kind,
            ProviderErrorKind::RateLimited
        );
        assert_eq!(status.fetched_at, Some(at(0)));
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(42))),
            "GitHub's request limit is used up until 11:00 · showing rows from 42m ago"
        );

        // The failed attempt counts as one: not asked again before `refresh_after` is over.
        assert_eq!(
            queue.refresh_request(&involvement, at(61), FRESH, false),
            None
        );
        let request = queue
            .refresh_request(&involvement, at(71), FRESH, false)
            .unwrap();
        queue.apply(
            request.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 3)],
            ),
            at(71),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(71));
        assert_eq!(queue.accounts(&involvement)[0].error, None);
        assert_eq!(numbers(&queue.rows(&involvement, None)), [3]);
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(75))),
            "updated 4m ago"
        );
    }

    #[test]
    fn a_listing_of_the_same_run_does_not_clear_its_own_error() {
        let mine = view("author:@me");
        let involvement = view("review-requested:@me");
        let mut queue = ReviewQueue::default();
        queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        let request = queue.refresh_request(&mine, at(0), FRESH, true).unwrap();
        let error = ProviderError {
            kind: ProviderErrorKind::Unreachable,
            retry_at: None,
            message: "GitHub could not be reached. Check your connection and try again.".into(),
            ..rate_limit(None)
        };
        queue.apply(request.seq, failed("github.com", error), at(0));
        queue.apply(
            request.seq,
            listed("github.com", Some("author:@me"), Vec::new()),
            at(0),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(0));
        assert!(queue.accounts(&involvement)[0].error.is_some());
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(1))),
            "GitHub could not be reached. Check your connection and try again"
        );
        assert_eq!(queue.count(&involvement, None), None);
        assert_eq!(queue.count(&mine, None), Some(0));
    }

    #[test]
    fn rows_hide_no_keep_unknown_as_uncertain_and_sort_by_the_view() {
        let mut a = requested("github.com", "acme/zeta", 1);
        a.threads = Known::Known(ThreadCount {
            unresolved: 0,
            total: 2,
        });
        a.size = Some(DiffSize {
            additions: 10,
            deletions: 0,
            changed_files: 1,
        });
        let mut b = requested("github.com", "acme/alpha", 2);
        b.threads = Known::Known(ThreadCount {
            unresolved: 3,
            total: 3,
        });
        b.size = Some(DiffSize {
            additions: 500,
            deletions: 5,
            changed_files: 9,
        });
        let c = requested("github.com", "acme/mid", 3); // threads unknown, size unknown
        let queue = filled(vec![a, b, c]);

        let resolved = view("review-requested:@me threads:resolved");
        let rows = queue.rows(&resolved, None);
        assert_eq!(numbers(&rows), [3, 1]);
        assert_eq!(
            rows.iter().map(|row| row.uncertain).collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(queue.count(&resolved, None), Some(2));

        assert_eq!(numbers(&queue.rows(&view("in:queue"), None)), [3, 2, 1]);
        assert_eq!(
            numbers(&queue.rows(&view("in:queue sort:updated-asc"), None)),
            [1, 2, 3]
        );
        assert_eq!(
            numbers(&queue.rows(&view("in:queue sort:size"), None)),
            [2, 1, 3]
        );
        assert_eq!(
            numbers(&queue.rows(&view("in:queue sort:size-asc"), None)),
            [1, 2, 3]
        );
        assert_eq!(
            numbers(&queue.rows(&view("in:queue sort:repo-asc"), None)),
            [2, 3, 1]
        );
    }

    #[test]
    fn enrichment_and_local_facts_fill_rows_and_carry_over_a_refresh() {
        let involvement = view("review-requested:@me");
        let mut queue = filled(Vec::new());
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, false)
            .unwrap();
        let one = requested("github.com", "acme/app", 1);
        let two = requested("github.com", "acme/app", 2);
        queue.apply(
            request.seq,
            listed("github.com", None, vec![one.clone(), two.clone()]),
            at(40),
        );
        let facts = LocalFacts {
            clone: None,
            remote: None,
            repository: None,
            reviewed_files: 0,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 0,
            last_opened_head: None,
        };
        assert!(queue.apply(
            request.seq,
            QueueEvent::Local {
                updates: vec![(one.key.clone(), facts.clone())],
            },
            at(40)
        ));
        assert!(queue.apply(
            request.seq,
            QueueEvent::Enriched {
                host: "github.com".to_string(),
                updates: vec![(one.node_id.clone(), enrichment(2))],
            },
            at(40)
        ));
        // The same facts again change nothing a frontend draws.
        assert!(!queue.apply(
            request.seq,
            QueueEvent::Enriched {
                host: "github.com".to_string(),
                updates: vec![(one.node_id.clone(), enrichment(2))],
            },
            at(40)
        ));
        queue.apply(request.seq, QueueEvent::Finished, at(40));

        // Listed again with nothing known: what was known stays until new facts arrive.
        let request = queue
            .refresh_request(&involvement, at(80), FRESH, false)
            .unwrap();
        let two_key = two.key.clone();
        queue.apply(
            request.seq,
            listed("github.com", None, vec![one.clone(), two]),
            at(80),
        );
        let rows = queue.rows(&involvement, None);
        let first = rows.iter().find(|row| row.row.item.key == one.key).unwrap();
        assert_eq!(first.row.local, Known::Known(facts.clone()));
        assert_eq!(first.row.item.threads, enrichment(2).threads);
        assert_eq!(first.row.item.ci, Known::Known(CiRollup::Passing));
        let second = rows.iter().find(|row| row.row.item.key != one.key).unwrap();
        assert_eq!(second.row.local, Known::Unknown);
        assert_eq!(second.row.item.threads, Known::Unknown);
        queue.apply(
            request.seq,
            QueueEvent::Enriched {
                host: "github.com".to_string(),
                updates: vec![(
                    one.node_id.clone(),
                    QueueEnrichment {
                        threads: Known::Unknown,
                        ci: Known::Known(CiRollup::Failing),
                    },
                )],
            },
            at(80),
        );
        let rows = queue.rows(&involvement, None);
        let first = rows.iter().find(|row| row.row.item.key == one.key).unwrap();
        assert_eq!(first.row.item.ci, Known::Known(CiRollup::Failing));
        // A count the enrichment did not know is not forgotten.
        assert_eq!(first.row.item.threads, enrichment(2).threads);

        // Local facts find their row whatever the case of the host's name.
        let mut key = two_key.clone();
        key.host = "GitHub.com".to_string();
        let facts = LocalFacts {
            open_comments: 4,
            ..facts
        };
        assert!(queue.apply(
            request.seq,
            QueueEvent::Local {
                updates: vec![(key, facts.clone())],
            },
            at(80)
        ));
        let rows = queue.rows(&involvement, None);
        let second = rows.iter().find(|row| row.row.item.key == two_key).unwrap();
        assert_eq!(second.row.local, Known::Known(facts));
    }

    #[test]
    fn a_custom_search_row_takes_its_involvement_from_the_involvement_listing() {
        let mine = view("author:@me why:team");
        let mut queue = filled(vec![requested("github.com", "acme/app", 1)]);
        let request = queue.refresh_request(&mine, at(1), FRESH, false).unwrap();
        // The search knows nothing of a request through a team.
        queue.apply(
            request.seq,
            listed(
                "github.com",
                Some("author:@me why:team"),
                vec![
                    item("github.com", "acme/app", 1),
                    item("github.com", "acme/app", 2),
                ],
            ),
            at(1),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(1));
        let rows = queue.rows(&view("author:@me why:team"), None);
        // `author:@me` fails for both (the author is maria); the flags are what matter here.
        assert!(rows.is_empty());
        let search = &queue.accounts[0].searches["author:@me why:team"];
        assert!(search.rows[0].item.involvement.review_requested);
        assert!(!search.rows[1].item.involvement.review_requested);
        // What the host said is kept for the snapshot.
        assert!(!search.own_items()[0].involvement.review_requested);

        let team = view("repo:acme/app why:team");
        let request = queue.refresh_request(&team, at(2), FRESH, false).unwrap();
        queue.apply(
            request.seq,
            listed(
                "github.com",
                Some("repo:acme/app why:team"),
                vec![
                    item("github.com", "acme/app", 1),
                    item("github.com", "acme/app", 2),
                ],
            ),
            at(2),
        );
        assert_eq!(numbers(&queue.rows(&team, None)), [1]);
    }

    #[test]
    fn rows_of_all_accounts_show_together_and_a_failing_host_keeps_the_others() {
        let involvement = view("review-requested:@me");
        let mut queue = ReviewQueue::default();
        let request = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        queue.apply(
            request.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 1)],
            ),
            at(0),
        );
        queue.apply(
            request.seq,
            listed(
                "github.example.com",
                None,
                vec![requested("github.example.com", "corp/app", 2)],
            ),
            at(0),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(0));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [2, 1]);

        let request = queue
            .refresh_request(&involvement, at(31), FRESH, false)
            .unwrap();
        queue.apply(
            request.seq,
            failed(
                "github.example.com",
                ProviderError {
                    host: Some("github.example.com".into()),
                    kind: ProviderErrorKind::Unreachable,
                    message: "GitHub could not be reached.".into(),
                    retry_at: None,
                    provider: "github".into(),
                },
            ),
            at(31),
        );
        queue.apply(
            request.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 3)],
            ),
            at(31),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(31));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [3, 2]);
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(33))),
            "github.com: updated 2m ago · github.example.com: GitHub could not be reached · \
             showing rows from 33m ago"
        );
    }

    #[test]
    fn another_login_on_a_host_is_another_account() {
        let involvement = view("review-requested:@me");
        let mut queue = filled(vec![requested("github.com", "acme/app", 1)]);
        let request = queue
            .refresh_request(&involvement, at(31), FRESH, false)
            .unwrap();
        queue.apply(
            request.seq,
            QueueEvent::Viewer {
                host: "github.com".to_string(),
                login: "other".to_string(),
            },
            at(31),
        );
        assert_eq!(queue.count(&involvement, None), None);
        let status = &queue.accounts(&involvement)[0];
        assert_eq!(status.login.as_deref(), Some("other"));
        assert!(status.refreshing);
    }

    #[test]
    fn the_status_line_says_how_fresh_the_view_is() {
        let involvement = view("review-requested:@me");
        let queue = ReviewQueue::default();
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(0))),
            "not updated yet"
        );
        let mut queue = ReviewQueue::default();
        let request = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(0))),
            "refreshing…"
        );
        queue.apply(
            request.seq,
            QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "acme-reviewer".to_string(),
                search: None,
                items: vec![requested("github.com", "acme/app", 1)],
                truncated: true,
            },
            at(0),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(0));
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(4))),
            "updated 4m ago · 1 listed, the host has more"
        );
        assert!(queue.accounts(&involvement)[0].truncated);

        // A limit that lifts on another day names the day.
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, false)
            .unwrap();
        queue.apply(
            request.seq,
            failed("github.com", rate_limit(Some(at(60 * 25)))),
            at(40),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(40));
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(41))),
            "GitHub's request limit is used up until Thu 10 Dec 11:00 · showing rows from 41m \
             ago · 1 listed, the host has more"
        );
        // Once that time has passed, the line no longer names it.
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(60 * 26))),
            "GitHub's request limit was used up · showing rows from Dec 9 · 1 listed, the \
             host has more"
        );
    }

    fn unreachable(host: &str) -> ProviderError {
        ProviderError {
            provider: "github".to_string(),
            host: Some(host.to_string()),
            kind: ProviderErrorKind::Unreachable,
            retry_at: None,
            message: "GitHub could not be reached.".to_string(),
        }
    }

    fn hosts(names: &[&str]) -> QueueEvent {
        QueueEvent::Hosts {
            hosts: names.iter().map(|name| name.to_string()).collect(),
        }
    }

    #[test]
    fn a_host_that_failed_is_not_asked_again_before_refresh_after() {
        let involvement = view("review-requested:@me");
        let mut queue = ReviewQueue::default();
        let request = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        for event in [
            hosts(&["github.com", "github.example.com"]),
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 1)],
            ),
            failed("github.example.com", unreachable("github.example.com")),
            QueueEvent::Finished,
        ] {
            queue.apply(request.seq, event, at(0));
        }
        // The account that failed has no listing, but it was asked: the view is fresh.
        assert_eq!(
            queue.refresh_request(&involvement, at(29), FRESH, false),
            None
        );
        assert!(
            queue
                .refresh_request(&involvement, at(29), FRESH, true)
                .is_some()
        );
        queue.cancel_refresh();
        // A cancelled run is no attempt: what counts is still the run at `at(0)`.
        assert!(
            queue
                .refresh_request(&involvement, at(30), FRESH, false)
                .is_some()
        );
        queue.cancel_refresh();
        // Another source was never asked for.
        assert!(
            queue
                .refresh_request(&view("author:@me"), at(1), FRESH, false)
                .is_some()
        );

        // With no host to ask at all, the run that found none counts as well.
        let mut empty = ReviewQueue::default();
        let request = empty
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        for event in [hosts(&[]), QueueEvent::Finished] {
            empty.apply(request.seq, event, at(0));
        }
        assert_eq!(
            empty.refresh_request(&involvement, at(10), FRESH, false),
            None
        );
        assert!(
            empty
                .refresh_request(&involvement, at(30), FRESH, false)
                .is_some()
        );
    }

    #[test]
    fn a_finished_run_drops_the_accounts_of_hosts_it_no_longer_asks() {
        let involvement = view("review-requested:@me");
        let mut queue = ReviewQueue::default();
        let request = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        for event in [
            hosts(&["github.com", "github.example.com"]),
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 1)],
            ),
            listed(
                "github.example.com",
                None,
                vec![requested("github.example.com", "corp/app", 2)],
            ),
            QueueEvent::Finished,
        ] {
            queue.apply(request.seq, event, at(0));
        }
        assert_eq!(queue.accounts.len(), 2);

        // A run that ends before it names its hosts drops nothing, nor does a cancelled one.
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, false)
            .unwrap();
        queue.apply(request.seq, QueueEvent::Finished, at(40));
        assert_eq!(queue.accounts.len(), 2);
        let request = queue
            .refresh_request(&involvement, at(80), FRESH, false)
            .unwrap();
        queue.apply(request.seq, hosts(&["github.com"]), at(80));
        queue.cancel_refresh();
        assert_eq!(queue.accounts.len(), 2);
        // A local run drops nothing either.
        let local = queue.local_request().unwrap();
        queue.apply(local.seq, QueueEvent::Finished, at(80));
        assert_eq!(queue.accounts.len(), 2);

        // A host that is asked keeps its account even when it failed; one that is not goes.
        let request = queue
            .refresh_request(&involvement, at(120), FRESH, false)
            .unwrap();
        for event in [
            hosts(&["GitHub.com"]),
            failed("github.com", unreachable("github.com")),
            QueueEvent::Finished,
        ] {
            queue.apply(request.seq, event, at(120));
        }
        assert_eq!(numbers(&queue.rows(&involvement, None)), [1]);
        assert_eq!(
            queue
                .accounts(&involvement)
                .iter()
                .map(|account| account.host.as_str())
                .collect::<Vec<_>>(),
            ["github.com"]
        );
    }

    #[test]
    fn a_superseded_run_hands_on_what_it_listed_so_its_rows_are_still_filled_in() {
        let involvement = view("review-requested:@me");
        let mine = view("author:@me");
        let one = requested("github.com", "acme/app", 1);
        let mut queue = ReviewQueue::default();
        let old = queue
            .refresh_request(&involvement, at(0), FRESH, false)
            .unwrap();
        // The rows are listed; their local join and enrichment have not arrived when the
        // reader switches to another view.
        queue.apply(
            old.seq,
            listed("github.com", None, vec![one.clone()]),
            at(0),
        );
        let new = queue.refresh_request(&mine, at(1), FRESH, false).unwrap();
        assert!(new.involvement);
        assert_eq!(new.searches.len(), 1);
        let facts = LocalFacts {
            clone: None,
            remote: None,
            repository: None,
            reviewed_files: 0,
            flagged_files: 0,
            open_comments: 1,
            unpublished_comments: 0,
            last_opened_head: None,
        };
        // What the old run still sends is dropped; the new one fills the rows in.
        assert!(!queue.apply(
            old.seq,
            QueueEvent::Enriched {
                host: "github.com".to_string(),
                updates: vec![(one.node_id.clone(), enrichment(2))],
            },
            at(1)
        ));
        for event in [
            listed("github.com", None, vec![one.clone()]),
            listed("github.com", Some("author:@me"), Vec::new()),
            QueueEvent::Local {
                updates: vec![(one.key.clone(), facts.clone())],
            },
            QueueEvent::Enriched {
                host: "github.com".to_string(),
                updates: vec![(one.node_id.clone(), enrichment(2))],
            },
            QueueEvent::Finished,
        ] {
            queue.apply(new.seq, event, at(1));
        }
        let rows = queue.rows(&involvement, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].row.local, Known::Known(facts));
        assert_eq!(rows[0].row.item.threads, enrichment(2).threads);
        assert_eq!(rows[0].row.item.ci, Known::Known(CiRollup::Passing));
    }

    #[test]
    fn a_forced_refresh_survives_a_switch_of_view() {
        let involvement = view("review-requested:@me");
        let mine = view("author:@me");
        let mut queue = filled(vec![requested("github.com", "acme/app", 1)]);
        // Fresh, so only a forced refresh asks for it.
        assert_eq!(
            queue.refresh_request(&involvement, at(1), FRESH, false),
            None
        );
        let forced = queue
            .refresh_request(&involvement, at(1), FRESH, true)
            .unwrap();
        assert!(forced.involvement);
        // A switch to a stale view before it finished hands the forced source on.
        let next = queue.refresh_request(&mine, at(2), FRESH, false).unwrap();
        assert!(next.involvement);
        assert_eq!(next.searches.len(), 1);
    }

    #[test]
    fn an_ad_hoc_filter_narrows_a_view_in_memory() {
        let mine = view("author:@me");
        let mut queue = ReviewQueue::default();
        let request = queue.refresh_request(&mine, at(0), FRESH, false).unwrap();
        let rows: Vec<QueueItem> = [
            ("acme/app", 1, 30),
            ("acme/lib", 2, 10),
            ("acme/lib", 3, 20),
        ]
        .into_iter()
        .map(|(repo, number, additions)| {
            let mut item = item("github.com", repo, number);
            item.author.login = "acme-reviewer".to_string();
            item.size = Some(DiffSize {
                additions,
                deletions: 0,
                changed_files: 1,
            });
            item
        })
        .collect();
        for event in [
            listed("github.com", Some("author:@me"), rows),
            QueueEvent::Finished,
        ] {
            queue.apply(request.seq, event, at(0));
        }
        assert_eq!(numbers(&queue.rows(&mine, None)), [3, 2, 1]);

        let lib = view("repo:acme/lib");
        assert_eq!(numbers(&queue.rows(&mine, Some(&lib))), [3, 2]);
        assert_eq!(queue.count(&mine, Some(&lib)), Some(2));
        // The filter's own sort orders the rows; without one, the view's does.
        assert_eq!(
            numbers(&queue.rows(&mine, Some(&view("repo:acme/lib sort:size-asc")))),
            [2, 3]
        );
        // A fact the filter asks about that is not known keeps the row, marked.
        let resolved = queue.rows(&mine, Some(&view("threads:resolved")));
        assert_eq!(numbers(&resolved), [3, 2, 1]);
        assert!(resolved.iter().all(|row| row.uncertain));
        // A filter never asks for anything, and the view is as fresh as before.
        assert_eq!(queue.refresh_request(&mine, at(1), FRESH, false), None);
        // Nothing is counted for a view whose listing was never fetched, filter or not.
        assert_eq!(queue.count(&view("review-requested:@me"), Some(&lib)), None);
    }

    #[test]
    fn retain_views_drops_the_listings_of_views_no_longer_configured() {
        let mine = view("author:@me");
        let theirs = view("author:maria");
        let involvement = view("review-requested:@me");
        let mut queue = filled(vec![requested("github.com", "acme/app", 1)]);
        let request = queue.refresh_request(&mine, at(0), FRESH, false).unwrap();
        let request = queue
            .refresh_request(&theirs, at(0), FRESH, false)
            .map_or(request.seq, |both| both.seq);
        for event in [
            listed("github.com", Some("author:@me"), Vec::new()),
            listed("github.com", Some("author:maria"), Vec::new()),
            QueueEvent::Finished,
        ] {
            queue.apply(request, event, at(0));
        }
        assert!(queue.retain_views(&[&involvement, &mine]));
        // Nothing more to drop: nothing to save again.
        assert!(!queue.retain_views(&[&involvement, &mine]));
        let account = &queue.accounts[0];
        assert_eq!(account.searches.keys().collect::<Vec<_>>(), ["author:@me"]);
        assert!(account.involvement.is_some());
        assert_eq!(queue.count(&theirs, None), None);
        // The view that comes back is not fresh: it is fetched again.
        assert_eq!(queue.refresh_request(&mine, at(1), FRESH, false), None);
        assert!(
            queue
                .refresh_request(&theirs, at(1), FRESH, false)
                .is_some()
        );
    }

    #[test]
    fn local_facts_fill_in_from_a_loaded_snapshot_without_a_provider() {
        let involvement = view("review-requested:@me");
        let one = requested("github.com", "acme/app", 1);
        let two = requested("github.com", "acme/lib", 2);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue.json");
        filled(vec![one.clone(), two.clone()]).save(&file).unwrap();

        let mut queue = ReviewQueue::load(&file);
        assert!(
            queue
                .rows(&involvement, None)
                .iter()
                .all(|row| row.row.local == Known::Unknown)
        );
        let request = queue.local_request().unwrap();
        assert_eq!(request.keys, [one.key.clone(), two.key.clone()]);
        // A local run is no refresh.
        assert!(!queue.accounts(&involvement)[0].refreshing);
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(1))),
            "updated 1m ago"
        );
        let seq = request.seq;
        let events = ReviewQueueRun::start_local(request, LocalScan::default(), None).wait();
        for event in events {
            queue.apply(seq, event, at(1));
        }
        assert!(
            queue
                .rows(&involvement, None)
                .iter()
                .all(|row| matches!(&row.row.local, Known::Known(facts) if facts.clone.is_none()))
        );
        // The local run did not count as asking the host.
        assert!(
            queue
                .refresh_request(&involvement, at(31), FRESH, false)
                .is_some()
        );
        assert_eq!(ReviewQueue::default().local_request(), None);
    }

    #[test]
    fn a_local_run_and_a_network_run_keep_each_others_events() {
        let involvement = view("review-requested:@me");
        let mine = view("author:@me");
        let one = requested("github.com", "acme/app", 1);
        let mut queue = filled(vec![one.clone()]);
        let local = queue.local_request().unwrap();
        // A network run for another view starts while the local join is on its way: it lists
        // and joins only its own rows, so the involvement row's facts come from the local run.
        let network = queue.refresh_request(&mine, at(1), FRESH, false).unwrap();
        assert!(!network.involvement);
        let facts = LocalFacts {
            clone: None,
            remote: None,
            repository: None,
            reviewed_files: 2,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 0,
            last_opened_head: None,
        };
        assert!(queue.apply(
            local.seq,
            QueueEvent::Local {
                updates: vec![(one.key.clone(), facts.clone())],
            },
            at(1)
        ));
        // The local run's end is not the network run's: the queue still refreshes.
        assert!(!queue.apply(local.seq, QueueEvent::Finished, at(1)));
        assert!(queue.accounts(&mine)[0].refreshing);
        assert!(queue.apply(
            network.seq,
            listed("github.com", Some("author:@me"), Vec::new()),
            at(1)
        ));
        // A local run started while the network run is on its way is not dropped by it.
        let again = queue.local_request().unwrap();
        assert!(queue.apply(network.seq, QueueEvent::Finished, at(1)));
        assert!(!queue.apply(
            again.seq,
            QueueEvent::Local {
                updates: vec![(one.key.clone(), facts.clone())],
            },
            at(1)
        ));
        assert_eq!(
            queue.rows(&involvement, None)[0].row.local,
            Known::Known(facts.clone())
        );
        // A local run that was superseded by a newer local run is dropped.
        let first = queue.local_request().unwrap();
        let second = queue.local_request().unwrap();
        assert!(!queue.apply(
            first.seq,
            QueueEvent::Local {
                updates: vec![(
                    one.key.clone(),
                    LocalFacts {
                        open_comments: 9,
                        ..facts
                    }
                )],
            },
            at(2)
        ));
        assert!(second.seq > first.seq);
    }

    fn local_of(clone: Option<&str>) -> LocalFacts {
        LocalFacts {
            clone: clone.map(std::path::PathBuf::from),
            remote: clone.map(|_| "origin".to_string()),
            repository: None,
            reviewed_files: 0,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 0,
            last_opened_head: None,
        }
    }

    /// A queue of `count` rows requested of the viewer, all cloned but `not_cloned`; the
    /// newest, the highest number, first.
    fn queue_with_clones(count: u64, not_cloned: &[u64]) -> ReviewQueue {
        let items: Vec<QueueItem> = (1..=count)
            .map(|n| requested("github.com", "acme/app", n))
            .collect();
        let mut queue = filled(items.clone());
        let local = queue.local_request().unwrap();
        let updates = items
            .iter()
            .map(|item| {
                let clone = (!not_cloned.contains(&item.key.number)).then_some("/repos/app");
                (item.key.clone(), local_of(clone))
            })
            .collect();
        queue.apply(local.seq, QueueEvent::Local { updates }, at(0));
        queue.apply(local.seq, QueueEvent::Finished, at(0));
        queue
    }

    fn key(number: u64) -> QueueItemKey {
        item("github.com", "acme/app", number).key
    }

    fn next(
        queue: &ReviewQueue,
        view: &ViewQuery,
        filter: Option<&ViewQuery>,
        after: Option<u64>,
    ) -> Option<u64> {
        queue
            .next_after(view, filter, after.map(key).as_ref())
            .map(|row| row.item.key.number)
    }

    #[test]
    fn next_after_follows_the_view_and_ends_with_it() {
        let involvement = view("review-requested:@me");
        let queue = queue_with_clones(4, &[]);
        assert_eq!(numbers(&queue.rows(&involvement, None)), [4, 3, 2, 1]);
        assert_eq!(next(&queue, &involvement, None, Some(4)), Some(3));
        assert_eq!(next(&queue, &involvement, None, Some(2)), Some(1));
        // The end of the view: nothing, and no wrapping around.
        assert_eq!(next(&queue, &involvement, None, Some(1)), None);
        // With nothing opened yet, or a row no longer in the view, the first row is next.
        assert_eq!(next(&queue, &involvement, None, None), Some(4));
        assert_eq!(next(&queue, &involvement, None, Some(99)), Some(4));
        // A host name is the same in any case.
        let upper = QueueItemKey {
            host: "GitHub.com".to_string(),
            ..key(3)
        };
        assert_eq!(
            queue
                .next_after(&involvement, None, Some(&upper))
                .map(|row| row.item.key.number),
            Some(2)
        );
    }

    #[test]
    fn next_after_goes_by_the_filtered_view_and_skips_rows_without_a_clone() {
        let involvement = view("review-requested:@me");
        let queue = queue_with_clones(5, &[3, 1]);
        // 3 has no clone: 4 is followed by 2, and 2 by nothing, since 1 has none either.
        assert_eq!(next(&queue, &involvement, None, Some(4)), Some(2));
        assert_eq!(next(&queue, &involvement, None, Some(2)), None);

        // A view that filters: only its rows count.
        let odd = view("review-requested:@me -#2 -#4");
        assert_eq!(numbers(&queue.rows(&odd, None)), [5, 3, 1]);
        assert_eq!(next(&queue, &odd, None, Some(5)), None);
        // The same under an ad hoc filter over the view.
        let filter = view("-#4");
        assert_eq!(next(&queue, &involvement, Some(&filter), Some(5)), Some(2));
        // A row whose clone was not looked up yet is not skipped: opening it looks.
        let mut unknown = filled(
            (1..=2)
                .map(|n| requested("github.com", "acme/app", n))
                .collect(),
        );
        assert_eq!(next(&unknown, &involvement, None, Some(2)), Some(1));
        // A snoozed row is not next.
        unknown.snooze(&key(1), SnoozeUntil::Changed, &Clock::fixed(at(0)));
        assert_eq!(next(&unknown, &involvement, None, Some(2)), None);
    }

    #[test]
    fn a_snoozed_row_leaves_every_view_but_snoozed_until_its_snooze_ends() {
        let involvement = view("review-requested:@me");
        let snoozed = view("is:snoozed");
        let clock = Clock::fixed(at(0));
        let mut queue = filled(
            (1..=3)
                .map(|n| requested("github.com", "acme/app", n))
                .collect(),
        );
        // Asks no host: the view of snoozed rows has no request to make.
        assert_eq!(queue.refresh_request(&snoozed, at(0), FRESH, true), None);
        assert_eq!(queue.count(&snoozed, None), Some(0));

        assert!(queue.snooze(&key(2), SnoozeUntil::Changed, &clock));
        assert!(queue.snooze(&key(3), SnoozeUntil::Tomorrow, &clock));
        assert!(!queue.snooze(&key(99), SnoozeUntil::Changed, &clock));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [1]);
        assert_eq!(queue.count(&involvement, None), Some(1));
        assert_eq!(numbers(&queue.rows(&snoozed, None)), [3, 2]);
        // A filter that asks for snoozed rows shows those of the view it narrows.
        assert_eq!(
            numbers(&queue.rows(&involvement, Some(&view("is:snoozed")))),
            [3, 2]
        );
        assert_eq!(
            numbers(&queue.rows(&involvement, Some(&view("-is:snoozed")))),
            [1]
        );
        assert!(queue.snooze_of(&key(2)).is_some());
        assert!(queue.snooze_of(&key(1)).is_none());

        // Before midnight nothing ends; at midnight the snooze until tomorrow does.
        let midnight = clock.next_midnight();
        assert!(!queue.expire_snoozes(midnight - TimeDelta::seconds(1)));
        assert!(queue.expire_snoozes(midnight));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [3, 1]);

        // The snooze until it changes ends when a listing shows the pull request updated.
        let mut updated = requested("github.com", "acme/app", 2);
        updated.updated_at += TimeDelta::minutes(5);
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, true)
            .unwrap();
        queue.apply(
            request.seq,
            listed(
                "github.com",
                None,
                vec![
                    requested("github.com", "acme/app", 1),
                    updated,
                    requested("github.com", "acme/app", 3),
                ],
            ),
            at(40),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(40));
        // Shown again at once, first as the newest; the entry goes at the next expiry.
        assert_eq!(numbers(&queue.rows(&involvement, None)), [2, 3, 1]);
        assert_eq!(queue.snooze_of(&key(2)), None);
        assert_eq!(queue.snoozes().len(), 1);
        assert!(queue.expire_snoozes(at(40)));
        assert!(queue.snoozes().is_empty());

        // Brought back by hand.
        queue.snooze(&key(1), SnoozeUntil::Changed, &clock);
        assert_eq!(numbers(&queue.rows(&involvement, None)), [2, 3]);
        assert!(queue.unsnooze(&key(1)));
        assert!(!queue.unsnooze(&key(1)));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [2, 3, 1]);
    }

    #[test]
    fn the_snoozed_view_lists_snoozed_rows_of_every_listing_once() {
        let mine = view("author:@me");
        let snoozed = view("is:snoozed");
        let clock = Clock::fixed(at(0));
        let mut queue = filled(vec![requested("github.com", "acme/app", 1)]);
        let request = queue.refresh_request(&mine, at(0), FRESH, false).unwrap();
        let mut own = item("github.com", "acme/lib", 7);
        own.author.login = "acme-reviewer".to_string();
        queue.apply(
            request.seq,
            listed(
                "github.com",
                Some("author:@me"),
                vec![own.clone(), requested("github.com", "acme/app", 1)],
            ),
            at(0),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(0));

        assert!(queue.snooze(&own.key, SnoozeUntil::Changed, &clock));
        assert!(queue.snooze(&key(1), SnoozeUntil::Changed, &clock));
        let rows = queue.rows(&snoozed, None);
        let labels: Vec<String> = rows.iter().map(|r| r.row.item.key.label()).collect();
        assert_eq!(labels, ["acme/lib #7", "acme/app #1"]);
        assert_eq!(queue.count(&mine, None), Some(0));
        // Its header tells the age of the shared listing.
        assert_eq!(queue.accounts(&snoozed)[0].fetched_at, Some(at(0)));
        assert_eq!(
            queue.status_line(&snoozed, &Clock::fixed(at(4))),
            "updated 4m ago"
        );
    }

    #[test]
    fn saving_the_snoozes_drops_pull_requests_no_listing_holds() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue_snoozed.json");
        let involvement = view("review-requested:@me");
        let clock = Clock::fixed(at(0));
        let mut queue = filled(
            (1..=2)
                .map(|n| requested("github.com", "acme/app", n))
                .collect(),
        );
        queue.snooze(&key(1), SnoozeUntil::Changed, &clock);
        queue.snooze(&key(2), SnoozeUntil::Tomorrow, &clock);
        queue.save_snoozes(&file, at(0)).unwrap();
        assert_eq!(Snoozes::load(&file).len(), 2);
        assert!(!queue.has_snooze_changes());

        // A refresh no longer lists 2: its snooze is not kept.
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, true)
            .unwrap();
        queue.apply(
            request.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 1)],
            ),
            at(40),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(40));
        assert!(queue.has_snooze_changes());
        queue.save_snoozes(&file, at(40)).unwrap();
        let kept = Snoozes::load(&file);
        assert_eq!(kept.len(), 1);
        assert!(kept.get(&key(1)).is_some());

        // A queue read back takes them and hides the row again.
        let mut again = filled(vec![requested("github.com", "acme/app", 1)]);
        assert_eq!(numbers(&again.rows(&involvement, None)), [1]);
        again.set_snoozes(Snoozes::load(&file));
        assert_eq!(numbers(&again.rows(&involvement, None)), Vec::<u64>::new());
    }

    /// Another instance's queue, read from the files the first one kept.
    fn read_back(snapshot: &Path, snoozes: &Path) -> ReviewQueue {
        let mut queue = ReviewQueue::load(snapshot);
        queue.set_snoozes(Snoozes::load(snoozes));
        queue
    }

    #[test]
    fn two_instances_keep_each_others_snoozes() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("review_queue.json");
        let file = dir.path().join("review_queue_snoozed.json");
        let involvement = view("review-requested:@me");
        let clock = Clock::fixed(at(0));
        let mut first = filled(
            (1..=3)
                .map(|n| requested("github.com", "acme/app", n))
                .collect(),
        );
        first.save(&snapshot).unwrap();
        // The second starts before the first snoozes anything.
        let mut second = read_back(&snapshot, &file);

        assert!(first.snooze(&key(1), SnoozeUntil::Changed, &clock));
        first.save_snoozes(&file, at(0)).unwrap();

        // The second refreshes and keeps its listings: the first one's snooze stays, since
        // nothing changed about the second's snoozes.
        let request = second
            .refresh_request(&involvement, at(5), FRESH, true)
            .unwrap();
        second.apply(
            request.seq,
            listed(
                "github.com",
                None,
                (1..=3)
                    .map(|n| requested("github.com", "acme/app", n))
                    .collect(),
            ),
            at(5),
        );
        second.apply(request.seq, QueueEvent::Finished, at(5));
        second.save(&snapshot).unwrap();
        assert!(!second.has_snooze_changes());
        second.save_snoozes(&file, at(5)).unwrap();
        assert!(Snoozes::load(&file).get(&key(1)).is_some());

        // A snooze of the second is added to the file as it is: both are kept, and the second
        // takes the first one's.
        assert!(second.snooze(&key(2), SnoozeUntil::Changed, &clock));
        second.save_snoozes(&file, at(6)).unwrap();
        let kept = Snoozes::load(&file);
        assert!(kept.get(&key(1)).is_some() && kept.get(&key(2)).is_some());
        assert_eq!(numbers(&second.rows(&involvement, None)), [3]);

        // Taking one back takes back that one only, even in an instance that had not seen it.
        assert!(first.unsnooze(&key(1)));
        first.save_snoozes(&file, at(7)).unwrap();
        let kept = Snoozes::load(&file);
        assert!(kept.get(&key(1)).is_none() && kept.get(&key(2)).is_some());
    }

    #[test]
    fn a_snooze_of_a_view_not_fetched_here_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("review_queue.json");
        let file = dir.path().join("review_queue_snoozed.json");
        let involvement = view("review-requested:@me");
        let mine = view("author:@me");
        let clock = Clock::fixed(at(0));

        // The first instance has a view of its own pull requests and snoozes one of them.
        let mut first = filled(vec![requested("github.com", "acme/app", 1)]);
        let request = first.refresh_request(&mine, at(0), FRESH, false).unwrap();
        first.apply(
            request.seq,
            listed(
                "github.com",
                Some("author:@me"),
                vec![item("github.com", "acme/lib", 7)],
            ),
            at(0),
        );
        first.apply(request.seq, QueueEvent::Finished, at(0));
        let own = item("github.com", "acme/lib", 7).key;
        assert!(first.snooze(&own, SnoozeUntil::Changed, &clock));
        first.save_snoozes(&file, at(0)).unwrap();

        // The second fetches Needs review only, which never listed it, and keeps everything.
        let mut second = read_back(&snapshot, &file);
        let request = second
            .refresh_request(&involvement, at(5), FRESH, true)
            .unwrap();
        second.apply(
            request.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 2)],
            ),
            at(5),
        );
        second.apply(request.seq, QueueEvent::Finished, at(5));
        second.save(&snapshot).unwrap();
        second.save_snoozes(&file, at(5)).unwrap();
        assert!(second.snooze(&key(2), SnoozeUntil::Tomorrow, &clock));
        second.save_snoozes(&file, at(6)).unwrap();
        let kept = Snoozes::load(&file);
        assert!(kept.get(&own).is_some(), "{kept:?}");
        assert!(kept.get(&key(2)).is_some());

        // A listing read from the snapshot that no longer holds it says nothing either.
        let mut third = read_back(&snapshot, &file);
        third.save_snoozes(&file, at(7)).unwrap();
        assert!(Snoozes::load(&file).get(&own).is_some());
        // Brought back in a third instance, the one snoozed there goes and the other stays.
        assert!(third.unsnooze(&key(2)));
        third.save_snoozes(&file, at(8)).unwrap();
        let kept = Snoozes::load(&file);
        assert!(kept.get(&own).is_some() && kept.get(&key(2)).is_none());
    }

    #[test]
    fn a_snooze_until_it_changes_goes_by_the_newest_listing() {
        let involvement = view("review-requested:@me");
        let mine = view("author:@me");
        let clock = Clock::fixed(at(0));
        let older = requested("github.com", "acme/app", 1);
        let mut newer = older.clone();
        newer.updated_at += TimeDelta::minutes(5);
        newer.author.login = "acme-reviewer".to_string();

        // Snoozed while the involvement listing has the older time and the search the newer:
        // the snooze takes the newer, so neither view shows it.
        let mut queue = filled(vec![older.clone()]);
        let request = queue.refresh_request(&mine, at(0), FRESH, false).unwrap();
        queue.apply(
            request.seq,
            listed("github.com", Some("author:@me"), vec![newer.clone()]),
            at(0),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(0));
        assert!(queue.snooze(&key(1), SnoozeUntil::Changed, &clock));
        assert_eq!(
            queue.snooze_of(&key(1)).unwrap().end,
            super::super::SnoozeEnd::Changed {
                updated_at: newer.updated_at
            }
        );
        assert_eq!(queue.count(&involvement, None), Some(0));
        assert_eq!(queue.count(&mine, None), Some(0));
        assert!(!queue.expire_snoozes(at(1)));

        // Snoozed when only the older time was listed, a later listing of the newer one shows
        // the row again in every view, also in the listing that still has the older time.
        let mut queue = filled(vec![older.clone()]);
        assert!(queue.snooze(&key(1), SnoozeUntil::Changed, &clock));
        assert_eq!(queue.count(&involvement, None), Some(0));
        let request = queue.refresh_request(&mine, at(1), FRESH, false).unwrap();
        queue.apply(
            request.seq,
            listed("github.com", Some("author:@me"), vec![newer]),
            at(1),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(1));
        assert_eq!(numbers(&queue.rows(&involvement, None)), [1]);
        assert_eq!(numbers(&queue.rows(&mine, None)), [1]);
        assert_eq!(queue.snooze_of(&key(1)), None);
        assert!(queue.expire_snoozes(at(1)));
        assert!(queue.snoozes().is_empty());
    }

    #[test]
    fn a_repository_found_without_a_clone_is_stepped_over() {
        let involvement = view("review-requested:@me");
        let mut items: Vec<QueueItem> = (1..=3)
            .map(|n| requested("github.com", "acme/app", n))
            .collect();
        items.push(requested("github.com", "acme/lib", 4));
        let mut queue = filled(items);
        // Newest first: 4, 3, 2, 1. No local join has run.
        assert_eq!(next(&queue, &involvement, None, None), Some(4));
        let lib = item("github.com", "acme/lib", 4).key;
        assert!(queue.note_no_clone(&lib));
        assert!(!queue.note_no_clone(&lib));
        assert_eq!(next(&queue, &involvement, None, None), Some(3));
        assert_eq!(next(&queue, &involvement, None, Some(4)), Some(3));
        // Every row of that repository, and only those.
        assert!(queue.note_no_clone(&key(3)));
        assert_eq!(next(&queue, &involvement, None, None), None);
        assert!(!queue.note_no_clone(&item("github.com", "other/app", 1).key));
    }

    #[test]
    fn truncated_listings_do_not_prune_existing_snoozes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue_snoozed.json");
        let involvement = view("review-requested:@me");
        let clock = Clock::fixed(at(0));
        let mut queue = filled(
            (1..=2)
                .map(|n| requested("github.com", "acme/app", n))
                .collect(),
        );
        queue.snooze(&key(1), SnoozeUntil::Changed, &clock);
        queue.snooze(&key(2), SnoozeUntil::Tomorrow, &clock);
        queue.save_snoozes(&file, at(0)).unwrap();
        assert_eq!(Snoozes::load(&file).len(), 2);

        // Incoming listing is truncated and drops #2 (pushed past LIST_CAP): #2's snooze stays.
        let request = queue
            .refresh_request(&involvement, at(40), FRESH, true)
            .unwrap();
        queue.apply(
            request.seq,
            QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "acme-reviewer".to_string(),
                search: None,
                items: vec![requested("github.com", "acme/app", 1)],
                truncated: true,
            },
            at(40),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(40));
        assert!(!queue.has_snooze_changes());
        queue.save_snoozes(&file, at(40)).unwrap();
        assert!(Snoozes::load(&file).get(&key(2)).is_some());

        // Next listing is non-truncated while `before` was truncated: #1 now dropped still does
        // not prune because `before` was truncated.
        let request = queue
            .refresh_request(&involvement, at(80), FRESH, true)
            .unwrap();
        queue.apply(
            request.seq,
            QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "acme-reviewer".to_string(),
                search: None,
                items: Vec::new(),
                truncated: false,
            },
            at(80),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(80));
        assert!(!queue.has_snooze_changes());
        assert!(queue.snoozes().get(&key(1)).is_some());
        assert!(queue.snoozes().get(&key(2)).is_some());
    }

    #[test]
    fn carry_over_merges_known_facts_across_listings_per_field() {
        let involvement = view("review-requested:@me");
        let mine = view("author:@me");
        let mut pr = requested("github.com", "acme/app", 1);
        pr.author.login = "acme-reviewer".to_string();
        let mut queue = filled(vec![pr.clone()]);

        // Enrich involvement with threads + ci + local facts.
        let req = queue
            .refresh_request(&involvement, at(0), FRESH, true)
            .unwrap();
        queue.apply(req.seq, listed("github.com", None, vec![pr.clone()]), at(0));
        queue.apply(
            req.seq,
            QueueEvent::Enriched {
                host: "github.com".to_string(),
                updates: vec![(
                    pr.node_id.clone(),
                    crate::review_queue::provider::QueueEnrichment {
                        threads: Known::Known(ThreadCount {
                            unresolved: 2,
                            total: 3,
                        }),
                        ci: Known::Known(CiRollup::Passing),
                    },
                )],
            },
            at(0),
        );
        queue.apply(
            req.seq,
            QueueEvent::Local {
                updates: vec![(
                    pr.key.clone(),
                    LocalFacts {
                        clone: Some(std::path::PathBuf::from("/repos/app")),
                        remote: Some("origin".to_string()),
                        repository: None,
                        reviewed_files: 1,
                        flagged_files: 0,
                        open_comments: 0,
                        unpublished_comments: 0,
                        last_opened_head: None,
                    },
                )],
            },
            at(0),
        );
        queue.apply(req.seq, QueueEvent::Finished, at(0));

        // Add an unenriched custom-search listing containing the exact same PR key (same case,
        // so an exact-key HashMap::collect would overwrite the enriched involvement row).
        let req2 = queue.refresh_request(&mine, at(1), FRESH, true).unwrap();
        queue.apply(
            req2.seq,
            listed("github.com", Some("author:@me"), vec![pr.clone()]),
            at(1),
        );
        queue.apply(req2.seq, QueueEvent::Finished, at(1));

        // Clear threads & ci on the custom search directly to simulate an unenriched search row
        // sitting later in `account.listings()` than the enriched involvement row.
        for listing in queue.accounts[0].searches.values_mut() {
            for row in &mut listing.rows {
                row.item.threads = Known::Unknown;
                row.item.ci = Known::Unknown;
                row.local = Known::Unknown;
            }
        }

        // Refreshing involvement must carry over the enriched facts from involvement rather than
        // letting the later unenriched search row overwrite them with Unknown.
        let req3 = queue
            .refresh_request(&involvement, at(5), FRESH, true)
            .unwrap();
        queue.apply(
            req3.seq,
            listed("github.com", None, vec![pr.clone()]),
            at(5),
        );
        queue.apply(req3.seq, QueueEvent::Finished, at(5));

        let rows = queue.rows(&involvement, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].row.item.threads,
            Known::Known(ThreadCount {
                unresolved: 2,
                total: 3
            })
        );
        assert_eq!(rows[0].row.item.ci, Known::Known(CiRollup::Passing));
        assert!(matches!(rows[0].row.local, Known::Known(_)));

        // Carry-over also matches repo_path case-insensitively across listings.
        let mut upper = pr;
        upper.key.repo_path = "Acme/App".to_string();
        let req4 = queue
            .refresh_request(&involvement, at(10), FRESH, true)
            .unwrap();
        queue.apply(req4.seq, listed("github.com", None, vec![upper]), at(10));
        queue.apply(req4.seq, QueueEvent::Finished, at(10));
        let rows = queue.rows(&involvement, None);
        assert_eq!(rows[0].row.item.ci, Known::Known(CiRollup::Passing));
        assert!(matches!(rows[0].row.local, Known::Known(_)));
    }

    #[test]
    fn case_insensitive_repo_path_and_reset_freshness() {
        let involvement = view("review-requested:@me");
        let clock = Clock::fixed(at(0));
        let mut queue = filled(vec![requested("github.com", "Acme/App", 1)]);
        // Fresh right after listing.
        assert!(
            queue
                .refresh_request(&involvement, at(1), FRESH, false)
                .is_none()
        );
        // Resetting freshness forces the next check to ask again while keeping rows.
        queue.reset_freshness();
        assert_eq!(queue.count(&involvement, None), Some(1));
        assert!(
            queue
                .refresh_request(&involvement, at(1), FRESH, false)
                .is_some()
        );
        queue.cancel_refresh();

        // Case-insensitive note_no_clone & snooze matching.
        let lower = item("github.com", "acme/app", 1).key;
        assert!(queue.note_no_clone(&lower));
        assert!(queue.snooze(&lower, SnoozeUntil::Changed, &clock));
        assert_eq!(queue.count(&involvement, None), Some(0));
        assert!(queue.snooze_of(&lower).is_some());
    }

    #[test]
    fn adopt_saved_snoozes_preserves_pending_local_changes_and_restore_preserves_order() {
        let clock = Clock::fixed(at(0));
        let mut queue = filled(
            (1..=3)
                .map(|n| requested("github.com", "acme/app", n))
                .collect(),
        );
        // Local snooze #1 is taken to save.
        assert!(queue.snooze(&key(1), SnoozeUntil::Changed, &clock));
        let taken = queue.take_snooze_changes();
        // While #1 is saving, user snoozes #2 locally.
        assert!(queue.snooze(&key(2), SnoozeUntil::Tomorrow, &clock));

        // Meanwhile another instance snoozed #3 on disk, so the merged save of #1 has #1 and #3.
        let mut from_disk = Snoozes::default();
        from_disk.snooze(
            &requested("github.com", "acme/app", 1),
            SnoozeUntil::Changed,
            &clock,
        );
        from_disk.snooze(
            &requested("github.com", "acme/app", 3),
            SnoozeUntil::Changed,
            &clock,
        );
        assert!(queue.adopt_saved_snoozes(from_disk));
        // All three are now snoozed in memory: #3 adopted, #1 kept, #2 not lost!
        assert!(queue.snooze_of(&key(1)).is_some());
        assert!(queue.snooze_of(&key(2)).is_some());
        assert!(queue.snooze_of(&key(3)).is_some());

        // Restoring an earlier failed change does not overwrite a newer change to the same key.
        assert!(queue.unsnooze(&key(1)));
        queue.restore_snooze_changes(taken);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue_snoozed.json");
        queue.save_snoozes(&file, at(0)).unwrap();
        let saved = Snoozes::load(&file);
        assert!(saved.get(&key(1)).is_none(), "newer unsnooze must win");
        assert!(saved.get(&key(2)).is_some());
    }
}
