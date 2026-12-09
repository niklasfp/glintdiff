//! The Review Queue as both apps draw it: the listings of each account, what is being
//! refreshed, and what went wrong, filled by the events of a [`super::run::ReviewQueueRun`].
//!
//! - A view with [`Source::Involvement`] reads each account's involvement listing; a view with
//!   [`Source::Search`] reads the listing kept under its query text. Rows of all accounts show
//!   together, each evaluated with its own account's login as the viewer.
//! - **A failed refresh never removes rows.** [`QueueEvent::Listed`] replaces a listing;
//!   [`QueueEvent::Failed`] keeps the old one and records the error on the account. The
//!   enrichment and local facts of rows that are listed again are carried over until new ones
//!   arrive.
//! - A custom search cannot say whether a row is requested of the viewer through a team. A row
//!   of a custom-search listing that is also in the same account's involvement listing takes
//!   its involvement flags from there, so `why:` and `review-requested:@me` answer the same in
//!   every view.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};

use crate::comment_time::Clock;
use crate::error::Result;
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::review_queue::query::{HostSearch, SortKey, Source, Tri, ViewQuery};
use crate::review_queue::run::{LIST_CAP, QueueEvent, QueueRequest};
use crate::review_queue::{Involvement, Known, QueueItem, QueueItemKey, QueueRow};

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
        }
    }

    fn listing(&self, source: &SourceKey<'_>) -> Option<&Listing> {
        match source {
            SourceKey::Involvement => self.involvement.as_ref(),
            SourceKey::Search(text, _) => self.searches.get(*text),
        }
    }

    fn listings_mut(&mut self) -> impl Iterator<Item = &mut Listing> {
        self.involvement
            .iter_mut()
            .chain(self.searches.values_mut())
    }

    /// Gives the rows of every custom-search listing the involvement flags of the involvement
    /// listing where it has them, and their own where it does not.
    pub(super) fn sync_involvement(&mut self) {
        let shared: HashMap<QueueItemKey, Involvement> = self
            .involvement
            .as_ref()
            .map(|listing| {
                listing
                    .rows
                    .iter()
                    .map(|row| (row.item.key.clone(), row.item.involvement))
                    .collect()
            })
            .unwrap_or_default();
        for listing in self.searches.values_mut() {
            for (row, own) in listing.rows.iter_mut().zip(&listing.own_involvement) {
                row.item.involvement = shared.get(&row.item.key).copied().unwrap_or(*own);
            }
        }
    }
}

/// A run that was asked for and has not finished.
#[derive(Clone, Debug, PartialEq)]
struct InFlight {
    seq: u64,
    involvement: bool,
    searches: Vec<(String, HostSearch)>,
}

/// Which listing a view reads.
enum SourceKey<'q> {
    Involvement,
    Search(&'q str, HostSearch),
}

