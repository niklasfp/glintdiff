//! The background run that fills a Review Queue: one thread that asks each host's provider
//! for the viewer, the listings and the facts that cost a second request, joins the listed
//! rows with what the local clones know, and streams what it learns as [`QueueEvent`]s.
//!
//! It follows [`crate::recent::GlanceRun`]: a thread of its own (`glintdiff-review-queue`), a
//! channel, a [`WorkerNotify`] called after each event, and a handle whose drop stops the run
//! at the next request boundary. It is not a request on the per-repository worker: the queue
//! belongs to no repository.
//!
//! Once the providers are built, [`QueueEvent::Hosts`] names the hosts the run asks. Per host,
//! in this order: [`ReviewQueueProvider::viewer`], then one [`ReviewQueueProvider::list`] per
//! requested search (at most [`LIST_CAP`] rows each; the `ReviewRequested` and `Reviewed`
//! listings merge into one involvement listing, in which a row both found has both flags),
//! then the local join of the listed rows, then [`ReviewQueueProvider::enrich`] in batches of
//! [`ENRICH_BATCH`] for the rows whose facts are unknown. Rows are sent
//! ([`QueueEvent::Listed`]) before any enrichment, so they show at once.
//!
//! A failure is sent as [`QueueEvent::Failed`]. One that says the host will not answer for now
//! ([`ends_host`]: `RateLimited`, `Unauthenticated`, `Unreachable`, `NotConfigured` or
//! `Forbidden`) ends the host's part of the run: nothing more is asked of it, the rows it
//! already listed are still joined locally, and the run goes on with the next host. Any other failure leaves
//! the rest of the host's work to be done. [`QueueEvent::Finished`] is always the last event,
//! also when the thread panics.
//!
//! [`ReviewQueueRun::start_local`] is the same run without a host: the local join of rows the
//! queue already has (from its snapshot, or after a review was opened), with no provider and
//! no network.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;

use crate::error::{CoreError, Result};
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::review_queue::local::{KnownClones, LocalScan};
use crate::review_queue::provider::{
    QueueEnrichment, QueueListing, QueueSearch, ReviewQueueProvider,
};
use crate::review_queue::query::HostSearch;
use crate::review_queue::{Known, LocalFacts, QueueItem, QueueItemKey};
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
}

/// A run of the local join alone, for rows the queue already has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalRequest {
    /// Tells this run's events from those of an older one.
    pub seq: u64,
    /// The rows to look up, each once.
    pub keys: Vec<QueueItemKey>,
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

/// The step one host's part of a run is at, for the indicator of both frontends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueStep {
    /// Asking the host whose login the credentials are.
    Viewer,
    /// Listing the host's pull requests.
    Listing,
    /// Matching the listed rows with the local clones.
    Joining,
    /// Asking for thread counts and CI of the rows that need them: `done` of `total` rows.
    Enriching { done: usize, total: usize },
}

