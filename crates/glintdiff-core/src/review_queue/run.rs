//! The background run that fills a Review Queue: one thread that asks each host's provider
//! for the viewer, the listings and the facts that cost a second request, joins the listed
//! rows with what the local clones know, and streams what it learns as [`QueueEvent`]s.
//!
//! It follows [`crate::recent::GlanceRun`]: a thread of its own (`glintdiff-review-queue`), a
//! channel, a [`WorkerNotify`] called after each event, and a handle whose drop stops the run
//! at the next request boundary. It is not a request on the per-repository worker: the queue
//! belongs to no repository.
//!
//! Per host, in this order: [`ReviewQueueProvider::viewer`], then one
//! [`ReviewQueueProvider::list`] per requested search (at most [`LIST_CAP`] rows each; the
//! `ReviewRequested` and `Reviewed` listings merge into one involvement listing, in which a
//! row both found has both flags), then the local join of the listed rows, then
//! [`ReviewQueueProvider::enrich`] in batches of [`ENRICH_BATCH`] for the rows whose facts are
//! unknown. Rows are sent ([`QueueEvent::Listed`]) before any enrichment, so they show at once.
//! A failure in one part or one host is sent as [`QueueEvent::Failed`] and the run goes on with
//! the rest; [`QueueEvent::Finished`] is always the last event.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;

use crate::error::{CoreError, Result};
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::review_queue::provider::{
    QueueEnrichment, QueueListing, QueueSearch, ReviewQueueProvider,
};
use crate::review_queue::query::HostSearch;
use crate::review_queue::{Known, LocalFacts, QueueItem, QueueItemKey, local};
use crate::worker::WorkerNotify;

/// The most rows one search lists.
pub const LIST_CAP: usize = 200;

/// The most pull requests one enrichment request asks about.
pub const ENRICH_BATCH: usize = 10;

/// What a run fetches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueRequest {
    /// Tells this run's events from those of an older one.
    pub seq: u64,
    /// Fetch the involvement set (review requested + reviewed).
    pub involvement: bool,
    /// Custom searches to fetch, keyed by the view's query text.
    pub searches: Vec<(String, HostSearch)>,
    /// The `[github] host` setting, which stands in for a remote's host when a clone's remote
    /// URL uses an SSH alias. The local join matches clones with it; the caller sets it from
    /// its configuration.
    pub host_override: Option<String>,
}

/// The part of a run a failure belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuePart {
    /// Building the host's provider: its login could not be resolved, or the host is not one
    /// the provider serves.
    Providers,
    Viewer,
    List,
    Enrich,
    Local,
}

/// What a run learned, in the order it learned it.
#[derive(Clone, Debug, PartialEq)]
pub enum QueueEvent {
    /// The login the host's credentials belong to.
    Viewer { host: String, login: String },
    /// One listing: the involvement listing when `search` is `None`, else the custom search
    /// kept under that query text. It replaces the listing it is of.
    Listed {
        host: String,
        login: String,
        search: Option<String>,
        items: Vec<QueueItem>,
        truncated: bool,
    },
    /// Thread counts and CI of listed rows, by `node_id`.
    Enriched {
        host: String,
        updates: Vec<(String, QueueEnrichment)>,
    },
    /// What the local clones know about listed rows.
    Local {
        updates: Vec<(QueueItemKey, LocalFacts)>,
    },
    /// One part of one host failed; the run went on with the rest.
    Failed {
        host: String,
        part: QueuePart,
        error: ProviderError,
    },
    /// The run is over. Always the last event.
    Finished,
}

/// The providers of a run, one per host, or why the host's provider could not be built.
pub type ProviderSlots = Vec<(String, Result<Box<dyn ReviewQueueProvider>>)>;

/// A run of the Review Queue on a background thread. Dropping it stops the run at the next
/// request boundary: a request already sent to a host is not interrupted, and nothing is sent
/// after it.
pub struct ReviewQueueRun {
    seq: u64,
    events: mpsc::Receiver<QueueEvent>,
    notify: Arc<OnceLock<WorkerNotify>>,
    stop: Arc<AtomicBool>,
    /// Whether `Finished` was handed out: a thread that ended without sending it (it
    /// panicked) still ends the run for the caller.
    finished: AtomicBool,
}

