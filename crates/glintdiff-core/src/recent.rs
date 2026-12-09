//! The repositories opened before: the list a start page offers, and what it says about each.
//!
//! **The list** ([`RecentRepositories`]) is state, not configuration: it lives in the file
//! [`crate::config_paths::ConfigPaths::recent_file`] names, in the per-user state directory,
//! never in `config.toml` and never inside a repository. It holds the working tree of each
//! repository as an absolute path and the time it was last opened, and nothing else: no
//! branch, no review content, no token. At most [`MAX_RECENT_REPOSITORIES`] entries, the most
//! recent first.
//!
//! - A path from the file is data. It is never expanded (`~` and `$VAR` mean nothing in it),
//!   never run, and an entry that is not an absolute path is not an entry. Opening one is the
//!   caller's business and goes the way opening any folder does.
//! - Reading is tolerant: a file that is missing, too large, damaged or of another version is
//!   an empty list.
//! - A change reads the file again and updates that entry before writing to a temporary file
//!   next to it and renaming (readable by its owner only). Without an OS file lock, two apps
//!   writing at the exact same instant can still race; in normal sequential use neither drops
//!   the other's entries.
//!
//! **A glance** ([`glance`], [`GlanceRun`]) is what can be said about a listed repository
//! without opening its review: whether the folder is still a repository, the branch it is on,
//! and a line from its review database ([`crate::store::ReviewStore::glance`]). It reads
//! `HEAD` and that database, read-only, and creates nothing; it never lists changes, never
//! reads the index or the working tree and never uses the network. A caller with a window
//! runs it on a thread ([`GlanceRun`]).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::git::GitRepository;
use crate::store::{ReviewGlance, ReviewStore};
use crate::worker::WorkerNotify;

/// The most repositories the list holds. Opening one more drops the one opened longest ago.
pub const MAX_RECENT_REPOSITORIES: usize = 12;

/// A list file larger than this was not written by GlintDiff and is not read.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// The version of the file format. A file of another version is an empty list.
const FILE_VERSION: u32 = 1;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// One repository of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentRepository {
    /// The repository's working tree, as an absolute path.
    pub path: PathBuf,
    pub opened_at: DateTime<Utc>,
}

impl RecentRepository {
    /// The name the repository goes by in a list: its folder.
    pub fn name(&self) -> String {
        repository_name(&self.path)
    }
}

/// The name a repository at `path` goes by in a list: its folder, or the path itself where
/// that has no name (a drive, the root).
pub fn repository_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[derive(Serialize, Deserialize)]
struct StoredList {
    version: u32,
    repositories: Vec<StoredEntry>,
}

#[derive(Serialize, Deserialize)]
struct StoredEntry {
    path: String,
    opened_at: DateTime<Utc>,
}

/// The repositories opened before, the most recent first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentRepositories {
    entries: Vec<RecentRepository>,
}

impl RecentRepositories {
    /// Reads the list from `file`. Whatever cannot be used is left out, and a file that
    /// cannot be used at all is an empty list.
    pub fn load(file: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(file) else {
            return Self::default();
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return Self::default();
        }
        let Ok(text) = std::fs::read_to_string(file) else {
            return Self::default();
        };
        let Ok(stored) = serde_json::from_str::<StoredList>(&text) else {
            return Self::default();
        };
        if stored.version != FILE_VERSION {
            return Self::default();
        }
        Self::from_entries(
            stored
                .repositories
                .into_iter()
                .map(|entry| RecentRepository {
                    path: PathBuf::from(entry.path),
                    opened_at: entry.opened_at,
                }),
        )
    }

    /// A list of `entries` in the order given, by the rules a file is read with: an entry
    /// that is not an absolute path or repeats an earlier one is left out, and the list
    /// ends at [`MAX_RECENT_REPOSITORIES`]. For a caller that shows a list it made itself.
    pub fn from_entries(entries: impl IntoIterator<Item = RecentRepository>) -> Self {
        let mut kept: Vec<RecentRepository> = Vec::new();
        for entry in entries {
            // Taken as written: a relative path, `~/…` among them, names nothing.
            if !entry.path.is_absolute() || kept.iter().any(|e| e.path == entry.path) {
                continue;
            }
            kept.push(entry);
            if kept.len() == MAX_RECENT_REPOSITORIES {
                break;
            }
        }
        Self { entries: kept }
    }