/// What a run learned, in the order it learned it.
#[derive(Clone, Debug, PartialEq)]
pub enum QueueEvent {
    /// The hosts this run asks, once their providers are built, before anything about any of
    /// them. A host that is not among them is no longer one the queue is fetched from.
    Hosts { hosts: Vec<String> },
    /// The host's part of the run is at `step`. Sent as each step starts, and after each
    /// batch of enrichment; it changes no row.
    Progress { host: String, step: QueueStep },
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
    /// One part of one host failed.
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

/// Whether a failure says the host will not answer for now, so nothing more is asked of it in
/// this run: its request limit is used up, the login is missing or refused, the provider is not
/// configured, the host forbids the request, or the host cannot be reached.
pub fn ends_host(error: &ProviderError) -> bool {
    matches!(
        error.kind,
        ProviderErrorKind::RateLimited
            | ProviderErrorKind::Unauthenticated
            | ProviderErrorKind::Unreachable
            | ProviderErrorKind::NotConfigured
            | ProviderErrorKind::Forbidden
    )
}

/// A run of the Review Queue on a background thread. Dropping it stops the run at the next
/// request boundary: a request already sent to a host is not interrupted, and nothing is sent
/// after it.
pub struct ReviewQueueRun {
    seq: u64,
    events: mpsc::Receiver<QueueEvent>,
    notify: Arc<OnceLock<WorkerNotify>>,
    stop: Arc<AtomicBool>,
    /// Whether `Finished` was handed out: a run whose thread could not even start still ends
    /// for the caller.
    finished: AtomicBool,
}

impl ReviewQueueRun {
    /// Starts fetching `request`. `providers` is called on the run's thread, because building
    /// a provider may run a program (`gh auth token`). `local` says where the local join looks
    /// for clones. `notify`, when given, is called on the thread after each event.
    pub fn start(
        request: QueueRequest,
        providers: impl FnOnce() -> ProviderSlots + Send + 'static,
        local: LocalScan,
        notify: Option<WorkerNotify>,
    ) -> Self {
        Self::spawn(request.seq, notify, move |out| {
            run(&request, providers, &local, out);
        })
    }

    /// Starts the local join of `request`'s rows: no provider is built and nothing goes over
    /// the network. Its events are one [`QueueEvent::Local`] and [`QueueEvent::Finished`].
    pub fn start_local(
        request: LocalRequest,
        local: LocalScan,
        notify: Option<WorkerNotify>,
    ) -> Self {
        Self::spawn(request.seq, notify, move |out| {
            let stopped = || out.stopped();
            let updates = KnownClones::scan_until(&local, &stopped)
                .and_then(|clones| clones.join_until(&request.keys, &stopped));
            if let Some(updates) = updates {
                out.send(QueueEvent::Local { updates });
            }
        })
    }

    fn spawn(
        seq: u64,
        notify: Option<WorkerNotify>,
        body: impl FnOnce(&Emitter) + Send + 'static,
    ) -> Self {
        let (tx, events) = mpsc::channel();
        let slot = Arc::new(OnceLock::new());
        if let Some(notify) = notify {
            let _ = slot.set(notify);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let out = Emitter {
            tx,
            notify: Arc::clone(&slot),
            stop: Arc::clone(&stop),
        };
        // Without a thread there are no events; `poll` then ends the run with `Finished`.
        let _ = thread::Builder::new()
            .name("glintdiff-review-queue".to_string())
            .spawn(move || {
                // Sends `Finished` when the body is done, and while unwinding from a panic.
                let finish = Finish(&out);
                body(&out);
                drop(finish);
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
}

/// Sends [`QueueEvent::Finished`] when it is dropped: at the end of the run's thread, however
/// it ends.
struct Finish<'a>(&'a Emitter);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.send(QueueEvent::Finished);
    }
}

/// What comes after one step of a host's work.
enum Step {
    /// Go on with the host.
    Go,
    /// The host will not answer for now: go on with the next one.
    HostDone,
    /// The run was dropped.
    Stop,
}

fn run(
    request: &QueueRequest,
    providers: impl FnOnce() -> ProviderSlots,
    local: &LocalScan,
    out: &Emitter,
) {
    if out.stopped() {
        return;
    }
    let slots = providers();
    let hosts = slots.iter().map(|(host, _)| host.clone()).collect();
    if !out.send(QueueEvent::Hosts { hosts }) {
        return;
    }
    // The known repositories are scanned once, when the first host has rows to join.
    let mut clones: Option<KnownClones> = None;
    for (host, slot) in slots {
        if out.stopped() {
            return;
        }
        let step = match slot {
            Ok(provider) => {
                let mut host_run = HostRun {
                    request,
                    host: &host,
                    provider: provider.as_ref(),
                    local,
                    clones: &mut clones,
                    out,
                };
                host_run.run()
            }
            Err(error) => {
                let error = provider_error(error, "review-queue", &host);
                if out.send(QueueEvent::Failed {
                    host: host.clone(),
                    part: QueuePart::Providers,
                    error,
                }) {
                    Step::HostDone
                } else {
                    Step::Stop
                }
            }
        };
        if matches!(step, Step::Stop) {
            return;
        }
    }
}

/// Everything a run asks of one host.
struct HostRun<'a> {
    request: &'a QueueRequest,
    host: &'a str,
    provider: &'a dyn ReviewQueueProvider,
    local: &'a LocalScan,
    clones: &'a mut Option<KnownClones>,
    out: &'a Emitter,
}

impl HostRun<'_> {
    /// Sends a failure of `part`, and says what comes after it.
    fn failed(&self, part: QueuePart, error: CoreError) -> Step {
        let error = provider_error(error, self.provider.provider_name(), self.host);
        let done = ends_host(&error);
        if !self.out.send(QueueEvent::Failed {
            host: self.host.to_string(),
            part,
            error,
        }) {
            Step::Stop
        } else if done {
            Step::HostDone
        } else {
            Step::Go
        }
    }

