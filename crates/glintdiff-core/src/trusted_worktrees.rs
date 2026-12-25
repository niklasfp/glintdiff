//! Frontend-neutral Settings list of the worktrees trusted for Code Mode, shared by
//! `glintdiff-tui` and `glintdiff-gui`.
//!
//! The list is what [`crate::code_mode_trust`] keeps in the state directory, not a setting in
//! `config.toml`. It is therefore outside the Settings draft: it is read when Settings opens
//! ([`TrustedWorktrees::open`]), "Stop trusting" writes at once
//! ([`TrustedWorktrees::stop_trusting`]), and Save, Cancel and the reset actions leave it
//! alone. Reading and writing run on a thread of their own, never on a UI thread, and each
//! frontend applies the [`TrustAnswer`] when it is there.
//!
//! A worktree is only ever trusted by the question Code Mode asks in it, never from here.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use crate::code_mode_trust::{CodeModeTrust, listed_key};
use crate::config_paths::ConfigPaths;

/// Heading of the list.
pub const TITLE: &str = "Trusted worktrees";
/// What being on the list means, and that a change is stored at once.
pub const ABOUT: &str = "Code Mode may start in these worktrees. A change here applies at once: \
                         Save, Cancel and the reset actions do not touch this list.";
/// What being on the list means, for a frontend whose settings all apply at once.
pub const MEANING: &str = "Code Mode may start in these worktrees.";
/// Label of the action on a row.
pub const STOP_LABEL: &str = "Stop trusting";
/// Shown in place of the rows when no worktree is trusted.
pub const EMPTY: &str = "No worktree is trusted.";
/// Shown in place of the rows until the list has been read.
pub const LOADING: &str = "Reading the trusted worktrees…";
/// The mark of a worktree whose folder is not on disk any more.
pub const MISSING_LABEL: &str = "missing";
/// Words a settings search finds the list by, next to what its rows say.
pub const SEARCH_TERMS: &str =
    "trusted worktrees stop trusting trust revoke code mode agent folder path missing";
/// What cancelling Settings says when a worktree was taken off the list while it was open.
pub const CANCEL_NOTE: &str = "Worktrees no longer trusted stay that way.";
/// What a revert or reset action says on a row of the list.
pub const RESET_NOTE: &str =
    "Trusted worktrees are not part of the settings: a change here is stored at once.";

/// One trusted worktree as a row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedRow {
    /// The path as the trust file has it.
    pub path: PathBuf,
    /// The path as shown, with `~` for the home folder.
    pub label: String,
    /// The folder is not on disk any more.
    pub missing: bool,
    /// It is the worktree that is open.
    pub open: bool,
}

/// What a read, or a "Stop trusting", came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustAnswer {
    /// The worktree that is no longer trusted. `None` for a read and for a write that failed.
    pub stopped: Option<TrustedRow>,
    /// Whether the change could not be written. [`TrustedList::notice`] says why.
    pub failed: bool,
}

/// What the thread sends back: the list as it is on disk, or why it could not be written.
type Outcome = std::result::Result<Vec<TrustedRow>, String>;

#[derive(Debug)]
struct Job {
    stopping: Option<TrustedRow>,
    answer: Receiver<Outcome>,
}

/// The list as a Settings panel draws it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedList {
    rows: Vec<TrustedRow>,
    loaded: bool,
    changed: bool,
    stopping: bool,
    notice: Option<Notice>,
}

/// What the last "Stop trusting" came to, as the reviewer is told under the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub is_error: bool,
}

impl TrustedList {
    /// The rows, the most recently trusted first.
    pub fn rows(&self) -> &[TrustedRow] {
        &self.rows
    }

    /// The line shown in place of the rows: still reading, or none trusted.
    pub fn placeholder(&self) -> Option<&'static str> {
        if !self.rows.is_empty() {
            None
        } else if self.loaded {
            Some(EMPTY)
        } else {
            Some(LOADING)
        }
    }

    /// A list for the headless scenes of both apps: one worktree open, one missing.
    #[doc(hidden)]
    pub fn sample() -> Self {
        let row = |label: &str, missing, open| TrustedRow {
            path: PathBuf::from(label),
            label: label.to_string(),
            missing,
            open,
        };
        Self {
            rows: vec![
                row("~/source/demo", false, true),
                row("~/source/demo-worktrees/feat-retry-budget", false, false),
                row("~/source/demo-worktrees/fix-timeouts", true, false),
            ],
            loaded: true,
            ..Self::default()
        }
    }

    /// The list with nothing on it, for the headless scenes.
    #[doc(hidden)]
    pub fn none() -> Self {
        Self {
            loaded: true,
            ..Self::default()
        }
    }

    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// Whether a worktree was taken off the list since Settings opened.
    pub fn changed(&self) -> bool {
        self.changed
    }

    /// Whether a "Stop trusting" is being written.
    pub fn is_stopping(&self) -> bool {
        self.stopping
    }
}