    pub fn entries(&self) -> &[RecentRepository] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The listed paths, the most recent first.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.entries.iter().map(|e| e.path.clone()).collect()
    }

    /// Puts `repository` first in the list kept in `file`, as opened at `now`, and returns
    /// the list as it was written. `repository` is the working tree of a repository that was
    /// just opened, as an absolute path.
    pub fn record(file: &Path, repository: &Path, now: DateTime<Utc>) -> Result<Self> {
        if !repository.is_absolute() {
            return Err(CoreError::InvalidOperation(format!(
                "a remembered repository needs an absolute path, not {}",
                repository.display()
            )));
        }
        if repository.to_str().is_none() {
            // The file is text: a path that is not Unicode cannot be written to it whole,
            // and is not written in part.
            return Ok(Self::load(file));
        }
        let mut list = Self::load(file);
        list.entries.retain(|e| e.path != repository);
        list.entries.insert(
            0,
            RecentRepository {
                path: repository.to_path_buf(),
                opened_at: now,
            },
        );
        list.entries.truncate(MAX_RECENT_REPOSITORIES);
        list.write(file)?;
        Ok(list)
    }

    /// Takes `repository` out of the list kept in `file` and returns the list as it is then.
    pub fn forget(file: &Path, repository: &Path) -> Result<Self> {
        let mut list = Self::load(file);
        let before = list.entries.len();
        list.entries.retain(|e| e.path != repository);
        if list.entries.len() != before {
            list.write(file)?;
        }
        Ok(list)
    }

    /// Forgets every repository: the file is removed. No file is no error.
    pub fn clear(file: &Path) -> Result<()> {
        match std::fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CoreError::Io(e)),
        }
    }

    fn write(&self, file: &Path) -> Result<()> {
        let stored = StoredList {
            version: FILE_VERSION,
            repositories: self
                .entries
                .iter()
                .filter_map(|e| {
                    Some(StoredEntry {
                        path: e.path.to_str()?.to_string(),
                        opened_at: e.opened_at,
                    })
                })
                .collect(),
        };
        let mut text = serde_json::to_string_pretty(&stored)?;
        text.push('\n');
        write_owner_only(file, &text)
    }
}

/// Writes `text` to `file` whole or not at all: into a temporary file next to it, readable by
/// its owner only, which is then renamed over `file`. The directory is created when missing.
/// For the files of the state directory, which hold what is the user's to read.
pub(crate) fn write_owner_only(file: &Path, text: &str) -> Result<()> {
    let parent = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state.json".to_string());
    let temp = parent.join(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&temp)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written.and_then(|()| std::fs::rename(&temp, file)) {
        let _ = std::fs::remove_file(&temp);
        return Err(CoreError::Io(e));
    }
    Ok(())
}

/// What can be said about a listed repository without opening its review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryGlance {
    /// The folder is not there: deleted, moved, or on a volume that is not mounted.
    Missing,
    /// The folder is there and is not the working tree of a repository any more.
    NotARepository,
    /// The repository is there.
    Present {
        /// The branch it is on, or the name its review goes by when `HEAD` is on none.
        branch: String,
        /// What its review database holds about the review of that branch. `None` when
        /// there is no database, no review of the branch, or the database cannot be read
        /// right now.
        review: Option<ReviewGlance>,
    },
}

impl RepositoryGlance {
    /// Whether the repository can be opened.
    pub fn is_present(&self) -> bool {
        matches!(self, Self::Present { .. })
    }

    /// The line of review progress, when the review database has anything to say.
    pub fn progress(&self) -> Option<String> {
        match self {
            Self::Present { review, .. } => review.as_ref().and_then(ReviewGlance::line),
            Self::Missing | Self::NotARepository => None,
        }
    }

    /// What a list says in place of a branch when the repository cannot be opened.
    pub fn problem(&self) -> Option<&'static str> {
        match self {
            Self::Missing => Some("Missing: the folder is not there any more"),
            Self::NotARepository => Some("Missing: the folder is no Git repository any more"),
            Self::Present { .. } => None,
        }
    }
}

/// Looks at the repository whose working tree is `path`. Reads `HEAD` and the review
/// database, and writes nothing (see the module documentation).
pub fn glance(path: &Path) -> RepositoryGlance {
    if !path.is_dir() {
        return RepositoryGlance::Missing;
    }
    let Ok(git) = GitRepository::discover(path) else {
        return RepositoryGlance::NotARepository;
    };
    // The folder itself has to be the working tree: one that only lies inside another
    // repository is not the repository that was opened.
    let same = match (
        std::fs::canonicalize(path),
        std::fs::canonicalize(git.workdir()),
    ) {
        (Ok(listed), Ok(found)) => listed == found,
        _ => false,
    };
    if !same {
        return RepositoryGlance::NotARepository;
    }
    let branch = git.head_branch_name();
    let review = ReviewStore::glance(&ReviewStore::default_db_path(git.git_common_dir()), &branch)
        .filter(|review| !review.is_empty());
    RepositoryGlance::Present { branch, review }
}