    fn listed(&self, login: &str, search: Option<String>, listing: QueueListing) -> bool {
        self.out.send(QueueEvent::Listed {
            host: self.host.to_string(),
            login: login.to_string(),
            search,
            items: listing.items,
            truncated: listing.truncated,
        })
    }

    /// One listing, unless the run was dropped before it was asked for.
    fn list(&self, search: &QueueSearch) -> Option<Result<QueueListing>> {
        if self.out.stopped() {
            return None;
        }
        Some(self.provider.list(search, LIST_CAP))
    }

    /// Says the host is at `step`; `false` when the run was dropped.
    fn at(&self, step: QueueStep) -> bool {
        self.out.send(QueueEvent::Progress {
            host: self.host.to_string(),
            step,
        })
    }

    fn run(&mut self) -> Step {
        if !self.at(QueueStep::Viewer) {
            return Step::Stop;
        }
        let login = match self.provider.viewer() {
            Ok(login) => login,
            Err(error) => {
                return match self.failed(QueuePart::Viewer, error) {
                    Step::Stop => Step::Stop,
                    Step::Go | Step::HostDone => Step::HostDone,
                };
            }
        };
        if !self.out.send(QueueEvent::Viewer {
            host: self.host.to_string(),
            login: login.clone(),
        }) {
            return Step::Stop;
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
        let mut host_done = false;
        if !self.at(QueueStep::Listing) {
            return Step::Stop;
        }

        if self.request.involvement {
            // Half an involvement listing is none: after a failed half the other is not asked
            // for.
            let merged = match self.list(&QueueSearch::ReviewRequested) {
                None => return Step::Stop,
                Some(Err(error)) => Err(error),
                Some(Ok(requested)) => match self.list(&QueueSearch::Reviewed) {
                    None => return Step::Stop,
                    Some(Err(error)) => Err(error),
                    Some(Ok(reviewed)) => Ok(merge_involvement(requested, reviewed)),
                },
            };
            match merged {
                Ok(listing) => {
                    note(&listing.items);
                    if !self.listed(&login, None, listing) {
                        return Step::Stop;
                    }
                }
                Err(error) => match self.failed(QueuePart::List, error) {
                    Step::Stop => return Step::Stop,
                    Step::HostDone => host_done = true,
                    Step::Go => {}
                },
            }
        }

        if !host_done {
            for (text, search) in &self.request.searches {
                match self.list(&QueueSearch::Custom(search.clone())) {
                    None => return Step::Stop,
                    Some(Ok(listing)) => {
                        let listing = QueueListing {
                            items: dedupe(listing.items),
                            truncated: listing.truncated,
                        };
                        note(&listing.items);
                        if !self.listed(&login, Some(text.clone()), listing) {
                            return Step::Stop;
                        }
                    }
                    Some(Err(error)) => match self.failed(QueuePart::List, error) {
                        Step::Stop => return Step::Stop,
                        Step::HostDone => {
                            host_done = true;
                            break;
                        }
                        Step::Go => {}
                    },
                }
            }
        }

        if listed.is_empty() {
            return Step::HostDone;
        }
        // The local join needs no host: the rows listed before a failure are joined too.
        if !self.at(QueueStep::Joining) {
            return Step::Stop;
        }
        let out = self.out;
        let stopped = || out.stopped();
        if self.clones.is_none() {
            *self.clones = KnownClones::scan_until(self.local, &stopped);
        }
        let Some(clones) = self.clones.as_ref() else {
            return Step::Stop;
        };
        let keys: Vec<QueueItemKey> = listed.iter().map(|item| item.key.clone()).collect();
        let Some(updates) = clones.join_until(&keys, &stopped) else {
            return Step::Stop;
        };
        if !self.out.send(QueueEvent::Local { updates }) {
            return Step::Stop;
        }
        if host_done {
            return Step::HostDone;
        }

        let mut asked = HashSet::new();
        let unknown: Vec<String> = listed
            .iter()
            .filter(|item| item.threads == Known::Unknown || item.ci == Known::Unknown)
            .filter(|item| !item.node_id.is_empty() && asked.insert(item.node_id.clone()))
            .map(|item| item.node_id.clone())
            .collect();
        let total = unknown.len();
        let mut done = 0;
        for batch in unknown.chunks(ENRICH_BATCH) {
            if !self.at(QueueStep::Enriching { done, total }) {
                return Step::Stop;
            }
            done += batch.len();
            match self.provider.enrich(batch) {
                Ok(updates) => {
                    if !self.out.send(QueueEvent::Enriched {
                        host: self.host.to_string(),
                        updates,
                    }) {
                        return Step::Stop;
                    }
                }
                Err(error) => match self.failed(QueuePart::Enrich, error) {
                    Step::Stop => return Step::Stop,
                    Step::HostDone => return Step::HostDone,
                    Step::Go => {}
                },
            }
        }
        Step::HostDone
    }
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
        /// Fail this search with `list_error_kind`.
        pub list_error: Option<QueueSearch>,
        pub list_error_kind: ProviderErrorKind,
        /// Fail the enrichment batch that asks about this id, with `enrich_error_kind`, or
        /// with an error that is no provider failure when that is `None`.
        pub enrich_fails_for: Option<String>,
        pub enrich_error_kind: Option<ProviderErrorKind>,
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
                login: Ok("acme-reviewer".to_string()),
                requested: Vec::new(),
                reviewed: Vec::new(),
                custom: Vec::new(),
                list_error: None,
                list_error_kind: ProviderErrorKind::RateLimited,
                enrich_fails_for: None,
                enrich_error_kind: None,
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
                    self.list_error_kind,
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
                return Err(match self.enrich_error_kind {
                    Some(kind) => failure(kind, "GitHub could not be reached."),
                    None => CoreError::Http("the connection was reset".to_string()),
                });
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
            QueueEvent::Hosts { hosts } => format!("hosts {}", hosts.join(" ")),
            QueueEvent::Progress { host, step } => format!("progress {host} {step:?}"),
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

    fn search(text: &str) -> (String, HostSearch) {
        (text.to_string(), HostSearch { terms: Vec::new() })
    }

    /// The events that say what a run learned; the progress between them is left out.
    fn kinds(events: &[QueueEvent]) -> Vec<String> {
        events
            .iter()
            .filter(|event| !matches!(event, QueueEvent::Progress { .. }))
            .map(kind)
            .collect()
    }

    /// `events` without the progress between them.
    fn learned(events: Vec<QueueEvent>) -> Vec<QueueEvent> {
        events
            .into_iter()
            .filter(|event| !matches!(event, QueueEvent::Progress { .. }))
            .collect()
    }

    /// The steps one run said it was at, in order.
    fn steps(events: &[QueueEvent]) -> Vec<(String, QueueStep)> {
        events
            .iter()
            .filter_map(|event| match event {
                QueueEvent::Progress { host, step } => Some((host.clone(), *step)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_run_says_each_step_and_counts_the_rows_it_enriches() {
        let mut fake = FakeProvider::new("github.com");
        fake.requested = (1..=23)
            .map(|n| item("github.com", "acme/app", n))
            .collect();
        let run = ReviewQueueRun::start(
            request(true, Vec::new()),
            slots(vec![fake]),
            LocalScan::default(),
            None,
        );
        let events = run.wait();
        let host = || "github.com".to_string();
        assert_eq!(
            steps(&events),
            [
                (host(), QueueStep::Viewer),
                (host(), QueueStep::Listing),
                (host(), QueueStep::Joining),
                (host(), QueueStep::Enriching { done: 0, total: 23 }),
                (
                    host(),
                    QueueStep::Enriching {
                        done: 10,
                        total: 23
                    }
                ),
                (
                    host(),
                    QueueStep::Enriching {
                        done: 20,
                        total: 23
                    }
                ),
            ]
        );
        // Each step is said before what it learns.
        let at = |wanted: &str| kinds(&events).iter().position(|k| k == wanted).unwrap();
        assert!(at("viewer github.com") < at("listed github.com involvement"));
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
        let events = ReviewQueueRun::start(
            request(true, vec![search("author:@me")]),
            slots(vec![fake]),
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        assert_eq!(
            kinds(&events),
            [
                "hosts github.com",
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
        let QueueEvent::Local { updates } = &events[4] else {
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
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        let QueueEvent::Listed { items, search, .. } = &events[2] else {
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
        // The first batch fails with an error that says nothing about the host.
        fake.enrich_fails_for = Some("PR_acme/app_3".to_string());
        let events = ReviewQueueRun::start(
            request(true, Vec::new()),
            slots(vec![fake]),
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        assert_eq!(
            kinds(&events),
            [
                "hosts github.com",
                "viewer github.com",
                "listed github.com involvement",
                "local 15",
                "failed github.com Enrich",
                "enriched github.com 5",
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
        let QueueEvent::Enriched { updates, .. } = &events[5] else {
            panic!()
        };
        // The rows of the failed batch stay unknown; the next batch's are enriched.
        assert!(updates.iter().all(|(id, _)| {
            let number: u64 = id.rsplit('_').next().unwrap().parse().unwrap();
            number > 10
        }));
    }

    #[test]
    fn a_host_that_will_not_answer_is_asked_nothing_more() {
        // A used-up request limit in the middle of the searches: no further search and no
        // enrichment goes to the host, and the rows it listed are still joined locally.
        let mut fake = FakeProvider::new("github.com");
        fake.requested = vec![item("github.com", "acme/app", 1)];
        fake.list_error = Some(QueueSearch::Custom(HostSearch { terms: Vec::new() }));
        let calls = Arc::clone(&fake.calls);
        let mut other = FakeProvider::new("github.example.com");
        other.requested = vec![item("github.example.com", "corp/app", 1)];
        let events = ReviewQueueRun::start(
            request(true, vec![search("author:@me"), search("repo:acme/app")]),
            slots(vec![fake, other]),
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        assert_eq!(
            kinds(&events),
            [
                "hosts github.com github.example.com",
                "viewer github.com",
                "listed github.com involvement",
                "failed github.com List",
                "local 1",
                // The other host is asked everything.
                "viewer github.example.com",
                "listed github.example.com involvement",
                "listed github.example.com author:@me",
                "listed github.example.com repo:acme/app",
                "local 1",
                "enriched github.example.com 1",
                "finished",
            ]
        );
        assert_eq!(
            *calls.lock().unwrap(),
            ["viewer", "list:requested", "list:reviewed", "list:custom"]
        );

        // The same for an enrichment batch: the batches after it are not asked for.
        let mut fake = FakeProvider::new("github.com");
        fake.requested = (1..=25)
            .map(|n| item("github.com", "acme/app", n))
            .collect();
        fake.enrich_fails_for = Some("PR_acme/app_1".to_string());
        fake.enrich_error_kind = Some(ProviderErrorKind::Unreachable);
        let calls = Arc::clone(&fake.calls);
        let events = ReviewQueueRun::start(
            request(true, Vec::new()),
            slots(vec![fake]),
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        assert_eq!(
            kinds(&events)[3..],
            ["local 25", "failed github.com Enrich", "finished"]
        );
        assert_eq!(
            *calls.lock().unwrap(),
            ["viewer", "list:requested", "list:reviewed", "enrich:10"]
        );
    }

    #[test]
    fn a_failure_that_says_nothing_about_the_host_leaves_its_other_searches() {
        let mut fake = FakeProvider::new("github.com");
        fake.custom = vec![item("github.com", "acme/app", 1)];
        fake.list_error = Some(QueueSearch::Reviewed);
        fake.list_error_kind = ProviderErrorKind::Other;
        let calls = Arc::clone(&fake.calls);
        let events = ReviewQueueRun::start(
            request(true, vec![search("author:@me")]),
            slots(vec![fake]),
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        assert_eq!(
            kinds(&events),
            [
                "hosts github.com",
                "viewer github.com",
                "failed github.com List",
                "listed github.com author:@me",
                "local 1",
                "enriched github.com 1",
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
                "enrich:1"
            ]
        );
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
        let events = ReviewQueueRun::start(
            request(true, Vec::new()),
            providers,
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        assert_eq!(
            kinds(&events),
            [
                "hosts ghe.invalid github.example.com github.com",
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
        let QueueEvent::Failed { error, .. } = &events[1] else {
            panic!()
        };
        assert_eq!(error.kind, ProviderErrorKind::Unauthenticated);
        let QueueEvent::Failed { error, .. } = &events[3] else {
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
            LocalScan::default(),
            None,
        )
        .wait();
        let events = learned(events);
        assert_eq!(
            kinds(&events),
            ["hosts github.com", "failed github.com Viewer", "finished"]
        );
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
            LocalScan::default(),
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
    fn a_local_run_joins_without_a_provider() {
        let keys = vec![
            item("github.com", "acme/app", 1).key,
            item("github.com", "acme/lib", 2).key,
        ];
        let run = ReviewQueueRun::start_local(
            LocalRequest {
                seq: 3,
                keys: keys.clone(),
            },
            LocalScan::default(),
            None,
        );
        assert_eq!(run.seq(), 3);
        let events = run.wait();
        assert_eq!(kinds(&events), ["local 2", "finished"]);
        let QueueEvent::Local { updates } = &events[0] else {
            panic!()
        };
        assert_eq!(
            updates
                .iter()
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>(),
            keys
        );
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
            LocalScan::default(),
            Some(notify),
        );
        // The hosts, the viewer and the steps before them are told; the listing blocks.
        for _ in 0..4 {
            woken.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        let first = run.poll();
        assert_eq!(kinds(&first), ["hosts github.com", "viewer github.com"]);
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
        let recorded = calls.lock().unwrap();
        assert!(
            recorded.as_slice() == ["viewer"]
                || recorded.as_slice() == ["viewer", "list:requested"],
            "expected run to stop before reviewed/enrich, got {recorded:?}"
        );
        // No event was sent after the drop: nothing woke the caller again.
        assert!(woken.try_recv().is_err());
    }

    #[test]
    fn a_run_whose_thread_panics_still_finishes_and_wakes_the_caller() {
        let providers = || -> ProviderSlots { panic!("a provider that cannot be built") };
        let (tx, woken) = mpsc::channel();
        let notify: WorkerNotify = Arc::new(move || {
            let _ = tx.send(());
        });
        let run = ReviewQueueRun::start(
            request(true, Vec::new()),
            providers,
            LocalScan::default(),
            Some(notify),
        );
        woken.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(run.wait(), [QueueEvent::Finished]);
    }
}