/// The list and the thread that reads or changes it: one per frontend.
#[derive(Debug, Default)]
pub struct TrustedWorktrees {
    list: TrustedList,
    job: Option<Job>,
}

impl TrustedWorktrees {
    pub fn list(&self) -> &TrustedList {
        &self.list
    }

    /// Shows `list` in a headless scene, with nothing read.
    #[doc(hidden)]
    pub fn set_for_scene(&mut self, list: TrustedList) {
        self.list = list;
        self.job = None;
    }

    /// Settings opens: what was said the last time is gone, and the list is read again.
    pub fn open(
        &mut self,
        paths: &ConfigPaths,
        workdir: Option<&Path>,
        notify: impl FnOnce() + Send + 'static,
    ) {
        self.list.notice = None;
        self.list.changed = false;
        self.refresh(paths, workdir, notify);
    }

    /// Reads the list again: another running GlintDiff may have changed it. `workdir` is the
    /// working tree of the review on screen. `notify` runs on the thread once the answer is
    /// there.
    pub fn refresh(
        &mut self,
        paths: &ConfigPaths,
        workdir: Option<&Path>,
        notify: impl FnOnce() + Send + 'static,
    ) {
        // A write on its way ends with the list as it is then.
        if !self.list.stopping {
            self.start(paths, workdir, None, notify);
        }
    }

    /// Takes the worktree listed as `path` off the list, on disk, at once. The row stays until
    /// that is written. `false` when there is no such row or another one is being written; the
    /// caller then does nothing else either.
    ///
    /// When the row is the open worktree ([`TrustedRow::open`]) the caller leaves Code Mode
    /// first, so the agent is stopped before anything is written.
    pub fn stop_trusting(
        &mut self,
        paths: &ConfigPaths,
        workdir: Option<&Path>,
        path: &Path,
        notify: impl FnOnce() + Send + 'static,
    ) -> bool {
        if self.list.stopping {
            return false;
        }
        let Some(row) = self.list.rows.iter().find(|row| row.path == path).cloned() else {
            return false;
        };
        self.list.notice = None;
        self.list.stopping = true;
        self.start(paths, workdir, Some(row), notify);
        true
    }

    fn start(
        &mut self,
        paths: &ConfigPaths,
        workdir: Option<&Path>,
        stopping: Option<TrustedRow>,
        notify: impl FnOnce() + Send + 'static,
    ) {
        let (send, answer) = channel();
        let paths = paths.clone();
        let workdir = workdir.map(Path::to_path_buf);
        let path = stopping.as_ref().map(|row| row.path.clone());
        // A thread that cannot be started drops `send`, which `poll` takes for a failure.
        let _ = std::thread::Builder::new()
            .name("glintdiff-trusted-worktrees".to_string())
            .spawn(move || {
                let _ = send.send(run(&paths, workdir.as_deref(), path.as_deref()));
                notify();
            });
        self.job = Some(Job { stopping, answer });
    }

    /// Applies the answer once it is there.
    pub fn poll(&mut self) -> Option<TrustAnswer> {
        let outcome = match self.job.as_ref()?.answer.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(NO_THREAD.to_string()),
        };
        self.apply(outcome)
    }

    /// Waits for the answer: for headless renders, scenes and tests, never a window.
    pub fn wait(&mut self) -> Option<TrustAnswer> {
        let outcome = self
            .job
            .as_ref()?
            .answer
            .recv()
            .unwrap_or_else(|_| Err(NO_THREAD.to_string()));
        self.apply(outcome)
    }

    fn apply(&mut self, outcome: Outcome) -> Option<TrustAnswer> {
        let job = self.job.take()?;
        let list = &mut self.list;
        list.loaded = true;
        list.stopping = false;
        match (outcome, job.stopping) {
            (Ok(rows), stopped) => {
                list.rows = rows;
                if let Some(row) = &stopped {
                    list.changed = true;
                    list.notice = Some(Notice {
                        text: format!("{} is no longer trusted for Code Mode.", row.label),
                        is_error: false,
                    });
                }
                Some(TrustAnswer {
                    stopped,
                    failed: false,
                })
            }
            // A list that cannot be read is an empty one, not an error.
            (Err(_), None) => Some(TrustAnswer {
                stopped: None,
                failed: false,
            }),
            (Err(error), Some(row)) => {
                list.notice = Some(Notice {
                    text: format!("{} is still trusted: {error}", row.label),
                    is_error: true,
                });
                Some(TrustAnswer {
                    stopped: None,
                    failed: true,
                })
            }
        }
    }
}