/// Glances at several repositories on a background thread, for a caller that must not wait:
/// the answers arrive one by one, in the order of the paths.
pub struct GlanceRun {
    answers: mpsc::Receiver<(PathBuf, RepositoryGlance)>,
    notify: Arc<OnceLock<WorkerNotify>>,
}

impl GlanceRun {
    /// Starts glancing at `paths`. `notify`, when given, is called on the thread after each
    /// answer, so a caller that sleeps until something happens can take it. Dropping the run
    /// stops the thread after the repository it is looking at.
    pub fn start(paths: Vec<PathBuf>, notify: Option<WorkerNotify>) -> Self {
        let (tx, answers) = mpsc::channel();
        let slot = Arc::new(OnceLock::new());
        if let Some(notify) = notify {
            let _ = slot.set(notify);
        }
        let thread_notify = Arc::clone(&slot);
        // Without a thread there are no answers, which a list shows as rows without details.
        let _ = thread::Builder::new()
            .name("glintdiff-recent".to_string())
            .spawn(move || {
                for path in paths {
                    let answer = glance(&path);
                    if tx.send((path, answer)).is_err() {
                        break;
                    }
                    if let Some(notify) = thread_notify.get() {
                        notify();
                    }
                }
            });
        Self {
            answers,
            notify: slot,
        }
    }

    /// Has `notify` called on the glance thread after every answer from now on, and once now
    /// in case answers arrived before the caller had a waker.
    pub fn set_notify(&self, notify: WorkerNotify) {
        let _ = self.notify.set(notify.clone());
        notify();
    }

    /// The answers that have arrived since the last call.
    pub fn poll(&self) -> Vec<(PathBuf, RepositoryGlance)> {
        self.answers.try_iter().collect()
    }

    /// Waits for every answer that is still to come: for a caller that shows the result and
    /// not the list filling in (a headless render, a test).
    pub fn wait(self) -> Vec<(PathBuf, RepositoryGlance)> {
        self.answers.iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use chrono::TimeZone;

    use super::*;
    use crate::store::{AnchorKind, DiffSide, NewComment, ReviewStatus};

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 5, 9, minute, 0).unwrap()
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository with one commit on `branch`, in a folder of `root`.
    fn repository(root: &Path, name: &str, branch: &str) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", branch]);
        std::fs::write(repo.join("README.md"), "# Example\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);
        repo
    }

    /// Every file under `dir`, as paths relative to it, sorted.
    fn files_under(dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    out.push(path.strip_prefix(root).unwrap().display().to_string());
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    #[test]
    fn a_repository_that_is_opened_goes_first_and_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state/glintdiff/recent.json");
        let (app, platform) = (dir.path().join("example-app"), dir.path().join("platform"));

        assert!(RecentRepositories::load(&file).is_empty());
        RecentRepositories::record(&file, &app, at(1)).unwrap();
        RecentRepositories::record(&file, &platform, at(2)).unwrap();
        let list = RecentRepositories::record(&file, &app, at(3)).unwrap();

        assert_eq!(list.paths(), [app.clone(), platform.clone()]);
        assert_eq!(list.entries()[0].opened_at, at(3));
        assert_eq!(list.entries()[0].name(), "example-app");
        // What was returned is what the file holds.
        assert_eq!(RecentRepositories::load(&file), list);
        // Nothing is left next to it.
        assert_eq!(files_under(dir.path()), ["state/glintdiff/recent.json"]);
    }

