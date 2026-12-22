//! The Review Queue's background work in the terminal: the runs and the clone search that
//! [`crate::queue_view::QueuePanel`] asks for through its effects, held by the event loop of a
//! review and by the picker of `glintdiff queue`.
//!
//! Nothing here decides anything about the queue. A run is started from the request the core
//! queue made, its events go back to the panel as they are, and the providers are built on the
//! run's own thread (`queue_providers` may run `gh`). Dropping a run stops it; the panel has
//! already been told (`ReviewQueue::cancel_refresh`) when that happens before its `Finished`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};

use glintdiff_core::config::AppConfig;
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::config_write::ConfigWriter;
use glintdiff_core::providers::github_queue::queue_providers;
use glintdiff_core::pull_request::RepositorySearch;
use glintdiff_core::recent::RecentRepositories;
use glintdiff_core::review_queue::QueueItemKey;
use glintdiff_core::review_queue::detail::{DetailFetch, DetailRequest};
use glintdiff_core::review_queue::local::LocalScan;
use glintdiff_core::review_queue::run::{LocalRequest, QueueEvent, QueueRequest, ReviewQueueRun};
use glintdiff_core::review_queue::{ReviewQueue, Snoozes};
use glintdiff_core::worker::WorkerNotify;

use crate::config_save::{WriteJob, Written};
use crate::queue_view::QueueMsg;

/// The runs of the queue on their way, and the search for a row's clone.
pub(crate) struct QueueRuns {
    notify: WorkerNotify,
    network: Option<ReviewQueueRun>,
    local: Option<ReviewQueueRun>,
    /// The row whose clone is looked for, whether the recent repositories are among those
    /// looked in, and the search.
    search: Option<(QueueItemKey, bool, RepositorySearch)>,
    /// The reading of pull request details, started on the first request. It builds its
    /// providers from the settings it started with, and is dropped with the runs.
    detail: Option<DetailFetch>,
    /// The thread settings are written on, started with the first write. It outlives the runs:
    /// leaving the queue takes no write back.
    writer: Option<ConfigWriter<Written>>,
}

impl QueueRuns {
    /// Runs that set `wake` after each event, the flag the event loop waits on.
    pub(crate) fn new(wake: Arc<AtomicBool>) -> Self {
        Self {
            notify: Arc::new(move || wake.store(true, Ordering::Release)),
            network: None,
            local: None,
            search: None,
            detail: None,
            writer: None,
        }
    }

    /// Asks for a write of settings; the answer comes back from [`Self::written`].
    pub(crate) fn write(&mut self, job: WriteJob, paths: &ConfigPaths) {
        let notify = Arc::clone(&self.notify);
        let failed = job.failed();
        self.writer
            .get_or_insert_with(|| ConfigWriter::new(paths.clone(), move || notify()))
            .run(move |paths| job.run(paths), failed);
    }

    /// The answer to a write, when one is there.
    pub(crate) fn written(&mut self) -> Option<Written> {
        self.writer.as_mut()?.poll()
    }

    /// Takes over the writes `other` still waits for.
    pub(crate) fn keep_writes_of(&mut self, other: &mut Self) {
        self.writer = other.writer.take();
    }

    /// Returns a wake callback that sets the event loop's ready flag when background work lands.
    pub(crate) fn wake_cb(&self) -> Box<dyn Fn() + Send + Sync> {
        let notify = Arc::clone(&self.notify);
        Box::new(move || notify())
    }

    /// Asks for the details of one pull request; the answer comes back from [`Self::poll`].
    pub(crate) fn read_detail(&mut self, request: DetailRequest, config: &AppConfig) {
        let config = config.clone();
        let notify = Arc::clone(&self.notify);
        self.detail
            .get_or_insert_with(|| {
                DetailFetch::start(move || queue_providers(&config), Some(notify))
            })
            .request(request);
    }