impl ReviewQueueRun {
    /// Starts fetching `request`. `providers` is called on the run's thread, because building
    /// a provider may run a program (`gh auth token`). `repositories` are the known working
    /// trees the local join looks for clones in, the most recently opened first. `notify`,
    /// when given, is called on the thread after each event.
    pub fn start(
        request: QueueRequest,
        providers: impl FnOnce() -> ProviderSlots + Send + 'static,
        repositories: Vec<PathBuf>,
        notify: Option<WorkerNotify>,
    ) -> Self {
        let (tx, events) = mpsc::channel();
        let slot = Arc::new(OnceLock::new());
        if let Some(notify) = notify {
            let _ = slot.set(notify);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let seq = request.seq;
        let out = Emitter {
            tx,
            notify: Arc::clone(&slot),
            stop: Arc::clone(&stop),
        };
        // Without a thread there are no events; `poll` then ends the run with `Finished`.
        let _ = thread::Builder::new()
            .name("glintdiff-review-queue".to_string())
            .spawn(move || {
                run(&request, providers, &repositories, &out);
                out.send(QueueEvent::Finished);
            });
        Self {
            seq,
            events,
            notify: slot,
            stop,
            finished: AtomicBool::new(false),
        }
    }

    /// The `seq` of the request this run fetches.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Has `notify` called on the run's thread after every event from now on, and once now in
    /// case events arrived before the caller had a waker.
    pub fn set_notify(&self, notify: WorkerNotify) {
        let _ = self.notify.set(notify.clone());
        notify();
    }

    /// The events that have arrived since the last call. Never waits.
    pub fn poll(&self) -> Vec<QueueEvent> {
        let mut out = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => self.hand_out(event, &mut out),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.end(&mut out);
                    break;
                }
            }
        }
        out
    }

    /// Waits for every event that is still to come: for a caller that shows the result and
    /// not the queue filling in (a headless render, a test).
    pub fn wait(self) -> Vec<QueueEvent> {
        let mut out = Vec::new();
        for event in self.events.iter() {
            self.hand_out(event, &mut out);
        }
        self.end(&mut out);
        out
    }

    fn hand_out(&self, event: QueueEvent, out: &mut Vec<QueueEvent>) {
        if self.finished.load(Ordering::Relaxed) {
            return;
        }
        if event == QueueEvent::Finished {
            self.finished.store(true, Ordering::Relaxed);
        }
        out.push(event);
    }

    /// The thread is gone: the run is over, whether or not it said so.
    fn end(&self, out: &mut Vec<QueueEvent>) {
        if !self.finished.swap(true, Ordering::Relaxed) {
            out.push(QueueEvent::Finished);
        }
    }
}

impl Drop for ReviewQueueRun {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The thread's side of the channel.
struct Emitter {
    tx: mpsc::Sender<QueueEvent>,
    notify: Arc<OnceLock<WorkerNotify>>,
    stop: Arc<AtomicBool>,
}

impl Emitter {
    /// Whether the run was dropped: nothing more is to be asked of a host.
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Sends `event`; `false` when the run was dropped.
    fn send(&self, event: QueueEvent) -> bool {
        if self.stopped() || self.tx.send(event).is_err() {
            return false;
        }
        if let Some(notify) = self.notify.get() {
            notify();
        }
        true
    }

