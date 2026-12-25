//! The repositories opened before: the list Home offers, and what it says about each.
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
//! without opening its review: whether the folder is still a repository, and its worktrees
//! ([`crate::refs::list_worktrees`]) with their branches and a line each from the review
//! database. It reads the administrative files of the repository and that database, never the
//! index or a working tree. [`listed_repositories`] puts the list and its glances together: a
//! repository that was opened in several of its worktrees is listed once.
//!
//! **What waits uncommitted** ([`uncommitted_files`], [`UncommittedRun`]) is counted for one
//! working tree at a time. It reads the index and looks at every file of the tree, so it is
//! apart from the glance and asked for only by a list that shows it.
//!
//! Both are read-only, create nothing in any repository and never use the network. A caller
//! with a window runs them on a thread.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::git::GitRepository;
use crate::references::LinkResolver;
use crate::refs::{WorktreeInfo, list_worktrees};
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
                    path: crate::paths::plain(PathBuf::from(entry.path)),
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
        // One folder reached by two paths, one of them through a link, is one entry: it keeps
        // the path the user knows it by.
        let folder = repository.canonicalize().ok();
        let known = list.entries.iter().position(|e| {
            e.path == repository || (folder.is_some() && e.path.canonicalize().ok() == folder)
        });
        let path = match known {
            Some(at) => list.entries.remove(at).path,
            None => repository.to_path_buf(),
        };
        list.entries.insert(
            0,
            RecentRepository {
                path,
                opened_at: now,
            },
        );
        list.entries.truncate(MAX_RECENT_REPOSITORIES);
        list.write(file)?;
        Ok(list)
    }

    /// Takes the working trees `forgotten` out of the list kept in `file` and returns the list
    /// as it is then.
    pub fn forget(file: &Path, forgotten: &[PathBuf]) -> Result<Self> {
        let mut list = Self::load(file);
        let before = list.entries.len();
        list.entries.retain(|e| !forgotten.contains(&e.path));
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
        /// Its common Git directory, canonical where that is possible: the same for every
        /// worktree of it.
        common_dir: PathBuf,
        /// Its worktrees, the main one first. The one at the listed folder is the current
        /// one. Empty when they cannot be read.
        worktrees: Vec<WorktreeInfo>,
    },
}

impl RepositoryGlance {
    /// Whether the repository can be opened.
    pub fn is_present(&self) -> bool {
        matches!(self, Self::Present { .. })
    }

    /// What a list says in place of the worktrees when the repository cannot be opened.
    pub fn problem(&self) -> Option<&'static str> {
        match self {
            Self::Missing => Some("Missing: the folder is not there any more"),
            Self::NotARepository => Some("Missing: the folder is no Git repository any more"),
            Self::Present { .. } => None,
        }
    }

    /// The worktrees that have a working tree to open or to say something about.
    pub fn worktrees(&self) -> impl Iterator<Item = (&Path, &WorktreeInfo)> {
        let all: &[WorktreeInfo] = match self {
            Self::Present { worktrees, .. } => worktrees,
            Self::Missing | Self::NotARepository => &[],
        };
        all.iter()
            .filter_map(|worktree| Some((worktree.path.as_deref()?, worktree)))
    }
}

/// The repository whose working tree is `path`. The folder itself has to be the working tree:
/// one that only lies inside another repository is not the repository that was opened.
fn repository_at(path: &Path) -> Option<GitRepository> {
    let git = GitRepository::discover(path).ok()?;
    let listed = std::fs::canonicalize(path).ok()?;
    let found = std::fs::canonicalize(git.workdir()).ok()?;
    (listed == found).then_some(git)
}

/// Looks at the repository whose working tree is `path`, without reading its index or a
/// working tree, and writes nothing (see the module documentation).
pub fn glance(path: &Path) -> RepositoryGlance {
    if !path.is_dir() {
        return RepositoryGlance::Missing;
    }
    let Some(git) = repository_at(path) else {
        return RepositoryGlance::NotARepository;
    };
    let common_dir = git.git_common_dir();
    RepositoryGlance::Present {
        common_dir: crate::paths::resolved(common_dir).unwrap_or_else(|_| common_dir.to_path_buf()),
        // The list links no issue keys, so it needs none of the repository's patterns.
        worktrees: list_worktrees(&git, &LinkResolver::default()).unwrap_or_default(),
    }
}