    /// Starts the network run of `request`, dropping the one on its way: the queue's
    /// `refresh_request` already took its sources over.
    pub(crate) fn start(&mut self, request: QueueRequest, config: &AppConfig, known: Vec<PathBuf>) {
        let providers_config = config.clone();
        self.network = Some(ReviewQueueRun::start(
            request,
            move || queue_providers(&providers_config),
            local_scan(config, known),
            Some(Arc::clone(&self.notify)),
        ));
    }

    /// Starts the local join of the rows the queue holds, dropping the one on its way.
    pub(crate) fn start_local(
        &mut self,
        request: LocalRequest,
        config: &AppConfig,
        known: Vec<PathBuf>,
    ) {
        self.local = Some(ReviewQueueRun::start_local(
            request,
            local_scan(config, known),
            Some(Arc::clone(&self.notify)),
        ));
    }

    /// Starts looking for the clone of `key`'s repository among `known`.
    pub(crate) fn find(&mut self, key: QueueItemKey, config: &AppConfig, known: Vec<PathBuf>) {
        let search = RepositorySearch::start(
            key.reference(),
            known,
            config,
            Some(Arc::clone(&self.notify)),
        );
        let recent = config.ui.remember_recent_repositories;
        self.search = Some((key, recent, search));
    }

    /// Drops every run, the search and the reading of details.
    pub(crate) fn stop(&mut self) {
        self.network = None;
        self.local = None;
        self.search = None;
        self.detail = None;
    }

    /// What arrived since the last call, as messages for the panel. A run is dropped once its
    /// `Finished` is handed on.
    pub(crate) fn poll(&mut self) -> Vec<QueueMsg> {
        let mut out = Vec::new();
        for slot in [&mut self.local, &mut self.network] {
            let Some(run) = slot.as_ref() else {
                continue;
            };
            let seq = run.seq();
            let mut finished = false;
            for event in run.poll() {
                finished |= event == QueueEvent::Finished;
                out.push(QueueMsg::Event {
                    seq,
                    event: Box::new(event),
                });
            }
            if finished {
                *slot = None;
            }
        }
        if let Some((key, recent, search)) = &self.search
            && let Some(clone) = search.poll()
        {
            out.push(QueueMsg::Found {
                key: key.clone(),
                clone,
                recent: *recent,
            });
            self.search = None;
        }
        if let Some(fetch) = &self.detail {
            // Read before the answers: once it is gone, `poll` answers what it left, and the
            // next request starts another.
            let alive = fetch.is_alive();
            out.extend(
                fetch
                    .poll()
                    .into_iter()
                    .map(|answer| QueueMsg::Detail(Box::new(answer))),
            );
            if !alive {
                self.detail = None;
            }
        }
        out
    }
}

fn local_scan(config: &AppConfig, known: Vec<PathBuf>) -> LocalScan {
    LocalScan {
        repositories: known,
        host_override: config.github.host.clone(),
    }
}

/// The repositories a row's clone is looked for in: `current` (the review on screen), then the
/// recently opened ones, the most recent first, each once. While recent repositories are not
/// remembered, the list is not read.
pub(crate) fn known_repositories(
    current: Option<&Path>,
    config: &AppConfig,
    paths: &ConfigPaths,
) -> Vec<PathBuf> {
    let mut known: Vec<PathBuf> = current.map(Path::to_path_buf).into_iter().collect();
    if config.ui.remember_recent_repositories
        && let Some(file) = paths.recent_file()
    {
        for path in RecentRepositories::load(file).paths() {
            if !known.contains(&path) {
                known.push(path);
            }
        }
    }
    known
}

/// The queue as the last run left it, when it is on: the snapshot file and the snoozes, read
/// once when a session starts and before the terminal is taken.
pub(crate) fn load_snapshot(config: &AppConfig, paths: &ConfigPaths) -> ReviewQueue {
    if !config.review_queue.enabled {
        return ReviewQueue::default();
    }
    let mut queue = paths
        .review_queue_file()
        .map(ReviewQueue::load)
        .unwrap_or_default();
    if let Some(file) = paths.review_queue_snooze_file() {
        queue.set_snoozes(Snoozes::load(file));
    }
    queue
}