impl<'q> SourceKey<'q> {
    fn of(view: &'q ViewQuery) -> Option<Self> {
        Some(match view.source().ok()? {
            Source::Involvement => Self::Involvement,
            Source::Search(search) => Self::Search(search_key(view), search),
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
    /// Marks the accounts as refreshing and returns a request with a new `seq`.
    ///
    /// A view is fresh when every account has its listing, fetched within `refresh_after`, or
    /// when a run already fetching it has not finished. An account whose host said its request
    /// limit is used up until a later time counts as fresh until then. A request asks for the
    /// source the view needs, together with whatever a run that has not finished was asked
    /// for: that run's events are dropped from now on, and the new one fetches its part again.
    /// `None` for a view whose query names no source. The request's `host_override` is left
    /// `None`: the caller sets it from its configuration before starting the run.
    pub fn refresh_request(
        &mut self,
        view: &ViewQuery,
        now: DateTime<Utc>,
        refresh_after: Duration,
        force: bool,
    ) -> Option<QueueRequest> {
        let source = SourceKey::of(view)?;
        if !force {
            let fetching = self.inflight.as_ref().is_some_and(|run| match &source {
                SourceKey::Involvement => run.involvement,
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
            SourceKey::Search(text, search) => {
                if !searches.iter().any(|(t, _)| t == text) {
                    searches.push((text.to_string(), search));
                }
            }
        }
        self.seq += 1;
        self.inflight = Some(InFlight {
            seq: self.seq,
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
            host_override: None,
        })
    }

    fn is_fresh(
        &self,
        source: &SourceKey<'_>,
        now: DateTime<Utc>,
        refresh_after: Duration,
    ) -> bool {
        let refresh_after = TimeDelta::from_std(refresh_after).unwrap_or(TimeDelta::MAX);
        !self.accounts.is_empty()
            && self.accounts.iter().all(|account| {
                let rate_limited = account.error.as_ref().is_some_and(|(_, error)| {
                    error.kind == ProviderErrorKind::RateLimited
                        && error.retry_at.is_some_and(|at| at > now)
                });
                let recent = account.listing(source).is_some_and(|listing| {
                    listing
                        .fetched_at
                        .checked_add_signed(refresh_after)
                        .is_none_or(|stale_at| now < stale_at)
                });
                rate_limited || recent
            })
    }

    /// For a caller that drops a run before its [`QueueEvent::Finished`]: the queue stops
    /// saying it refreshes, and the events of that run are dropped from now on.
    pub fn cancel_refresh(&mut self) {
        self.inflight = None;
        for account in &mut self.accounts {
            account.refreshing = false;
        }
    }

    /// Applies an event of the run with `seq`. Events of an older run are dropped. Returns
    /// whether anything a frontend draws changed.
    pub fn apply(&mut self, seq: u64, event: QueueEvent, now: DateTime<Utc>) -> bool {
        if self.inflight.as_ref().is_none_or(|run| run.seq != seq) {
            return false;
        }
        match event {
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
                match search {
                    None => account.involvement = Some(listing),
                    Some(text) => {
                        account.searches.insert(text, listing);
                    }
                }
                account.sync_involvement();
                if account.error.as_ref().is_some_and(|(at, _)| *at < seq) {
                    account.error = None;
                }
                true
            }
            QueueEvent::Enriched { host, updates } => {
                let Some(account) = self.accounts.iter_mut().find(|a| a.host == host) else {
                    return false;
                };
                let updates: HashMap<String, _> = updates.into_iter().collect();
                let mut changed = false;
                for listing in account.listings_mut() {
                    for row in &mut listing.rows {
                        if let Some(update) = updates.get(&row.item.node_id)
                            && (row.item.threads != update.threads || row.item.ci != update.ci)
                        {
                            row.item.threads = update.threads.clone();
                            row.item.ci = update.ci.clone();
                            changed = true;
                        }
                    }
                }
                changed
            }
            QueueEvent::Local { updates } => {
                let mut changed = false;
                for (key, facts) in updates {
                    let Some(account) = self.accounts.iter_mut().find(|a| a.host == key.host)
                    else {
                        continue;
                    };
                    for listing in account.listings_mut() {
                        for row in &mut listing.rows {
                            if row.item.key == key && row.local != Known::Known(facts.clone()) {
                                row.local = Known::Known(facts.clone());
                                changed = true;
                            }
                        }
                    }
                }
                changed
            }
            QueueEvent::Failed { host, error, .. } => {
                let account = self.account(&host, None);
                account.error = Some((seq, error));
                true
            }
            QueueEvent::Finished => {
                self.inflight = None;
                for account in &mut self.accounts {
                    account.refreshing = false;
                }
                true
            }
        }
    }

    /// The account of `host`, made when there is none. A login other than the one the account
    /// has is another account: the first release shows the active account of each host only,
    /// so it takes the place of the one before.
    fn account(&mut self, host: &str, login: Option<&str>) -> &mut Account {
        let refreshing = self.inflight.is_some();
        let at = match self.accounts.iter().position(|a| a.host == host) {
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
                Some(_) => *account = Account::new(host, Some(login.to_string())),
                None => account.login = Some(login.to_string()),
            }
        }
        account.refreshing = refreshing;
        account
    }

    /// The rows of `view`, sorted by its `sort:`. A row the query answers `No` for is left
    /// out; one it cannot answer for is kept and marked `uncertain`.
    pub fn rows(&self, view: &ViewQuery) -> Vec<VisibleRow<'_>> {
        let Some(source) = SourceKey::of(view) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        for account in &self.accounts {
            let Some(listing) = account.listing(&source) else {
                continue;
            };
            let viewer = account.login.as_deref().unwrap_or_default();
            for row in &listing.rows {
                match view.matches(row, viewer) {
                    Tri::No => {}
                    Tri::Yes => rows.push(VisibleRow {
                        row,
                        uncertain: false,
                    }),
                    Tri::Unknown => rows.push(VisibleRow {
                        row,
                        uncertain: true,
                    }),
                }
            }
        }
        let (key, descending) = view.sort();
        rows.sort_by(|a, b| compare(&a.row.item, &b.row.item, key, descending));
        rows
    }

    /// How many rows `view` has; `None` while its listing was never fetched.
    pub fn count(&self, view: &ViewQuery) -> Option<usize> {
        let source = SourceKey::of(view)?;
        self.accounts
            .iter()
            .any(|account| account.listing(&source).is_some())
            .then(|| self.rows(view).len())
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
                    truncated: listing.is_some_and(|listing| listing.truncated),
                    error: account.error.as_ref().map(|(_, error)| error.clone()),
                }
            })
            .collect()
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

/// Gives the rows of `listing` the enrichment and local facts the same rows had in any listing
/// of `account`, where the host did not send new ones.
fn carry_over(account: &Account, listing: &mut Listing) {
    let known: HashMap<&QueueItemKey, &QueueRow> = account
        .involvement
        .iter()
        .chain(account.searches.values())
        .flat_map(|listing| &listing.rows)
        .map(|row| (&row.item.key, row))
        .collect();
    for row in &mut listing.rows {
        let Some(before) = known.get(&row.item.key) else {
            continue;
        };
        if row.item.threads == Known::Unknown {
            row.item.threads = before.item.threads.clone();
        }
        if row.item.ci == Known::Unknown {
            row.item.ci = before.item.ci.clone();
        }
        if row.local == Known::Unknown {
            row.local = before.local.clone();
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
        parts.push(format!("first {LIST_CAP} shown"));
    }
    parts.join(" · ")
}

/// What an account's failure says in the status line, without the full stop a line with more
/// after it does not take.
fn error_text(error: &ProviderError, clock: &Clock) -> String {
    if error.kind == ProviderErrorKind::RateLimited {
        let host = host_name(error);
        return match error.retry_at {
            Some(at) => format!(
                "{host}'s request limit is used up until {}",
                clock.time_of_day(at)
            ),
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
    use crate::review_queue::provider::QueueEnrichment;
    use crate::review_queue::run::QueuePart;
    use crate::review_queue::run::tests::{enrichment, item};
    use crate::review_queue::{CiRollup, DiffSize, LocalFacts, ThreadCount};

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
            login: "niklas".to_string(),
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
        assert_eq!(queue.count(&involvement), None);
        assert!(queue.apply(
            new.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 2)]
            ),
            at(0)
        ));
        assert_eq!(numbers(&queue.rows(&involvement)), [2]);
        // Nor does a finished run take events.
        queue.apply(new.seq, QueueEvent::Finished, at(0));
        assert!(!queue.apply(new.seq, listed("github.com", None, Vec::new()), at(0)));
        assert_eq!(numbers(&queue.rows(&involvement)), [2]);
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

        assert_eq!(numbers(&queue.rows(&involvement)), [1]);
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

        let request = queue
            .refresh_request(&involvement, at(61), FRESH, false)
            .unwrap();
        queue.apply(
            request.seq,
            listed(
                "github.com",
                None,
                vec![requested("github.com", "acme/app", 3)],
            ),
            at(61),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(61));
        assert_eq!(queue.accounts(&involvement)[0].error, None);
        assert_eq!(numbers(&queue.rows(&involvement)), [3]);
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(65))),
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
        assert_eq!(queue.count(&involvement), None);
        assert_eq!(queue.count(&mine), Some(0));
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
        let rows = queue.rows(&resolved);
        assert_eq!(numbers(&rows), [3, 1]);
        assert_eq!(
            rows.iter().map(|row| row.uncertain).collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(queue.count(&resolved), Some(2));

        assert_eq!(numbers(&queue.rows(&view("in:queue"))), [3, 2, 1]);
        assert_eq!(
            numbers(&queue.rows(&view("in:queue sort:updated-asc"))),
            [1, 2, 3]
        );
        assert_eq!(numbers(&queue.rows(&view("in:queue sort:size"))), [2, 1, 3]);
        assert_eq!(
            numbers(&queue.rows(&view("in:queue sort:size-asc"))),
            [1, 2, 3]
        );
        assert_eq!(
            numbers(&queue.rows(&view("in:queue sort:repo-asc"))),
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
        queue.apply(
            request.seq,
            listed("github.com", None, vec![one.clone(), two]),
            at(80),
        );
        let rows = queue.rows(&involvement);
        let first = rows.iter().find(|row| row.row.item.key == one.key).unwrap();
        assert_eq!(first.row.local, Known::Known(facts));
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
        let rows = queue.rows(&involvement);
        let first = rows.iter().find(|row| row.row.item.key == one.key).unwrap();
        assert_eq!(first.row.item.ci, Known::Known(CiRollup::Failing));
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
        let rows = queue.rows(&view("author:@me why:team"));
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
        assert_eq!(numbers(&queue.rows(&team)), [1]);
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
        assert_eq!(numbers(&queue.rows(&involvement)), [2, 1]);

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
        assert_eq!(numbers(&queue.rows(&involvement)), [3, 2]);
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
        assert_eq!(queue.count(&involvement), None);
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
                login: "niklas".to_string(),
                search: None,
                items: vec![requested("github.com", "acme/app", 1)],
                truncated: true,
            },
            at(0),
        );
        queue.apply(request.seq, QueueEvent::Finished, at(0));
        assert_eq!(
            queue.status_line(&involvement, &Clock::fixed(at(4))),
            "updated 4m ago · first 200 shown"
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
             ago · first 200 shown"
        );
    }
}