/// How many files are not committed in the working tree at `path`: staged, changed and
/// untracked ones, a renamed file once. `None` when that cannot be told. Read-only.
pub fn uncommitted_files(path: &Path) -> Option<usize> {
    repository_at(path)?.uncommitted_files().ok()
}

/// The words for a count of [`uncommitted_files`].
pub fn uncommitted_text(count: usize) -> String {
    match count {
        0 => "clean".to_string(),
        1 => "1 file uncommitted".to_string(),
        n => format!("{n} files uncommitted"),
    }
}

/// A repository as Home lists it: once, however many of its worktrees were opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedRepository {
    pub name: String,
    /// Where it is: its main working tree, its Git directory when it is bare, or the folder
    /// that was opened while it has not been looked at.
    pub path: PathBuf,
    /// When one of its worktrees was last opened.
    pub opened_at: DateTime<Utc>,
    /// The entries of the list it stands for, the most recent first. Never empty: removing it
    /// from the list removes all of them.
    pub entries: Vec<PathBuf>,
    /// What was seen of it, once somebody looked.
    pub glance: Option<RepositoryGlance>,
}

/// The repositories of `list` in its order, each with what `glances` holds about it. Entries
/// that are worktrees of one repository become one, at the place of the most recent, also
/// those not looked at yet that a worktree of it names.
pub fn listed_repositories(
    list: &RecentRepositories,
    glances: &HashMap<PathBuf, RepositoryGlance>,
) -> Vec<ListedRepository> {
    // The repository each working tree belongs to, as far as somebody looked.
    let mut repository_of: HashMap<&Path, &Path> = HashMap::new();
    for glance in list.entries().iter().filter_map(|e| glances.get(&e.path)) {
        if let Some(common_dir) = common_dir_of(glance) {
            repository_of.extend(glance.worktrees().map(|(path, _)| (path, common_dir)));
        }
    }
    let mut listed: Vec<ListedRepository> = Vec::new();
    // Where each repository is in `listed`, by its common Git directory.
    let mut places: HashMap<&Path, usize> = HashMap::new();
    for entry in list.entries() {
        let glance = glances.get(&entry.path);
        let repository = match glance {
            Some(glance) => common_dir_of(glance),
            None => repository_of.get(entry.path.as_path()).copied(),
        };
        let at = match repository {
            Some(common_dir) => *places.entry(common_dir).or_insert(listed.len()),
            None => listed.len(),
        };
        if at == listed.len() {
            listed.push(ListedRepository {
                name: entry.name(),
                path: entry.path.clone(),
                opened_at: entry.opened_at,
                entries: Vec::new(),
                glance: None,
            });
        }
        let known = &mut listed[at];
        known.entries.push(entry.path.clone());
        // What is said of it comes from the most recent entry that was looked at.
        if known.glance.is_none() {
            known.glance = glance.cloned();
            if let Some(RepositoryGlance::Present {
                common_dir,
                worktrees,
            }) = glance
            {
                (known.name, known.path) = name_and_place(common_dir, worktrees, entry);
            }
        }
    }
    listed
}

fn common_dir_of(glance: &RepositoryGlance) -> Option<&Path> {
    match glance {
        RepositoryGlance::Present { common_dir, .. } => Some(common_dir),
        RepositoryGlance::Missing | RepositoryGlance::NotARepository => None,
    }
}

/// What a repository is called and where it is, whichever of its worktrees was opened.
fn name_and_place(
    common_dir: &Path,
    worktrees: &[WorktreeInfo],
    entry: &RecentRepository,
) -> (String, PathBuf) {
    let main = worktrees.iter().find(|w| w.is_main);
    match main {
        Some(WorktreeInfo {
            path: Some(path), ..
        }) => (repository_name(path), path.clone()),
        // A bare repository is called after its folder: `platform.git`, or `platform/.bare`.
        Some(_) => {
            let folder = repository_name(common_dir);
            let name = match folder.strip_suffix(".git").unwrap_or(&folder) {
                name if name.is_empty() || name.starts_with('.') => {
                    common_dir.parent().map(repository_name).unwrap_or(folder)
                }
                name => name.to_string(),
            };
            (name, common_dir.to_path_buf())
        }
        None => (entry.name(), entry.path.clone()),
    }
}