    fn failed(&self, host: &str, part: QueuePart, error: ProviderError) -> bool {
        self.send(QueueEvent::Failed {
            host: host.to_string(),
            part,
            error,
        })
    }
}

/// Whether to go on with the next host or part, or the run was dropped.
enum Flow {
    Continue,
    Stop,
}

fn run(
    request: &QueueRequest,
    providers: impl FnOnce() -> ProviderSlots,
    repositories: &[PathBuf],
    out: &Emitter,
) {
    if out.stopped() {
        return;
    }
    for (host, slot) in providers() {
        if out.stopped() {
            return;
        }
        let flow = match slot {
            Ok(provider) => run_host(request, &host, provider.as_ref(), repositories, out),
            Err(error) => {
                let error = provider_error(error, "review-queue", &host);
                if out.failed(&host, QueuePart::Providers, error) {
                    Flow::Continue
                } else {
                    Flow::Stop
                }
            }
        };
        if matches!(flow, Flow::Stop) {
            return;
        }
    }
}

/// Asks `provider` for everything `request` wants from `host`.
fn run_host(
    request: &QueueRequest,
    host: &str,
    provider: &dyn ReviewQueueProvider,
    repositories: &[PathBuf],
    out: &Emitter,
) -> Flow {
    let name = provider.provider_name();
    let failed = |part, error| {
        if out.failed(host, part, provider_error(error, name, host)) {
            Flow::Continue
        } else {
            Flow::Stop
        }
    };
    let login = match provider.viewer() {
        Ok(login) => login,
        Err(error) => return failed(QueuePart::Viewer, error),
    };
    if !out.send(QueueEvent::Viewer {
        host: host.to_string(),
        login: login.clone(),
    }) {
        return Flow::Stop;
    }

    // Every row this host listed, once, in the order first listed.
    let mut listed: Vec<QueueItem> = Vec::new();
    let mut seen: HashSet<QueueItemKey> = HashSet::new();
    let mut note = |items: &[QueueItem]| {
        for item in items {
            if seen.insert(item.key.clone()) {
                listed.push(item.clone());
            }
        }
    };

    if request.involvement {
        // Half an involvement listing is none: after a failed half the other is not asked for.
        let merged = match list(provider, &QueueSearch::ReviewRequested, out) {
            None => return Flow::Stop,
            Some(Err(error)) => Err(error),
            Some(Ok(requested)) => match list(provider, &QueueSearch::Reviewed, out) {
                None => return Flow::Stop,
                Some(Err(error)) => Err(error),
                Some(Ok(reviewed)) => Ok(merge_involvement(requested, reviewed)),
            },
        };
        match merged {
            Ok(listing) => {
                note(&listing.items);
                if !out.send(QueueEvent::Listed {
                    host: host.to_string(),
                    login: login.clone(),
                    search: None,
                    items: listing.items,
                    truncated: listing.truncated,
                }) {
                    return Flow::Stop;
                }
            }
            Err(error) => {
                if let Flow::Stop = failed(QueuePart::List, error) {
                    return Flow::Stop;
                }
            }
        }
    }

    for (text, search) in &request.searches {
        let answer = match list(provider, &QueueSearch::Custom(search.clone()), out) {
            None => return Flow::Stop,
            Some(answer) => answer,
        };
        match answer {
            Ok(listing) => {
                let items = dedupe(listing.items);
                note(&items);
                if !out.send(QueueEvent::Listed {
                    host: host.to_string(),
                    login: login.clone(),
                    search: Some(text.clone()),
                    items,
                    truncated: listing.truncated,
                }) {
                    return Flow::Stop;
                }
            }
            Err(error) => {
                if let Flow::Stop = failed(QueuePart::List, error) {
                    return Flow::Stop;
                }
            }
        }
    }

    if listed.is_empty() {
        return Flow::Continue;
    }
    if out.stopped() {
        return Flow::Stop;
    }
    let keys: Vec<QueueItemKey> = listed.iter().map(|item| item.key.clone()).collect();
    let updates = local::join(&keys, repositories, request.host_override.as_deref());
    if !out.send(QueueEvent::Local { updates }) {
        return Flow::Stop;
    }

    let mut asked = HashSet::new();
    let unknown: Vec<String> = listed
        .iter()
        .filter(|item| item.threads == Known::Unknown || item.ci == Known::Unknown)
        .filter(|item| !item.node_id.is_empty() && asked.insert(item.node_id.clone()))
        .map(|item| item.node_id.clone())
        .collect();
    for batch in unknown.chunks(ENRICH_BATCH) {
        if out.stopped() {
            return Flow::Stop;
        }
        match provider.enrich(batch) {
            Ok(updates) => {
                if !out.send(QueueEvent::Enriched {
                    host: host.to_string(),
                    updates,
                }) {
                    return Flow::Stop;
                }
            }
            Err(error) => {
                if let Flow::Stop = failed(QueuePart::Enrich, error) {
                    return Flow::Stop;
                }
            }
        }
    }
    Flow::Continue
}

/// One listing, unless the run was dropped before it was asked for.
fn list(
    provider: &dyn ReviewQueueProvider,
    search: &QueueSearch,
    out: &Emitter,
) -> Option<Result<QueueListing>> {
    if out.stopped() {
        return None;
    }
    Some(provider.list(search, LIST_CAP))
}

/// The involvement listing: the rows a review is requested on, then the rows only reviewed.
/// A row both listings have is one row with both flags.
fn merge_involvement(requested: QueueListing, reviewed: QueueListing) -> QueueListing {
    let mut items: Vec<QueueItem> = Vec::new();
    let mut index: HashMap<QueueItemKey, usize> = HashMap::new();
    let halves = [(requested.items, true), (reviewed.items, false)];
    for (half, is_requested) in halves {
        for mut item in half {
            if let Some(&at) = index.get(&item.key) {
                let kept = &mut items[at];
                kept.involvement.review_requested |= is_requested;
                kept.involvement.reviewed |= !is_requested;
                if kept.my_review.is_none() {
                    kept.my_review = item.my_review;
                }
                continue;
            }
            if is_requested {
                item.involvement.review_requested = true;
            } else {
                item.involvement.reviewed = true;
            }
            index.insert(item.key.clone(), items.len());
            items.push(item);
        }
    }
    QueueListing {
        items,
        truncated: requested.truncated || reviewed.truncated,
    }
}

/// `items` with a row listed twice (a page boundary that moved) kept once.
fn dedupe(items: Vec<QueueItem>) -> Vec<QueueItem> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.key.clone()))
        .collect()
}