    #[test]
    fn the_file_holds_paths_and_times_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        let app = dir.path().join("example-app");
        RecentRepositories::record(&file, &app, at(1)).unwrap();

        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            stored,
            serde_json::json!({
                "version": 1,
                "repositories": [
                    { "path": app.to_str().unwrap(), "opened_at": "2026-01-05T09:01:00Z" }
                ]
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn the_list_is_capped_and_drops_the_one_opened_longest_ago() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        for n in 0..MAX_RECENT_REPOSITORIES + 3 {
            let repo = dir.path().join(format!("repo-{n}"));
            RecentRepositories::record(&file, &repo, at(n as u32)).unwrap();
        }
        let list = RecentRepositories::load(&file);
        assert_eq!(list.entries().len(), MAX_RECENT_REPOSITORIES);
        assert_eq!(list.entries()[0].name(), "repo-14");
        assert_eq!(list.entries().last().unwrap().name(), "repo-3");
    }

    #[test]
    fn forgetting_one_and_clearing_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        let (app, platform) = (dir.path().join("example-app"), dir.path().join("platform"));
        RecentRepositories::record(&file, &app, at(1)).unwrap();
        RecentRepositories::record(&file, &platform, at(2)).unwrap();

        let list = RecentRepositories::forget(&file, &platform).unwrap();
        assert_eq!(list.paths(), std::slice::from_ref(&app));
        assert_eq!(RecentRepositories::load(&file).paths(), [app]);
        // One that is not listed changes nothing.
        let before = std::fs::read(&file).unwrap();
        RecentRepositories::forget(&file, &platform).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), before);

        RecentRepositories::clear(&file).unwrap();
        assert!(!file.exists());
        assert!(RecentRepositories::load(&file).is_empty());
        // Clearing what is not there is no error.
        RecentRepositories::clear(&file).unwrap();
    }

    #[test]
    fn a_change_keeps_what_another_app_wrote_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        let (app, platform, tools) = (
            dir.path().join("example-app"),
            dir.path().join("platform"),
            dir.path().join("tools"),
        );
        // One app has read the list; another one records a repository; the first records
        // its own. Neither loses the other's.
        let stale = RecentRepositories::record(&file, &app, at(1)).unwrap();
        RecentRepositories::record(&file, &platform, at(2)).unwrap();
        assert_eq!(stale.paths(), std::slice::from_ref(&app));
        let list = RecentRepositories::record(&file, &tools, at(3)).unwrap();
        assert_eq!(list.paths(), [tools, platform, app]);
    }

    #[test]
    fn a_path_from_the_file_is_taken_as_written_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        let app = dir.path().join("example-app");
        let entry =
            |path: &str| serde_json::json!({ "path": path, "opened_at": "2026-01-05T09:01:00Z" });
        let write = |repositories: Vec<serde_json::Value>| {
            std::fs::write(
                &file,
                serde_json::json!({ "version": 1, "repositories": repositories }).to_string(),
            )
            .unwrap();
        };

        // Nothing is expanded and nothing relative is resolved: such an entry names nothing.
        write(vec![
            entry("~/src/example-app"),
            entry("$HOME/src/example-app"),
            entry("src/example-app"),
            entry(""),
            entry(app.to_str().unwrap()),
            entry(app.to_str().unwrap()),
        ]);
        assert_eq!(
            RecentRepositories::load(&file).paths(),
            std::slice::from_ref(&app)
        );

        // More entries than the list holds: the first ones.
        write(
            (0..40)
                .map(|n| entry(dir.path().join(format!("repo-{n}")).to_str().unwrap()))
                .collect(),
        );
        assert_eq!(
            RecentRepositories::load(&file).entries().len(),
            MAX_RECENT_REPOSITORIES
        );

        // A relative path is never recorded either.
        assert!(RecentRepositories::record(&file, Path::new("example-app"), at(1)).is_err());
    }

    #[test]
    fn a_file_that_cannot_be_used_is_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        let app = dir.path().join("example-app");
        let valid = serde_json::json!({
            "version": 1,
            "repositories": [{ "path": app.to_str().unwrap(), "opened_at": "2026-01-05T09:01:00Z" }]
        });

        for text in [
            String::new(),
            "not json".to_string(),
            "[]".to_string(),
            // Another version of the format.
            valid.to_string().replace("\"version\":1", "\"version\":2"),
            // Larger than anything GlintDiff writes.
            format!("{}{}", valid, " ".repeat(MAX_FILE_BYTES as usize)),
        ] {
            std::fs::write(&file, &text).unwrap();
            assert!(RecentRepositories::load(&file).is_empty(), "{text:.40}");
        }
        // A directory of that name.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(RecentRepositories::load(&file).is_empty());
        std::fs::remove_dir(&file).unwrap();

        // The next repository that is opened starts the list again.
        std::fs::write(&file, "not json").unwrap();
        let list = RecentRepositories::record(&file, &app, at(1)).unwrap();
        assert_eq!(list.paths(), [app]);
    }

    #[test]
    fn a_glance_says_the_branch_and_what_the_review_database_holds() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repository(dir.path(), "example-app", "main");
        git(&repo, &["checkout", "-b", "feature/proj-7-export"]);

        // No review database yet: the branch, and nothing about a review.
        assert_eq!(
            glance(&repo),
            RepositoryGlance::Present {
                branch: "feature/proj-7-export".to_string(),
                review: None,
            }
        );

        {
            let store = ReviewStore::open(&repo.join(".git/glintdiff.db")).unwrap();
            let session = store
                .ensure_session("feature/proj-7-export", None, None)
                .unwrap();
            store
                .set_file_review(
                    session.id,
                    "README.md",
                    ReviewStatus::Reviewed,
                    "h",
                    None,
                    None,
                )
                .unwrap();
            store
                .add_comment(&NewComment {
                    session_id: session.id,
                    path: None,
                    anchor_kind: AnchorKind::Branch,
                    side: DiffSide::New,
                    start_line: None,
                    end_line: None,
                    hunk_hash: None,
                    label: "question".into(),
                    blocking: false,
                    body: "Why?".to_string(),
                    snippet: None,
                })
                .unwrap();
        }
        let seen = glance(&repo);
        assert!(seen.is_present());
        assert_eq!(
            seen.progress().as_deref(),
            Some("1 file marked reviewed · 1 open comment")
        );
        assert_eq!(seen.problem(), None);

        // The review of another branch is not this branch's.
        git(&repo, &["checkout", "main"]);
        assert_eq!(
            glance(&repo),
            RepositoryGlance::Present {
                branch: "main".to_string(),
                review: None,
            }
        );
    }

    #[test]
    fn a_glance_writes_nothing_into_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        // A repository that was never reviewed has no database, and gets none.
        let fresh = repository(dir.path(), "fresh", "main");
        let before = files_under(&fresh);
        assert!(glance(&fresh).is_present());
        assert_eq!(files_under(&fresh), before);
        assert!(!fresh.join(".git/glintdiff.db").exists());

        // One that was reviewed and is closed has its database and no file beside it; that
        // stays so, and the database stays as it is.
        let reviewed = repository(dir.path(), "reviewed", "main");
        let db = reviewed.join(".git/glintdiff.db");
        {
            let store = ReviewStore::open(&db).unwrap();
            let session = store.ensure_session("main", None, None).unwrap();
            store
                .set_file_review(
                    session.id,
                    "README.md",
                    ReviewStatus::Reviewed,
                    "h",
                    None,
                    None,
                )
                .unwrap();
        }
        let before = files_under(&reviewed);
        let bytes = std::fs::read(&db).unwrap();
        assert!(before.iter().any(|f| f == ".git/glintdiff.db"));
        assert!(!before.iter().any(|f| f.starts_with(".git/glintdiff.db-")));
        assert_eq!(
            glance(&reviewed).progress().as_deref(),
            Some("1 file marked reviewed")
        );
        assert_eq!(files_under(&reviewed), before);
        assert_eq!(std::fs::read(&db).unwrap(), bytes);
    }

    #[test]
    fn a_repository_that_is_gone_is_said_to_be_missing() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        assert_eq!(glance(&gone), RepositoryGlance::Missing);
        assert!(glance(&gone).problem().is_some());
        assert_eq!(glance(&gone).progress(), None);

        // A file where the folder was.
        std::fs::write(&gone, "").unwrap();
        assert_eq!(glance(&gone), RepositoryGlance::Missing);

        // A folder that is no repository.
        let plain = dir.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert_eq!(glance(&plain), RepositoryGlance::NotARepository);

        // A folder inside a repository is not the repository that was opened.
        let repo = repository(dir.path(), "example-app", "main");
        let inside = repo.join("docs");
        std::fs::create_dir(&inside).unwrap();
        assert_eq!(glance(&inside), RepositoryGlance::NotARepository);
        assert!(glance(&repo).is_present());
    }

    #[test]
    fn a_run_answers_for_every_path_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repository(dir.path(), "example-app", "main");
        let gone = dir.path().join("gone");

        let answers = GlanceRun::start(vec![repo.clone(), gone.clone()], None).wait();
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0].0, repo);
        assert!(answers[0].1.is_present());
        assert_eq!(answers[1], (gone, RepositoryGlance::Missing));

        // With a caller that sleeps: it is woken after each answer.
        let woken = std::sync::Arc::new(AtomicU64::new(0));
        let count = std::sync::Arc::clone(&woken);
        let notify: WorkerNotify = std::sync::Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let run = GlanceRun::start(vec![repo.clone(), repo], Some(notify));
        let mut seen = Vec::new();
        while seen.len() < 2 {
            seen.extend(run.poll());
            thread::yield_now();
        }
        assert!(seen.iter().all(|(_, answer)| answer.is_present()));
        // The thread wakes its caller right after it sends.
        while woken.load(Ordering::SeqCst) < 2 {
            thread::yield_now();
        }
    }
}