const NO_THREAD: &str = "the change could not be started";

/// On the thread: takes `stop` off the list if there is one, then reads the rows.
fn run(paths: &ConfigPaths, workdir: Option<&Path>, stop: Option<&Path>) -> Outcome {
    let Some(file) = paths.code_mode_trust_file() else {
        return Ok(Vec::new());
    };
    let list = match stop {
        Some(path) => CodeModeTrust::revoke_listed(file, path).map_err(|e| e.to_string())?,
        None => CodeModeTrust::load(file),
    };
    let open = workdir.map(listed_key);
    Ok(list
        .worktrees()
        .iter()
        .map(|worktree| TrustedRow {
            label: paths.display(&worktree.path),
            missing: !worktree.path.is_dir(),
            open: open.as_deref() == Some(worktree.path.as_path()),
            path: worktree.path.clone(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_paths::{PathEnv, Platform};
    use chrono::Utc;

    struct Scratch {
        dir: tempfile::TempDir,
        paths: ConfigPaths,
    }

    impl Scratch {
        /// A home folder of the test's own, never the real one.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = crate::paths::resolved(dir.path()).unwrap().join("home");
            let paths = ConfigPaths::from_env(&PathEnv {
                platform: Platform::Unix,
                home: Some(home),
                ..PathEnv::default()
            });
            Self { dir, paths }
        }

        fn file(&self) -> &Path {
            let file = self.paths.code_mode_trust_file().unwrap();
            assert!(file.starts_with(crate::paths::resolved(self.dir.path()).unwrap()));
            file
        }

        fn trusted(&self, name: &str) -> PathBuf {
            let dir = self.paths.home().unwrap().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            CodeModeTrust::trust(self.file(), &dir, Utc::now()).unwrap();
            dir
        }

        fn opened(&self, workdir: Option<&Path>) -> TrustedWorktrees {
            let mut list = TrustedWorktrees::default();
            list.open(&self.paths, workdir, || {});
            assert_eq!(list.list().placeholder(), Some(LOADING));
            list.wait().unwrap();
            list
        }
    }

    #[test]
    fn rows_show_the_home_folder_short_and_mark_what_is_missing_or_open() {
        let scratch = Scratch::new();
        let gone = scratch.trusted("work/gone");
        let repo = scratch.trusted("work/repo");
        std::fs::remove_dir(&gone).unwrap();
        let list = scratch.opened(Some(&repo));
        let rows: Vec<_> = list
            .list()
            .rows()
            .iter()
            .map(|r| (r.label.clone(), r.missing, r.open))
            .collect();
        // The scratch paths are those of Unix, also where the system writes what follows `~/`
        // in another way.
        let shown = |name: &str| format!("~/{}", Path::new("work").join(name).display());
        assert_eq!(
            rows,
            [(shown("repo"), false, true), (shown("gone"), true, false)]
        );
        assert_eq!(list.list().placeholder(), None);
        assert_eq!(list.list().notice(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_worktree_opened_through_a_link_is_known_also_when_its_folder_is_gone() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new();
        let root = scratch.dir.path().canonicalize().unwrap();
        let file = scratch.paths.code_mode_trust_file().unwrap();
        // The folder itself behind a link, behind a link to that link and one that is written
        // relative, and a folder above it behind one.
        std::fs::create_dir_all(root.join("disk/trees/wt")).unwrap();
        symlink(root.join("disk/trees/wt"), root.join("link")).unwrap();
        symlink("link", root.join("again")).unwrap();
        std::fs::create_dir(root.join("links")).unwrap();
        symlink("../disk/trees/wt", root.join("links/relative")).unwrap();
        symlink(root.join("disk/trees"), root.join("trees")).unwrap();
        let opened = ["link", "again", "links/relative", "trees/wt"].map(|name| root.join(name));
        CodeModeTrust::trust(file, &opened[0], Utc::now()).unwrap();

        for gone in ["", "disk/trees/wt", "disk/trees", "disk"] {
            if !gone.is_empty() {
                std::fs::remove_dir_all(root.join(gone)).unwrap();
            }
            for workdir in &opened {
                let rows = run(&scratch.paths, Some(workdir), None).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].missing, !gone.is_empty());
                assert!(rows[0].open, "{} without {gone:?}", workdir.display());
            }
        }

        // Links that lead in a circle lead nowhere, and end.
        symlink(root.join("b"), root.join("a")).unwrap();
        symlink(root.join("a"), root.join("b")).unwrap();
        let rows = run(&scratch.paths, Some(&root.join("a")), None).unwrap();
        assert!(!rows[0].open);
    }

    #[test]
    fn the_open_worktree_is_known_also_when_its_folder_is_gone() {
        let scratch = Scratch::new();
        let repo = scratch.trusted("work/repo");
        scratch.trusted("work/other");
        std::fs::remove_dir(&repo).unwrap();
        let open = |workdir: &Path| {
            let list = scratch.opened(Some(workdir));
            let open: Vec<_> = list.list().rows().iter().filter(|r| r.open).collect();
            assert_eq!(open.len(), 1);
            assert!(open[0].missing);
            assert_eq!(open[0].path, repo);
        };
        open(&repo);
        // The path the app has it under leads through a link; the list has the real one.
        #[cfg(unix)]
        {
            let link = scratch.paths.home().unwrap().join("link");
            std::os::unix::fs::symlink(repo.parent().unwrap(), &link).unwrap();
            open(&link.join("repo"));
        }
    }

    #[test]
    fn stop_trusting_is_written_at_once_also_for_a_missing_worktree() {
        let scratch = Scratch::new();
        let gone = scratch.trusted("gone");
        let repo = scratch.trusted("repo");
        std::fs::remove_dir(&gone).unwrap();
        let mut list = scratch.opened(None);

        assert!(list.stop_trusting(&scratch.paths, None, &repo, || {}));
        // The row stays until it is written, and one change is written at a time.
        assert!(list.list().is_stopping());
        assert_eq!(list.list().rows().len(), 2);
        assert!(!list.stop_trusting(&scratch.paths, None, &gone, || {}));
        let answer = list.wait().unwrap();
        assert_eq!(answer.stopped.unwrap().path, repo);
        assert!(!answer.failed);
        assert!(list.list().changed());
        assert_eq!(
            list.list().notice().unwrap().text,
            "~/repo is no longer trusted for Code Mode."
        );
        assert!(!CodeModeTrust::is_trusted_in(Some(scratch.file()), &repo));

        assert!(list.stop_trusting(&scratch.paths, None, &gone, || {}));
        list.wait().unwrap();
        assert_eq!(list.list().placeholder(), Some(EMPTY));
        assert!(
            CodeModeTrust::load(scratch.file()).worktrees().is_empty(),
            "nothing is left in the file"
        );
        // A path that is not listed is nothing to change.
        assert!(!list.stop_trusting(&scratch.paths, None, &repo, || {}));
    }

    #[test]
    fn a_missing_or_damaged_file_is_an_empty_list_and_no_error() {
        let scratch = Scratch::new();
        for text in [None, Some("not json"), Some(r#"{"version":9}"#)] {
            if let Some(text) = text {
                std::fs::create_dir_all(scratch.file().parent().unwrap()).unwrap();
                std::fs::write(scratch.file(), text).unwrap();
            }
            let list = scratch.opened(None);
            assert_eq!(list.list().placeholder(), Some(EMPTY), "{text:?}");
            assert_eq!(list.list().notice(), None);
        }
        let none = ConfigPaths::for_file("/nowhere/config.toml");
        let mut list = TrustedWorktrees::default();
        list.open(&none, None, || {});
        list.wait().unwrap();
        assert_eq!(list.list().placeholder(), Some(EMPTY));
    }

    #[cfg(unix)]
    #[test]
    fn a_write_that_fails_says_so_and_leaves_the_list_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new();
        let repo = scratch.trusted("repo");
        let mut list = scratch.opened(Some(&repo));
        let before = list.list().rows().to_vec();
        let dir = scratch.file().parent().unwrap().to_path_buf();
        let mode = |mode| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o500);
        // A user who may write anywhere cannot be refused.
        if std::fs::write(dir.join("probe"), "").is_ok() {
            mode(0o700);
            return;
        }
        assert!(list.stop_trusting(&scratch.paths, Some(&repo), &repo, || {}));
        let answer = list.wait().unwrap();
        mode(0o700);
        assert!(answer.failed);
        assert_eq!(answer.stopped, None);
        assert_eq!(list.list().rows(), before);
        assert!(!list.list().changed());
        let notice = list.list().notice().unwrap();
        assert!(notice.is_error);
        assert!(
            notice.text.starts_with("~/repo is still trusted: "),
            "{}",
            notice.text
        );
        assert!(CodeModeTrust::is_trusted_in(Some(scratch.file()), &repo));
        // Opening Settings again starts without the message.
        list.open(&scratch.paths, Some(&repo), || {});
        list.wait().unwrap();
        assert_eq!(list.list().notice(), None);
    }
}