/// `error` as a provider failure: the one it carries, or [`ProviderErrorKind::Other`] with its
/// sentence.
fn provider_error(error: CoreError, provider: &str, host: &str) -> ProviderError {
    match error {
        CoreError::ProviderRequest(error) => error,
        other => ProviderError {
            provider: provider.to_string(),
            host: Some(host.to_string()),
            kind: ProviderErrorKind::Other,
            retry_at: None,
            message: other.to_string(),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::providers::ReviewState;
    use crate::review_queue::{CiRollup, Involvement, MyReview, QueueAuthor, ThreadCount};

    pub(crate) fn item(host: &str, repo_path: &str, number: u64) -> QueueItem {
        let at = Utc.with_ymd_and_hms(2026, 12, 8, 9, 0, 0).unwrap()
            + chrono::Duration::minutes(i64::try_from(number).unwrap());
        QueueItem {
            key: QueueItemKey {
                host: host.to_string(),
                repo_path: repo_path.to_string(),
                number,
            },
            node_id: format!("PR_{repo_path}_{number}"),
            url: format!("https://{host}/{repo_path}/pull/{number}"),
            title: format!("Change {number}"),
            author: QueueAuthor {
                login: "maria".to_string(),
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
                review_requested: false,
                reviewed: false,
            },
            my_review: None,
            threads: Known::Unknown,
            ci: Known::Unknown,
        }
    }

    pub(crate) fn enrichment(unresolved: u32) -> QueueEnrichment {
        QueueEnrichment {
            threads: Known::Known(ThreadCount {
                unresolved,
                total: unresolved,
            }),
            ci: Known::Known(CiRollup::Passing),
        }
    }

    pub(crate) fn failure(kind: ProviderErrorKind, message: &str) -> CoreError {
        CoreError::ProviderRequest(ProviderError {
            provider: "fake".to_string(),
            host: Some("github.com".to_string()),
            kind,
            retry_at: None,
            message: message.to_string(),
        })
    }

    /// A provider that answers from fixed listings and records what it was asked.
    pub(crate) struct FakeProvider {
        pub host: String,
        pub login: Result<String>,
        pub requested: Vec<QueueItem>,
        pub reviewed: Vec<QueueItem>,
        pub custom: Vec<QueueItem>,
        pub list_error: Option<QueueSearch>,
        /// Fail the enrichment batch that asks about this id.
        pub enrich_fails_for: Option<String>,
        pub calls: Arc<Mutex<Vec<String>>>,
        /// Hold `list` until the test lets it go.
        pub gate: Option<Arc<(Mutex<bool>, std::sync::Condvar)>>,
        /// Dropped with the provider, so a test can see it go.
        pub guard: Option<Arc<()>>,
    }

    impl FakeProvider {
        pub(crate) fn new(host: &str) -> Self {
            Self {
                host: host.to_string(),
                login: Ok("niklas".to_string()),
                requested: Vec::new(),
                reviewed: Vec::new(),
                custom: Vec::new(),
                list_error: None,
                enrich_fails_for: None,
                calls: Arc::new(Mutex::new(Vec::new())),
                gate: None,
                guard: None,
            }
        }
    }

    impl ReviewQueueProvider for FakeProvider {
        fn provider_name(&self) -> &'static str {
            "fake"
        }

        fn host(&self) -> &str {
            &self.host
        }

        fn viewer(&self) -> Result<String> {
            self.calls.lock().unwrap().push("viewer".to_string());
            match &self.login {
                Ok(login) => Ok(login.clone()),
                Err(_) => Err(failure(
                    ProviderErrorKind::Unauthenticated,
                    "No GitHub login was found.",
                )),
            }
        }

        fn list(&self, search: &QueueSearch, cap: usize) -> Result<QueueListing> {
            assert_eq!(cap, LIST_CAP);
            if let Some(gate) = &self.gate {
                let (open, wake) = &**gate;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = wake.wait(open).unwrap();
                }
            }
            let name = match search {
                QueueSearch::ReviewRequested => "list:requested",
                QueueSearch::Reviewed => "list:reviewed",
                QueueSearch::Custom(_) => "list:custom",
            };
            self.calls.lock().unwrap().push(name.to_string());
            if self.list_error.as_ref() == Some(search) {
                return Err(failure(
                    ProviderErrorKind::RateLimited,
                    "GitHub's request limit is used up.",
                ));
            }
            let items = match search {
                QueueSearch::ReviewRequested => &self.requested,
                QueueSearch::Reviewed => &self.reviewed,
                QueueSearch::Custom(_) => &self.custom,
            };
            Ok(QueueListing {
                items: items.clone(),
                truncated: false,
            })
        }

        fn enrich(&self, node_ids: &[String]) -> Result<Vec<(String, QueueEnrichment)>> {
            assert!(node_ids.len() <= ENRICH_BATCH);
            self.calls
                .lock()
                .unwrap()
                .push(format!("enrich:{}", node_ids.len()));
            if let Some(bad) = &self.enrich_fails_for
                && node_ids.contains(bad)
            {
                return Err(CoreError::Http("the connection was reset".to_string()));
            }
            Ok(node_ids
                .iter()
                .map(|id| (id.clone(), enrichment(1)))
                .collect())
        }
    }

    fn request(involvement: bool, searches: Vec<(String, HostSearch)>) -> QueueRequest {
        QueueRequest {
            seq: 1,
            involvement,
            searches,
            host_override: None,
        }
    }

    fn slots(providers: Vec<FakeProvider>) -> impl FnOnce() -> ProviderSlots + Send + 'static {
        move || {
            providers
                .into_iter()
                .map(|p| {
                    let host = p.host.clone();
                    (host, Ok(Box::new(p) as Box<dyn ReviewQueueProvider>))
                })
                .collect()
        }
    }

    fn kind(event: &QueueEvent) -> String {
        match event {
            QueueEvent::Viewer { host, .. } => format!("viewer {host}"),
            QueueEvent::Listed { host, search, .. } => {
                format!(
                    "listed {host} {}",
                    search.as_deref().unwrap_or("involvement")
                )
            }
            QueueEvent::Enriched { host, updates } => format!("enriched {host} {}", updates.len()),
            QueueEvent::Local { updates } => format!("local {}", updates.len()),
            QueueEvent::Failed { host, part, .. } => format!("failed {host} {part:?}"),
            QueueEvent::Finished => "finished".to_string(),
        }
    }

    #[test]
    fn events_of_one_host_arrive_in_order_and_end_with_finished() {
        let mut fake = FakeProvider::new("github.com");
        fake.requested = (1..=12)
            .map(|n| item("github.com", "acme/app", n))
            .collect();
        fake.reviewed = vec![item("github.com", "acme/app", 30)];
        fake.custom = vec![item("github.com", "acme/lib", 2)];
        let calls = Arc::clone(&fake.calls);
        let search = HostSearch { terms: Vec::new() };
        let events = ReviewQueueRun::start(
            request(true, vec![("author:@me".to_string(), search)]),
            slots(vec![fake]),
            Vec::new(),
            None,
        )
        .wait();
        let kinds: Vec<String> = events.iter().map(kind).collect();
        assert_eq!(
            kinds,
            [
                "viewer github.com",
                "listed github.com involvement",
                "listed github.com author:@me",
                "local 14",
                "enriched github.com 10",
                "enriched github.com 4",
                "finished",
            ]
        );
        assert_eq!(
            *calls.lock().unwrap(),
            [
                "viewer",
                "list:requested",
                "list:reviewed",
                "list:custom",
                "enrich:10",
                "enrich:4"
            ]
        );
        // Nothing local: no clone among no repositories.
        let QueueEvent::Local { updates } = &events[3] else {
            panic!("{events:?}")
        };
        assert!(updates.iter().all(|(_, facts)| facts.clone.is_none()));
    }

    #[test]
    fn a_row_both_requested_and_reviewed_is_one_row_with_both_flags() {
        let mut fake = FakeProvider::new("github.com");
        let mut both = item("github.com", "acme/app", 1);
        fake.requested = vec![both.clone(), item("github.com", "acme/app", 2)];
        both.my_review = Some(MyReview {
            state: ReviewState::Commented,
            submitted_at: both.updated_at,
            commit_oid: Some("old".to_string()),
        });
        fake.reviewed = vec![both, item("github.com", "acme/app", 3)];
        let events = ReviewQueueRun::start(
            request(true, Vec::new()),
            slots(vec![fake]),
            Vec::new(),
            None,
        )
        .wait();
        let QueueEvent::Listed { items, search, .. } = &events[1] else {
            panic!("{events:?}")
        };
        assert_eq!(search, &None);
        let flags: Vec<(u64, bool, bool)> = items
            .iter()
            .map(|i| {
                (
                    i.key.number,
                    i.involvement.review_requested,
                    i.involvement.reviewed,
                )
            })
            .collect();
        assert_eq!(flags, [(1, true, true), (2, true, false), (3, false, true)]);
        assert!(items[0].my_review.is_some());
    }

    #[test]
    fn a_failing_enrichment_batch_leaves_only_its_rows_unknown() {
        let mut fake = FakeProvider::new("github.com");
        fake.requested = (1..=15)
            .map(|n| item("github.com", "acme/app", n))
            .collect();
        fake.enrich_fails_for = Some("PR_acme/app_12".to_string());
        let events = ReviewQueueRun::start(
            request(true, Vec::new()),
            slots(vec![fake]),
            Vec::new(),
            None,
        )
        .wait();
        let kinds: Vec<String> = events.iter().map(kind).collect();
        assert_eq!(
            kinds,
            [
                "viewer github.com",
                "listed github.com involvement",
                "local 15",
                "enriched github.com 10",
                "failed github.com Enrich",
                "finished",
            ]
        );
        let QueueEvent::Failed { error, .. } = &events[4] else {
            panic!()
        };
        // An error that is no provider failure is one of kind `Other`, with its sentence.
        assert_eq!(error.kind, ProviderErrorKind::Other);
        assert_eq!(error.host.as_deref(), Some("github.com"));
        assert!(error.message.contains("the connection was reset"));
    }

    #[test]
    fn one_failing_host_leaves_the_others_and_a_missing_provider_is_reported() {
        let mut down = FakeProvider::new("github.example.com");
        down.requested = vec![item("github.example.com", "corp/app", 1)];
        down.list_error = Some(QueueSearch::ReviewRequested);
        let down_calls = Arc::clone(&down.calls);
        let mut up = FakeProvider::new("github.com");
        up.requested = vec![item("github.com", "acme/app", 1)];
        let providers = move || -> ProviderSlots {
            vec![
                (
                    "ghe.invalid".to_string(),
                    Err(failure(
                        ProviderErrorKind::Unauthenticated,
                        "No login was found for ghe.invalid.",
                    )),
                ),
                (
                    "github.example.com".to_string(),
                    Ok(Box::new(down) as Box<dyn ReviewQueueProvider>),
                ),
                (
                    "github.com".to_string(),
                    Ok(Box::new(up) as Box<dyn ReviewQueueProvider>),
                ),
            ]
        };
        let events =
            ReviewQueueRun::start(request(true, Vec::new()), providers, Vec::new(), None).wait();
        let kinds: Vec<String> = events.iter().map(kind).collect();
        assert_eq!(
            kinds,
            [
                "failed ghe.invalid Providers",
                "viewer github.example.com",
                "failed github.example.com List",
                "viewer github.com",
                "listed github.com involvement",
                "local 1",
                "enriched github.com 1",
                "finished",
            ]
        );
        // Half an involvement listing is none: the reviewed half is not asked for.
        assert_eq!(*down_calls.lock().unwrap(), ["viewer", "list:requested"]);
        let QueueEvent::Failed { error, .. } = &events[0] else {
            panic!()
        };
        assert_eq!(error.kind, ProviderErrorKind::Unauthenticated);
        let QueueEvent::Failed { error, .. } = &events[2] else {
            panic!()
        };
        assert_eq!(error.kind, ProviderErrorKind::RateLimited);
    }

    #[test]
    fn a_viewer_that_cannot_be_told_skips_the_host() {
        let mut fake = FakeProvider::new("github.com");
        fake.login = Err(CoreError::Provider("signed out".to_string()));
        let calls = Arc::clone(&fake.calls);
        let events = ReviewQueueRun::start(
            request(true, Vec::new()),
            slots(vec![fake]),
            Vec::new(),
            None,
        )
        .wait();
        let kinds: Vec<String> = events.iter().map(kind).collect();
        assert_eq!(kinds, ["failed github.com Viewer", "finished"]);
        assert_eq!(*calls.lock().unwrap(), ["viewer"]);
    }

    #[test]
    fn listed_rows_arrive_before_enrichment_and_wake_the_caller() {
        let mut fake = FakeProvider::new("github.com");
        fake.requested = vec![item("github.com", "acme/app", 1)];
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&woken);
        let notify: WorkerNotify = Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let run = ReviewQueueRun::start(
            QueueRequest {
                seq: 7,
                ..request(true, Vec::new())
            },
            slots(vec![fake]),
            Vec::new(),
            Some(notify),
        );
        assert_eq!(run.seq(), 7);
        let events = run.wait();
        let listed = events
            .iter()
            .position(|e| matches!(e, QueueEvent::Listed { .. }))
            .unwrap();
        let enriched = events
            .iter()
            .position(|e| matches!(e, QueueEvent::Enriched { .. }))
            .unwrap();
        assert!(listed < enriched);
        assert_eq!(woken.load(Ordering::Relaxed), events.len());
    }

    #[test]
    fn dropping_a_run_stops_it() {
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let mut fake = FakeProvider::new("github.com");
        fake.requested = vec![item("github.com", "acme/app", 1)];
        fake.gate = Some(Arc::clone(&gate));
        let calls = Arc::clone(&fake.calls);
        // The provider is dropped with the thread's last reference to it.
        let alive = Arc::new(());
        fake.guard = Some(Arc::clone(&alive));
        let providers = slots(vec![fake]);
        let (tx, woken) = mpsc::channel();
        let notify: WorkerNotify = Arc::new(move || {
            let _ = tx.send(());
        });
        let run = ReviewQueueRun::start(
            request(true, Vec::new()),
            providers,
            Vec::new(),
            Some(notify),
        );
        // The viewer is told; the listing blocks.
        woken.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = run.poll();
        assert_eq!(
            first.iter().map(kind).collect::<Vec<_>>(),
            ["viewer github.com"]
        );
        drop(run);
        {
            let (open, wake) = &*gate;
            *open.lock().unwrap() = true;
            wake.notify_all();
        }
        // The thread ends: its providers are dropped, and nothing more was asked of the host.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&alive) > 1 && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(Arc::strong_count(&alive), 1, "the run's thread did not end");
        assert_eq!(*calls.lock().unwrap(), ["viewer", "list:requested"]);
        // No event was sent after the drop: nothing woke the caller again.
        assert!(woken.try_recv().is_err());
    }

    #[test]
    fn a_run_whose_thread_ended_without_finishing_still_finishes() {
        let providers = || -> ProviderSlots { panic!("a provider that cannot be built") };
        let run = ReviewQueueRun::start(request(true, Vec::new()), providers, Vec::new(), None);
        let events = run.wait();
        assert_eq!(events, [QueueEvent::Finished]);
    }
}