/// Keeps the listings of `queue` for the next start. The snoozes are not written with them:
/// only when something about them changed here, a snoozed pull request that a refresh no
/// longer lists, say.
pub(crate) fn save_snapshot(
    queue: &mut ReviewQueue,
    now: DateTime<Utc>,
    paths: &ConfigPaths,
) -> Option<String> {
    let file = paths.review_queue_file()?;
    if let Err(e) = queue.save(file) {
        return Some(format!(
            "Could not keep the Review Queue for the next start: {e}"
        ));
    }
    if queue.has_snooze_changes() {
        return save_snoozes(queue, now, paths);
    }
    None
}

/// Keeps what changed here about the snoozes of `queue`, applied to the file as it is, so the
/// snoozes another running GlintDiff kept stay; those whose time has come at `now` go. Local only: nothing is sent to a host.
pub(crate) fn save_snoozes(
    queue: &mut ReviewQueue,
    now: DateTime<Utc>,
    paths: &ConfigPaths,
) -> Option<String> {
    let file = paths.review_queue_snooze_file()?;
    queue
        .save_snoozes(file, now)
        .err()
        .map(|e| format!("Could not keep the snoozed pull requests for the next start: {e}"))
}

/// Removes what the queue keeps between starts: for turning it off.
pub(crate) fn delete_queue_files(paths: &ConfigPaths) {
    if let Some(file) = paths.review_queue_file() {
        let _ = ReviewQueue::delete(file);
    }
    if let Some(file) = paths.review_queue_snooze_file() {
        let _ = Snoozes::delete(file);
    }
}

/// Puts `repository` first among the recent repositories, when they are remembered, so the
/// queue finds it as a clone. A relative path (`--repo .`) is made absolute first: the list
/// keeps absolute paths only.
pub(crate) fn record_recent(repository: &Path, config: &AppConfig, paths: &ConfigPaths) {
    if !config.ui.remember_recent_repositories {
        return;
    }
    let Ok(repository) = std::path::absolute(repository) else {
        return;
    };
    if let Some(file) = paths.recent_file() {
        let _ = RecentRepositories::record(file, &repository, Utc::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glintdiff_core::config_paths::{PathEnv, Platform};

    fn paths_in(state: &Path) -> ConfigPaths {
        ConfigPaths::from_env(&PathEnv {
            platform: Platform::Unix,
            xdg_config_home: Some(state.join("config").into()),
            xdg_state_home: Some(state.join("state").into()),
            ..PathEnv::default()
        })
    }

    #[test]
    fn a_relative_repository_is_remembered_by_its_absolute_path() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let config = AppConfig::default();
        assert!(config.ui.remember_recent_repositories);

        // `glintdiff --repo .` opens the working tree under a relative path.
        record_recent(Path::new("."), &config, &paths);
        record_recent(Path::new("some/clone"), &config, &paths);

        let cwd = std::env::current_dir().unwrap();
        let remembered = RecentRepositories::load(paths.recent_file().unwrap()).paths();
        assert_eq!(remembered.len(), 2, "{remembered:?}");
        assert!(remembered.iter().all(|path| path.is_absolute()));
        assert_eq!(remembered[0], std::path::absolute("some/clone").unwrap());
        assert!(remembered[0].starts_with(&cwd));
        assert_eq!(remembered[1], std::path::absolute(".").unwrap());
        assert_eq!(
            known_repositories(None, &config, &paths),
            remembered,
            "the queue looks for clones in what was remembered"
        );
    }

    #[test]
    fn nothing_is_remembered_while_remembering_is_off() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let mut config = AppConfig::default();
        config.ui.remember_recent_repositories = false;
        record_recent(Path::new("."), &config, &paths);
        assert!(!paths.recent_file().unwrap().exists());
    }
}