/// Asks one thing about each of several folders on a background thread, for a caller that
/// must not wait: the answers arrive one by one, in the order of the folders.
pub struct FolderRun<T> {
    answers: mpsc::Receiver<(PathBuf, T)>,
    notify: Arc<OnceLock<WorkerNotify>>,
}

/// Glances at several repositories ([`glance`]).
pub type GlanceRun = FolderRun<RepositoryGlance>;

/// Counts what waits uncommitted in several working trees ([`uncommitted_files`]).
pub type UncommittedRun = FolderRun<Option<usize>>;

impl GlanceRun {
    /// Starts glancing at the repositories of `paths`. For `notify` see [`FolderRun`].
    pub fn start(paths: Vec<PathBuf>, notify: Option<WorkerNotify>) -> Self {
        Self::ask("glintdiff-recent", paths, notify, glance)
    }
}

impl UncommittedRun {
    /// Starts counting in the working trees at `paths`.
    pub fn start(paths: Vec<PathBuf>, notify: Option<WorkerNotify>) -> Self {
        Self::ask("glintdiff-uncommitted", paths, notify, uncommitted_files)
    }
}

impl<T: Send + 'static> FolderRun<T> {
    /// `notify`, when given, is called on the thread after each answer, so a caller that
    /// sleeps until something happens can take it. Dropping the run stops the thread after the
    /// folder it is looking at.
    fn ask(
        thread_name: &str,
        paths: Vec<PathBuf>,
        notify: Option<WorkerNotify>,
        question: fn(&Path) -> T,
    ) -> Self {
        let (tx, answers) = mpsc::channel();
        let slot = Arc::new(OnceLock::new());
        if let Some(notify) = notify {
            let _ = slot.set(notify);
        }
        let thread_notify = Arc::clone(&slot);
        // Without a thread there are no answers, which a list shows as rows without details.
        let _ = thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                for path in paths {
                    let answer = question(&path);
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

    /// Has `notify` called on the thread after every answer from now on, and once now in case
    /// answers arrived before the caller had a waker.
    pub fn set_notify(&self, notify: WorkerNotify) {
        let _ = self.notify.set(notify.clone());
        notify();
    }

    /// The answers that have arrived since the last call.
    pub fn poll(&self) -> Vec<(PathBuf, T)> {
        self.answers.try_iter().collect()
    }

    /// Waits for every answer that is still to come: for a caller that shows the result and
    /// not the list filling in (a headless render, a test).
    pub fn wait(self) -> Vec<(PathBuf, T)> {
        self.answers.iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use chrono::TimeZone;

    use super::*;
    use crate::store::{AnchorKind, DiffSide, NewComment, ReviewGlance, ReviewStatus, ReviewStore};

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

    /// Only a path of Windows has a second form.
    #[cfg(windows)]
    #[test]
    fn an_entry_stored_as_a_resolved_path_is_read_as_one_writes_it_and_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        let entry = |path: &str| serde_json::json!({"path": path, "opened_at": at(1).to_rfc3339()});
        let list = serde_json::json!({
            "version": FILE_VERSION,
            "repositories": [
                entry(r"\\?\C:\work\repo"),
                entry(r"C:\work\other"),
                entry(r"C:\work\repo"),
            ],
        });
        std::fs::write(&file, list.to_string()).unwrap();
        assert_eq!(
            RecentRepositories::load(&file).paths(),
            [r"C:\work\repo", r"C:\work\other"].map(PathBuf::from)
        );
    }

    /// The branch of the worktree that was looked at, and the line about its review.
    fn current(glance: &RepositoryGlance) -> (String, Option<String>) {
        let (_, worktree) = glance.worktrees().find(|(_, w)| w.is_current).unwrap();
        let review = worktree.glance.as_ref().and_then(ReviewGlance::line);
        (worktree.head_label(), review)
    }

    /// Every file under `dir`, as paths relative to it, sorted.
    fn files_under(dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    out.push(crate::paths::shown_in_tree(
                        path.strip_prefix(root).unwrap(),
                    ));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_opened_through_a_link_and_by_its_own_path_is_one_entry() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        let folder = dir.path().join("example-app");
        std::fs::create_dir(&folder).unwrap();
        let link = dir.path().join("work");
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        RecentRepositories::record(&file, &link, at(1)).unwrap();
        let list = RecentRepositories::record(&file, &folder, at(2)).unwrap();
        assert_eq!(list.paths(), std::slice::from_ref(&link));
        assert_eq!(list.entries()[0].opened_at, at(2));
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

        let list = RecentRepositories::forget(&file, std::slice::from_ref(&platform)).unwrap();
        assert_eq!(list.paths(), std::slice::from_ref(&app));
        assert_eq!(RecentRepositories::load(&file).paths(), [app]);
        // One that is not listed changes nothing.
        let before = std::fs::read(&file).unwrap();
        RecentRepositories::forget(&file, std::slice::from_ref(&platform)).unwrap();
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
            current(&glance(&repo)),
            ("feature/proj-7-export".to_string(), None)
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
            current(&seen).1.as_deref(),
            Some("1 file marked reviewed · 1 open comment")
        );
        assert_eq!(seen.problem(), None);

        // The review of another branch is not this branch's.
        git(&repo, &["checkout", "main"]);
        assert_eq!(current(&glance(&repo)), ("main".to_string(), None));
    }

    #[test]
    fn a_glance_lists_the_worktrees_of_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::resolved(dir.path()).unwrap();
        let repo = repository(&root, "example-app", "main");
        let linked = root.join("export-worktree");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feature/export",
                linked.to_str().unwrap(),
            ],
        );
        let rows = |glance: &RepositoryGlance| -> Vec<(PathBuf, String, bool)> {
            glance
                .worktrees()
                .map(|(path, w)| (path.to_path_buf(), w.head_label(), w.is_current))
                .collect()
        };
        assert_eq!(
            rows(&glance(&repo)),
            [
                (repo.clone(), "main".to_string(), true),
                (linked.clone(), "feature/export".to_string(), false),
            ]
        );
        // Looked at from the other one it is the same repository.
        let from_linked = glance(&linked);
        assert_eq!(common_dir_of(&from_linked), common_dir_of(&glance(&repo)));
        assert_eq!(
            rows(&from_linked),
            [
                (repo, "main".to_string(), false),
                (linked, "feature/export".to_string(), true),
            ]
        );
    }

    #[test]
    fn a_repository_opened_in_several_worktrees_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::resolved(dir.path()).unwrap();
        let app = repository(&root, "example-app", "main");
        let linked = root.join("export-worktree");
        git(
            &app,
            &[
                "worktree",
                "add",
                "-b",
                "feature/export",
                linked.to_str().unwrap(),
            ],
        );
        let tools = repository(&root, "tools", "main");
        let gone = root.join("gone");
        let entry = |path: &Path, minute| RecentRepository {
            path: path.to_path_buf(),
            opened_at: at(minute),
        };
        let list = RecentRepositories::from_entries([
            entry(&linked, 9),
            entry(&gone, 8),
            entry(&tools, 7),
            entry(&app, 6),
        ]);

        // Before anybody looked every entry is a repository of its own.
        let names = |listed: &[ListedRepository]| -> Vec<String> {
            listed.iter().map(|r| r.name.clone()).collect()
        };
        let unseen = listed_repositories(&list, &HashMap::new());
        assert_eq!(
            names(&unseen),
            ["export-worktree", "gone", "tools", "example-app"]
        );
        assert!(unseen.iter().all(|r| r.glance.is_none()));

        let glances: HashMap<_, _> = GlanceRun::start(list.paths(), None)
            .wait()
            .into_iter()
            .collect();
        let listed = listed_repositories(&list, &glances);
        assert_eq!(names(&listed), ["example-app", "gone", "tools"]);
        // The most recent of its entries gives its place, its time and its current worktree.
        assert_eq!(listed[0].path, app);
        assert_eq!(listed[0].opened_at, at(9));
        assert_eq!(listed[0].entries, [linked.clone(), app.clone()]);
        let current = listed[0].glance.as_ref().unwrap();
        assert_eq!(
            current.worktrees().find(|(_, w)| w.is_current).unwrap().0,
            linked
        );
        assert_eq!(listed[1].glance, Some(RepositoryGlance::Missing));

        // Removing it from the list forgets all of its entries, or it would come back.
        let file = root.join("recent.json");
        for (minute, path) in [(1, &app), (2, &tools), (3, &linked)] {
            RecentRepositories::record(&file, path, at(minute)).unwrap();
        }
        let left = RecentRepositories::forget(&file, &listed[0].entries).unwrap();
        assert_eq!(left.paths(), [tools]);
    }

    #[test]
    fn an_entry_not_looked_at_yet_joins_the_repository_that_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::resolved(dir.path()).unwrap();
        let repo = repository(&root, "example-app", "main");
        let linked = root.join("export-worktree");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feature/export",
                linked.to_str().unwrap(),
            ],
        );
        let other = repository(&root, "platform", "main");
        for order in [[&linked, &other, &repo], [&repo, &other, &linked]] {
            let list = RecentRepositories::from_entries(order.map(|path| RecentRepository {
                path: path.clone(),
                opened_at: at(1),
            }));
            for seen in [&linked, &repo] {
                let glances = HashMap::from([(seen.clone(), glance(seen))]);
                let listed = listed_repositories(&list, &glances);
                assert_eq!(listed.len(), 2);
                assert_eq!(listed[0].name, "example-app");
                assert_eq!(listed[0].path, repo);
                assert_eq!(listed[0].entries, [order[0].clone(), order[2].clone()]);
                assert_eq!(listed[0].glance.as_ref(), glances.get(seen));
                assert_eq!(listed[1].path, other);
            }
            assert_eq!(listed_repositories(&list, &HashMap::new()).len(), 3);
        }
    }

    #[test]
    fn a_bare_repository_is_called_after_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::resolved(dir.path()).unwrap();
        let source = repository(&root, "source", "main");
        for (bare, name) in [("platform.git", "platform"), ("shop/.bare", "shop")] {
            let bare = root.join(bare);
            std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
            git(
                &root,
                &[
                    "clone",
                    "--bare",
                    source.to_str().unwrap(),
                    bare.to_str().unwrap(),
                ],
            );
            let tree = root.join(format!("{name}-main"));
            git(&bare, &["worktree", "add", tree.to_str().unwrap(), "main"]);
            let list = RecentRepositories::from_entries([RecentRepository {
                path: tree.clone(),
                opened_at: at(1),
            }]);
            let glances = HashMap::from([(tree.clone(), glance(&tree))]);
            let listed = listed_repositories(&list, &glances);
            assert_eq!(listed[0].name, name);
            assert_eq!(listed[0].path, bare);
            // The bare repository has no working tree to open.
            let glance = listed[0].glance.as_ref().unwrap();
            let trees: Vec<_> = glance.worktrees().map(|(path, _)| path).collect();
            assert_eq!(trees, [tree.as_path()]);
        }
    }

    #[test]
    fn what_waits_uncommitted_is_counted_per_working_tree_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::resolved(dir.path()).unwrap();
        let repo = repository(&root, "example-app", "main");
        std::fs::write(repo.join("moved.md"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "more"]);
        let linked = root.join("export-worktree");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feature/export",
                linked.to_str().unwrap(),
            ],
        );
        assert_eq!(uncommitted_files(&repo), Some(0));

        // A changed file, one that is staged, an untracked one, a rename; not the ignored one.
        std::fs::write(repo.join("README.md"), "# Example\n\nMore\n").unwrap();
        std::fs::write(repo.join("staged.md"), "staged\n").unwrap();
        git(&repo, &["add", "staged.md"]);
        git(&repo, &["mv", "moved.md", "renamed.md"]);
        std::fs::write(repo.join("new.md"), "new\n").unwrap();
        std::fs::create_dir(repo.join("target")).unwrap();
        std::fs::write(repo.join("target/out"), "built\n").unwrap();

        let state = |root: &Path| {
            files_under(root)
                .into_iter()
                .map(|file| {
                    let bytes = std::fs::read(root.join(&file)).unwrap();
                    (file, bytes)
                })
                .collect::<Vec<_>>()
        };
        let before = state(&root);
        let gone = root.join("gone");
        let answers =
            UncommittedRun::start(vec![repo.clone(), linked.clone(), gone.clone()], None).wait();
        assert_eq!(answers, [(repo, Some(4)), (linked, Some(0)), (gone, None)]);
        assert_eq!(state(&root), before);

        assert_eq!(uncommitted_text(0), "clean");
        assert_eq!(uncommitted_text(1), "1 file uncommitted");
        assert_eq!(uncommitted_text(4), "4 files uncommitted");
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
            current(&glance(&reviewed)).1.as_deref(),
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
        assert_eq!(glance(&gone).worktrees().count(), 0);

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
