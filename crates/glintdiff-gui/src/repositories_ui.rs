//! **Repositories** on Home: the ones opened before, each with its worktrees and what is not
//! committed in them, and the card that says what the Review Queue does while it is off.
//!
//! The list, what is said about a repository and its worktrees, and the count of uncommitted
//! files are `glintdiff_core::recent`; this module holds the window's list, its rows and its
//! cursor, and lays them out with Rune.
//!
//! - **Nothing is invented.** A worktree shows the branch it is on, a line from the review
//!   database when there is a review of it, and what is not committed once that was counted. A
//!   folder that is gone says so.
//! - **Nothing is read on the UI thread and nothing is fetched.** The repositories are looked at
//!   on a thread of their own ([`GlanceRun`]), then the working trees are counted on another
//!   ([`UncommittedRun`]), only while Repositories shows. Both are read-only and create nothing
//!   in a repository. The list's file is read and written by [`ListKeeper`]'s thread, except
//!   once at the start, before there is a window.
//! - **The list is the window's.** A headless render and a test never read or write the list
//!   of whoever runs them: a state keeps one only after [`AppState::with_recent_repositories`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use chrono::{DateTime, Utc};
use glintdiff_core::provider_setup::ProviderKind;
use glintdiff_core::recent::{
    FolderRun, GlanceRun, ListedRepository, RecentRepositories, RecentRepository, RepositoryGlance,
    UncommittedRun, listed_repositories, repository_name, uncommitted_text,
};
use glintdiff_core::refs::WorktreeInfo;
use glintdiff_core::store::ReviewGlance;
use glintdiff_core::worker::WorkerNotify;
use rune::{Cursor, El, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::focus_ui::Move;
use crate::home_ui::{HomePlace, place_header};
use crate::review_queue_ui::queue_button;
use crate::theme::GuiTheme;

/// Rune key of the pane.
pub const REPOSITORIES_KEY: &str = "repositories";
/// Rune key of its scrolling rows.
pub const REPOSITORIES_ROWS_KEY: &str = "repositories-rows";
/// Rune key of the button that opens the folder of a repository.
pub const OPEN_FOLDER_KEY: &str = "repositories-open-folder";
/// Rune key of the button that empties the list.
pub const CLEAR_LIST_KEY: &str = "repositories-clear";
/// Rune key of what the pane says while it lists nothing.
pub const REPOSITORIES_EMPTY_KEY: &str = "repositories-empty";
/// Rune key of the card that is there while the Review Queue is off.
pub const QUEUE_OFF_KEY: &str = "queue-off";
/// Rune key of its button that turns the queue on.
pub const QUEUE_TURN_ON_KEY: &str = "queue-turn-on";

/// The command that starts the app on a repository.
pub const OPEN_REPOSITORY_COMMAND: &str = "glintdiff-gui --repo <path>";

/// Rune key of the heading of the repository listed at `path`.
pub fn repository_key(path: &Path) -> String {
    format!("repository-{}", path.display())
}

/// Rune key of the button that takes that repository out of the list.
pub fn repository_remove_key(path: &Path) -> String {
    format!("repository-remove-{}", path.display())
}

/// Rune key of the row of the worktree whose working tree is `path`.
pub fn worktree_key(path: &Path) -> String {
    format!("repository-worktree-{}", path.display())
}

/// Rune key of what that row says about uncommitted files.
pub fn uncommitted_key(path: &Path) -> String {
    format!("repository-uncommitted-{}", path.display())
}

// ----- The list's file -----------------------------------------------------------------------

/// What is to happen to the file the list is kept in.
enum ListOp {
    Load,
    /// Puts a working tree first, as opened at a time.
    Record(PathBuf, DateTime<Utc>),
    /// Takes the entries of the repository called `name` out.
    Forget {
        entries: Vec<PathBuf>,
        name: String,
    },
    Clear,
}

/// The list as it is after an operation, or the sentence that says what went wrong, with what
/// there is to say when it went well.
struct ListAnswer {
    /// The answer belongs to this life of the list ([`RepositoriesUi::generation`]).
    generation: u64,
    result: Result<RecentRepositories, String>,
    says: Option<String>,
}

impl ListOp {
    /// Does it, on `file`.
    fn run(self, file: &Path, generation: u64) -> ListAnswer {
        let written = |result: glintdiff_core::error::Result<RecentRepositories>| {
            result.map_err(|e| format!("The list of recent repositories could not be written: {e}"))
        };
        let (result, says) = match self {
            Self::Load => (Ok(RecentRepositories::load(file)), None),
            Self::Record(path, now) => {
                (written(RecentRepositories::record(file, &path, now)), None)
            }
            Self::Forget { entries, name } => (
                written(RecentRepositories::forget(file, &entries)),
                Some(format!("Removed {name} from the list.")),
            ),
            Self::Clear => (
                RecentRepositories::clear(file)
                    .map(|()| RecentRepositories::default())
                    .map_err(|e| {
                        format!("The list of recent repositories could not be cleared: {e}")
                    }),
                Some("Cleared the list of repositories.".to_string()),
            ),
        };
        ListAnswer {
            generation,
            result,
            says,
        }
    }
}

/// The thread that reads and writes the list's file, one operation after the other, so what is
/// asked for last is what the file says.
struct ListKeeper {
    ops: mpsc::Sender<(ListOp, PathBuf, u64)>,
    answers: mpsc::Receiver<ListAnswer>,
    waker: Arc<Mutex<Option<WorkerNotify>>>,
    /// How many operations have not been answered.
    pending: usize,
}

impl ListKeeper {
    fn start(waker: Option<WorkerNotify>) -> std::io::Result<Self> {
        let (ops, asked) = mpsc::channel::<(ListOp, PathBuf, u64)>();
        let (answer, answers) = mpsc::channel();
        let waker = Arc::new(Mutex::new(waker));
        let thread_waker = Arc::clone(&waker);
        std::thread::Builder::new()
            .name("glintdiff-recent-io".to_string())
            .spawn(move || {
                while let Ok((op, file, generation)) = asked.recv() {
                    if answer.send(op.run(&file, generation)).is_err() {
                        break;
                    }
                    if let Ok(waker) = thread_waker.lock()
                        && let Some(wake) = waker.as_ref()
                    {
                        wake();
                    }
                }
            })?;
        Ok(Self {
            ops,
            answers,
            waker,
            pending: 0,
        })
    }
}

// ----- State ---------------------------------------------------------------------------------

/// A row of the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListRow {
    /// The heading of a repository, by its place among the listed ones.
    Repository(usize),
    /// A worktree of it, by its place among the ones that have a folder.
    Worktree(usize, usize),
}

/// A run that looks at folders, and how many it has not answered for.
struct Looking<T> {
    run: FolderRun<T>,
    left: usize,
}

impl<T: Send + 'static> Looking<T> {
    /// The answers that have arrived since the last call.
    fn poll(&mut self) -> Vec<(PathBuf, T)> {
        let answers = self.run.poll();
        self.left = self.left.saturating_sub(answers.len());
        answers
    }
}

/// The repositories opened before. They outlive the review on screen: the File menu, the
/// command palette and the switcher read the list too.
#[derive(Default)]
pub struct RepositoriesUi {
    /// This window keeps a list (see the module documentation).
    live: bool,
    /// The list as last read from its file. Empty while it is turned off.
    list: RecentRepositories,
    keeper: Option<ListKeeper>,
    /// Another number once the list was turned off: what was asked before is not applied.
    generation: u64,
    /// What was seen of the listed repositories, by the folder in the list.
    glances: HashMap<PathBuf, RepositoryGlance>,
    glancing: Option<Looking<RepositoryGlance>>,
    /// How many files are uncommitted, by working tree; `None` where it cannot be told. What
    /// was counted before stays until it is counted again.
    counts: HashMap<PathBuf, Option<usize>>,
    counting: Option<Looking<Option<usize>>>,
    /// The working trees were counted, or are being counted, since they were last looked at.
    counted: bool,
    /// The repositories as they are listed, and the rows they make: worked out when the list
    /// or a glance changes, never in a frame.
    listed: Vec<ListedRepository>,
    rows: Vec<ListRow>,
    /// Counts the changes of what the rows show.
    revision: u64,
    /// The rows the cursor can rest on, as their places among `rows`: the worktrees, and the
    /// heading of a repository that shows none.
    stops: Vec<usize>,
    /// The one it is on, as its place among them.
    cursor: usize,
}

impl RepositoriesUi {
    /// The repositories as they are listed, the most recent first.
    pub fn listed(&self) -> &[ListedRepository] {
        &self.listed
    }

    /// What is uncommitted in the working tree at `path`: `None` until it was counted,
    /// `Some(None)` when it cannot be told.
    pub fn uncommitted(&self, path: &Path) -> Option<Option<usize>> {
        self.counts.get(path).copied()
    }

    /// Whether folders are being looked at or counted.
    pub fn is_looking(&self) -> bool {
        self.glancing.is_some() || self.counting.is_some()
    }

    fn worktree(&self, repository: usize, at: usize) -> Option<(&Path, &WorktreeInfo)> {
        let glance = self.listed.get(repository)?.glance.as_ref()?;
        glance.worktrees().nth(at)
    }

    /// The folder the row at `index` opens.
    fn folder_of(&self, index: usize) -> Option<&Path> {
        match *self.rows.get(index)? {
            ListRow::Repository(at) => self.listed.get(at)?.entries.first().map(PathBuf::as_path),
            ListRow::Worktree(at, worktree) => self.worktree(at, worktree).map(|(path, _)| path),
        }
    }

    /// The row the cursor is on.
    fn cursor_row(&self) -> Option<usize> {
        self.stops.get(self.cursor).copied()
    }

    /// The folder the cursor is on.
    pub fn cursor_folder(&self) -> Option<&Path> {
        self.folder_of(self.cursor_row()?)
    }

    /// The list or a glance changed: the rows are worked out again. The cursor stays on its
    /// folder, or on the worktree of it that is there now.
    fn list_changed(&mut self) {
        let before = self.cursor_folder().map(Path::to_path_buf);
        self.listed = listed_repositories(&self.list, &self.glances);
        self.rows.clear();
        self.stops.clear();
        for (at, repository) in self.listed.iter().enumerate() {
            self.rows.push(ListRow::Repository(at));
            let worktrees = repository
                .glance
                .as_ref()
                .map_or(0, |glance| glance.worktrees().count());
            if worktrees == 0 {
                self.stops.push(self.rows.len() - 1);
            }
            for worktree in 0..worktrees {
                self.stops.push(self.rows.len());
                self.rows.push(ListRow::Worktree(at, worktree));
            }
        }
        self.revision += 1;
        let last = self.stops.len().saturating_sub(1);
        self.cursor = before
            .and_then(|folder| self.stop_of(&folder))
            .unwrap_or_else(|| self.cursor.min(last));
    }

    /// Where the cursor rests for `folder`: its own row, else the worktree a repository of the
    /// list was opened at.
    fn stop_of(&self, folder: &Path) -> Option<usize> {
        let own = |row: &usize| self.folder_of(*row) == Some(folder);
        if let Some(at) = self.stops.iter().position(own) {
            return Some(at);
        }
        let of_entry = |row: &usize| match self.rows[*row] {
            ListRow::Repository(_) => false,
            ListRow::Worktree(at, worktree) => {
                self.listed[at].entries.iter().any(|e| e == folder)
                    && self
                        .worktree(at, worktree)
                        .is_some_and(|(_, info)| info.is_current)
            }
        };
        self.stops.iter().position(of_entry)
    }

    /// The working trees to count: every one that is on disk, once.
    fn folders_to_count(&self) -> Vec<PathBuf> {
        let mut folders: Vec<PathBuf> = Vec::new();
        for glance in self.listed.iter().filter_map(|r| r.glance.as_ref()) {
            for (path, worktree) in glance.worktrees() {
                if !is_gone(worktree) && !folders.iter().any(|known| known == path) {
                    folders.push(path.to_path_buf());
                }
            }
        }
        folders
    }
}

impl AppState {
    // ----- The list -----------------------------------------------------------------------

    /// For a start that opens a window: from now on the repositories this window opens are
    /// remembered and offered again, unless that is turned off in Settings. The repository
    /// the start opened is the first of them.
    ///
    /// When the setting is off (including when changed in the TUI or `config.toml`), any
    /// existing `recent.json` is deleted so paths are not left behind.
    pub fn with_recent_repositories(mut self) -> Self {
        self.repositories.live = true;
        // Read here, before the window opens, as the settings are.
        if let Some(file) = self.config_paths.recent_file() {
            if self.app_config.ui.remember_recent_repositories {
                let list = RecentRepositories::load(file);
                self.set_recents(list);
            } else {
                let _ = RecentRepositories::clear(file);
            }
        }
        self.remember_open_repository();
        if self.shows_home() {
            self.look_at_repositories();
        }
        self
    }

    /// The file the list is kept in, when this window keeps one and it is not turned off.
    fn recent_file(&self) -> Option<&Path> {
        if !self.repositories.live || !self.app_config.ui.remember_recent_repositories {
            return None;
        }
        self.config_paths.recent_file()
    }

    /// Owned copy of [`Self::recent_file`] for background threads.
    pub(crate) fn recent_file_path(&self) -> Option<PathBuf> {
        self.recent_file().map(Path::to_path_buf)
    }

    /// Has the list's file read or written: on the list's own thread, or here and now in a
    /// state that waits for its answers (a headless render, a test).
    fn ask_list(&mut self, op: ListOp) {
        let Some(file) = self.recent_file_path() else {
            return;
        };
        let generation = self.repositories.generation;
        if self.background.waits() && self.repositories.keeper.is_none() {
            let answer = op.run(&file, generation);
            self.list_answered(answer);
            return;
        }
        if self.repositories.keeper.is_none() {
            self.repositories.keeper = ListKeeper::start(self.repository.waker()).ok();
        }
        let sent = self.repositories.keeper.as_mut().is_some_and(|keeper| {
            let sent = keeper.ops.send((op, file, generation)).is_ok();
            keeper.pending += usize::from(sent);
            sent
        });
        if !sent {
            self.repositories.keeper = None;
            self.status_message =
                Some("The list of recent repositories could not be used.".to_string());
        }
    }

    /// Applies an answer about the list. Returns whether the list changed.
    fn list_answered(&mut self, answer: ListAnswer) -> bool {
        if answer.generation != self.repositories.generation {
            return false;
        }
        match answer.result {
            Ok(list) => {
                if let Some(says) = answer.says {
                    self.status_message = Some(says);
                }
                self.set_recents(list)
            }
            Err(why) => {
                // A repository is open all the same: said where nothing else is.
                if self.status_message.is_none() || answer.says.is_some() {
                    self.status_message = Some(why);
                }
                false
            }
        }
    }

    /// Applies the result of recording the opened repository on the thread that opened it.
    pub(crate) fn apply_recent_record(&mut self, result: Result<RecentRepositories, String>) {
        if self.recent_file().is_none() {
            return;
        }
        let generation = self.repositories.generation;
        self.list_answered(ListAnswer {
            generation,
            result: result
                .map_err(|e| format!("The list of recent repositories could not be written: {e}")),
            says: None,
        });
        // An answer on its way may have read the file before that: it is read once more.
        let behind = self.repositories.keeper.as_ref();
        if behind.is_some_and(|keeper| keeper.pending > 0) {
            self.ask_list(ListOp::Load);
        }
    }

    /// Whether repositories are remembered: the list says so when they are not.
    pub fn remembers_repositories(&self) -> bool {
        self.recent_file().is_some()
    }

    /// The working trees opened before, the most recent first. Empty when none are
    /// remembered.
    pub fn recent_repositories(&self) -> &[RecentRepository] {
        self.repositories.list.entries()
    }

    fn set_recents(&mut self, list: RecentRepositories) -> bool {
        if list == self.repositories.list {
            return false;
        }
        // A crash report written from now on names none of them by path.
        for path in list.paths() {
            glintdiff_core::crash::note_repository_path(&path);
        }
        self.repositories
            .glances
            .retain(|path, _| list.entries().iter().any(|e| &e.path == path));
        self.repositories.list = list;
        self.repositories.list_changed();
        // The command palette lists them too.
        self.nav_values_changed();
        true
    }

    /// Puts the open repository first in the list. Called once it has opened: a folder that
    /// could not be opened is never listed.
    pub(crate) fn remember_open_repository(&mut self) {
        let Some(ws) = &self.workspace else {
            return;
        };
        if let Ok(path) = std::path::absolute(ws.git.workdir()) {
            self.ask_list(ListOp::Record(path, Utc::now()));
        }
    }

    /// Takes the repository listed at `path` out of the list, with every worktree of it that
    /// was opened. Nothing in the repository is touched.
    pub fn forget_repository(&mut self, path: &Path) {
        let listed = &self.repositories.listed;
        if let Some(repository) = listed.iter().find(|repository| repository.path == path) {
            let (entries, name) = (repository.entries.clone(), repository.name.clone());
            self.ask_list(ListOp::Forget { entries, name });
        }
    }

    /// `x`: takes the repository under the cursor out of the list.
    pub(crate) fn forget_repository_at_cursor(&mut self) {
        let ui = &self.repositories;
        let repository = match ui.cursor_row().map(|row| ui.rows[row]) {
            Some(ListRow::Repository(at) | ListRow::Worktree(at, _)) => ui.listed.get(at),
            None => None,
        };
        if let Some(path) = repository.map(|repository| repository.path.clone()) {
            self.forget_repository(&path);
        }
    }

    /// For the tests: a list with these repositories, none of them looked at.
    #[cfg(test)]
    pub(crate) fn list_repositories(&mut self, entries: [RecentRepository; 2]) {
        self.set_recents(RecentRepositories::from_entries(entries));
    }

    /// For the tests: what one of them looks like, as the run that looks at them says it.
    #[cfg(test)]
    pub(crate) fn repository_glanced(&mut self, path: PathBuf, glance: RepositoryGlance) {
        self.repositories.glances.insert(path, glance);
        self.repositories.list_changed();
    }

    /// Clear Recent: forgets every repository of the list.
    pub fn clear_recents(&mut self) {
        self.ask_list(ListOp::Clear);
    }

    /// The setting was saved: turned off, the list is deleted and nothing of it stays on
    /// screen; turned on, the open repository is the first to be remembered.
    pub(crate) fn recent_setting_saved(&mut self) {
        if !self.repositories.live {
            return;
        }
        if self.app_config.ui.remember_recent_repositories {
            self.remember_open_repository();
            if self.shows_home() {
                self.repositories_shown();
            }
            return;
        }
        // Answers to what was asked before bring nothing back, and the file goes after them.
        self.repositories.generation += 1;
        self.repositories.glancing = None;
        self.repositories.counting = None;
        self.repositories.counts.clear();
        self.set_recents(RecentRepositories::default());
        let Some(file) = self.config_paths.recent_file().map(Path::to_path_buf) else {
            return;
        };
        let generation = self.repositories.generation;
        let not_deleted = |e: String| {
            Some(format!(
                "The list of recent repositories could not be deleted: {e}"
            ))
        };
        match &mut self.repositories.keeper {
            Some(keeper) => {
                let op = (ListOp::Clear, file.clone(), generation);
                if keeper.ops.send(op).is_ok() {
                    keeper.pending += 1;
                } else if let Err(e) = RecentRepositories::clear(&file) {
                    self.status_message = not_deleted(e.to_string());
                }
            }
            None => {
                if let Err(e) = RecentRepositories::clear(&file) {
                    self.status_message = not_deleted(e.to_string());
                }
            }
        }
    }

    /// Opens a working tree of the list. Always re-checks the folder (a stale "Missing" from an
    /// unmounted drive never blocks opening it later), and requires the folder itself to still
    /// be the repository's working tree.
    pub fn open_recent(&mut self, repository: &Path) {
        self.open_recent_repository(repository.to_path_buf());
    }

    // ----- Looking at them ----------------------------------------------------------------

    /// Repositories come on screen, or are asked for again: the list is read, its repositories
    /// are looked at and what is uncommitted in them is counted, on threads of their own. A
    /// state that waits for its answers has them when this returns.
    pub(crate) fn repositories_shown(&mut self) {
        self.ask_list(ListOp::Load);
        self.look_at_repositories();
    }

    /// Home was left: nothing more is looked at.
    pub(crate) fn repositories_left(&mut self) {
        self.repositories.glancing = None;
        self.repositories.counting = None;
        self.repositories.counted = false;
    }

    fn look_at_repositories(&mut self) {
        self.repositories.counting = None;
        self.repositories.counted = false;
        self.repositories.glancing = None;
        let paths = self.repositories.list.paths();
        if paths.is_empty() {
            return;
        }
        let left = paths.len();
        let run = GlanceRun::start(paths, self.repository.waker());
        if self.background.waits() {
            self.repositories.glances.extend(run.wait());
            self.repositories.list_changed();
            self.count_uncommitted();
        } else {
            self.repositories.glancing = Some(Looking { run, left });
        }
    }

    /// Counts what is uncommitted in the working trees: once for each look at them, after it,
    /// and only while they are on screen.
    pub(crate) fn count_uncommitted(&mut self) {
        let looking = self.repositories.glancing.is_some();
        let on_screen = self.shows_home() && self.home_place() == HomePlace::Repositories;
        if self.repositories.counted || looking || !on_screen {
            return;
        }
        self.repositories.counted = true;
        let folders = self.repositories.folders_to_count();
        self.repositories
            .counts
            .retain(|path, _| folders.contains(path));
        if folders.is_empty() {
            return;
        }
        let left = folders.len();
        let run = UncommittedRun::start(folders, self.repository.waker());
        if self.background.waits() {
            self.repositories.counts.extend(run.wait());
            self.repositories.revision += 1;
        } else {
            self.repositories.counting = Some(Looking { run, left });
        }
    }

    /// Attaches the window waker to what started before `setup`.
    pub(crate) fn set_repositories_waker(&self, waker: WorkerNotify) {
        if let Some(run) = &self.repositories.glancing {
            run.run.set_notify(waker.clone());
        }
        if let Some(run) = &self.repositories.counting {
            run.run.set_notify(waker.clone());
        }
        if let Some(keeper) = &self.repositories.keeper {
            if let Ok(mut slot) = keeper.waker.lock() {
                *slot = Some(waker.clone());
            }
            // An answer may have come before there was anything to wake.
            waker();
        }
    }

    /// Takes what the threads have found out. Returns whether there was anything.
    pub(crate) fn poll_repositories(&mut self) -> bool {
        let mut changed = false;
        let answers: Vec<ListAnswer> = match &mut self.repositories.keeper {
            Some(keeper) => {
                let answers: Vec<_> = keeper.answers.try_iter().collect();
                keeper.pending = keeper.pending.saturating_sub(answers.len());
                answers
            }
            None => Vec::new(),
        };
        let mut list_changed = false;
        for answer in answers {
            changed = true;
            list_changed |= self.list_answered(answer);
        }
        if list_changed && self.shows_home() {
            // Another window opened one, say: it is looked at like the rest, and the pull
            // requests of the queue may have a clone now.
            self.look_at_repositories();
            self.queue_clones_changed();
        }
        if let Some(looking) = &mut self.repositories.glancing {
            let answers = looking.poll();
            let done = looking.left == 0;
            if !answers.is_empty() {
                changed = true;
                self.repositories.glances.extend(answers);
                self.repositories.list_changed();
            }
            if done {
                self.repositories.glancing = None;
                self.count_uncommitted();
            }
        }
        if let Some(counting) = &mut self.repositories.counting {
            let answers = counting.poll();
            let done = counting.left == 0;
            if !answers.is_empty() {
                changed = true;
                self.repositories.counts.extend(answers);
                self.repositories.revision += 1;
            }
            if done {
                self.repositories.counting = None;
            }
        }
        changed
    }

    // ----- The cursor ---------------------------------------------------------------------

    /// Puts the cursor on the row that opens `folder`, when it is listed.
    pub fn select_repository_folder(&mut self, folder: &Path) {
        if let Some(at) = self.repositories.stop_of(folder) {
            self.repositories.cursor = at;
        }
    }

    pub(crate) fn move_repository_cursor(&mut self, step: Move, tx: &mut Tx) {
        let ui = &mut self.repositories;
        let Some(to) = step.within(ui.cursor, ui.stops.len()) else {
            return;
        };
        ui.cursor = to;
        if let Some(row) = self.repository_cursor_key() {
            tx.scroll_into_view(row);
        }
    }

    /// The element of the row the cursor is on.
    pub(crate) fn repository_cursor_key(&self) -> Option<String> {
        let ui = &self.repositories;
        let index = ui.cursor_row()?;
        Some(self.repository_row_key(index))
    }

    fn repository_row_key(&self, index: usize) -> String {
        let ui = &self.repositories;
        match ui.rows.get(index) {
            Some(ListRow::Repository(at)) => repository_key(&ui.listed[*at].path),
            Some(ListRow::Worktree(at, worktree)) => ui
                .worktree(*at, *worktree)
                .map(|(path, _)| worktree_key(path))
                .unwrap_or_default(),
            None => String::new(),
        }
    }

    /// `Enter`: opens what the cursor is on.
    pub(crate) fn open_repository_at_cursor(&mut self) {
        if let Some(folder) = self.repositories.cursor_folder().map(Path::to_path_buf) {
            self.open_worktree_from_home(&folder);
        }
    }

    // ----- Scenes -------------------------------------------------------------------------

    /// For the scenes: a list as a few days of work leave it. The repositories are made up for
    /// the picture; no list is read, none is written and no folder is looked at.
    pub(crate) fn repositories_scene(&mut self) {
        let now = self.clock.now();
        let root = PathBuf::from(if cfg!(windows) {
            r"C:\Users\dev\src"
        } else {
            "/home/dev/src"
        });
        let worktree = |folder: &str, branch: &str, is_main: bool, glance| WorktreeInfo {
            id: folder.to_string(),
            name: folder.to_string(),
            path: Some(root.join(folder)),
            is_main,
            is_current: is_main,
            head_branch: Some(branch.to_string()),
            head_oid: Some("4f1c2a9e".repeat(5)),
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            is_missing: false,
            glance,
            issue_keys: Vec::new(),
        };
        let reviewed = |reviewed_files, flagged_files, open_comments| {
            Some(ReviewGlance {
                reviewed_files,
                flagged_files,
                open_comments,
                ..ReviewGlance::default()
            })
        };
        let gone = WorktreeInfo {
            is_prunable: true,
            is_missing: true,
            ..worktree("platform-old-spike", "spike/queues", false, None)
        };
        let demo = [
            (
                "platform",
                chrono::Duration::hours(2),
                Some(vec![
                    (worktree("platform", "main", true, None), 0),
                    (
                        worktree(
                            "platform-csv-export",
                            "feature/proj-128-csv-export",
                            false,
                            reviewed(4, 1, 2),
                        ),
                        3,
                    ),
                    (
                        worktree(
                            "platform-worktree-proj-1234-quarterly-report",
                            "feature/proj-1234-export-the-quarterly-platform-report",
                            false,
                            reviewed(7, 0, 0),
                        ),
                        0,
                    ),
                    (gone, 0),
                ]),
            ),
            (
                "billing-service",
                chrono::Duration::days(1),
                Some(vec![(
                    worktree(
                        "billing-service",
                        "feature/proj-97-retry-webhooks",
                        true,
                        None,
                    ),
                    1,
                )]),
            ),
            ("docs-site", chrono::Duration::days(9), None),
        ];
        self.repositories = RepositoriesUi {
            generation: self.repositories.generation + 1,
            ..RepositoriesUi::default()
        };
        let ui = &mut self.repositories;
        ui.list =
            RecentRepositories::from_entries(demo.iter().map(|(name, ago, _)| RecentRepository {
                path: root.join(name),
                opened_at: now - *ago,
            }));
        for (name, _, worktrees) in demo {
            let folder = root.join(name);
            let glance = match worktrees {
                Some(worktrees) => RepositoryGlance::Present {
                    common_dir: folder.join(".git"),
                    worktrees: worktrees
                        .into_iter()
                        .map(|(info, count)| {
                            if let Some(path) = &info.path {
                                ui.counts.insert(path.clone(), Some(count));
                            }
                            info
                        })
                        .collect(),
                },
                None => RepositoryGlance::Missing,
            };
            ui.glances.insert(folder, glance);
        }
        ui.counted = true;
        ui.list_changed();
        self.nav_values_changed();
    }

    /// For the scenes: the window of a first start outside any repository, with nothing opened
    /// before and the queue off.
    pub(crate) fn no_repository_scene(&mut self) {
        self.palette_open = false;
        self.composer_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        self.peek_snippet = None;
        self.def_picker = None;
        self.workspace = None;
        self.open_items = Default::default();
        self.entries.clear();
        self.answer_places_changed();
        self.nav_rows_changed();
        self.summary = Default::default();
        self.all_comments.clear();
        self.set_external(Default::default());
        self.selected_path = None;
        self.focused = None;
        self.source_view = None;
        self.clear_syntax();
        self.main_file_changed();
        self.status_message = None;
        self.no_repository = true;
        self.home = Default::default();
        self.repositories = RepositoriesUi {
            generation: self.repositories.generation + 1,
            ..RepositoriesUi::default()
        };
        self.nav_values_changed();
        self.review_queue_scene(false, |_| {});
    }
}

// ----- Layout --------------------------------------------------------------------------------

/// The height of a row, headings and worktrees alike.
fn row_height(theme: &GuiTheme) -> f32 {
    theme
        .fonts
        .ui
        .line_height
        .max(theme.fonts.mono_small.line_height)
        + 10.0
}

/// The pane: its header, the card of the queue while it is off, and the repositories.
pub(crate) fn render_repositories(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let ui = &s.repositories;
    let mut buttons = Vec::new();
    if !ui.listed.is_empty() {
        buttons.push(queue_button(
            CLEAR_LIST_KEY,
            "Clear list",
            "Forget every repository of the list. Nothing in them is touched",
            theme,
            kit,
            |st| st.clear_recents(),
        ));
    }
    buttons.push(
        row()
            .key(OPEN_FOLDER_KEY)
            .role("button")
            .label("Open folder")
            .help("Choose the folder of a clone, or drop it on this window (o)")
            .px(12.0)
            .py(4.0)
            .radius(6.0)
            .fill(theme.accent)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState| st.choose_repository())
            .child(
                text("Open folder…")
                    .font(theme.ui_semibold(kit))
                    .color(theme.on_accent),
            ),
    );
    let mut pane = col()
        .key(REPOSITORIES_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(
            col()
                .w_full()
                .px(12.0)
                .py(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
                .child(place_header(
                    "Repositories".to_string(),
                    s,
                    theme,
                    kit,
                    buttons,
                )),
        );
    if !s.review_queue_enabled() {
        pane = pane.child(
            col()
                .w_full()
                .padding(12.0)
                .child(render_queue_off(s, theme, kit)),
        );
    }
    if ui.rows.is_empty() {
        return pane.child(render_nothing_listed(s, theme, kit));
    }

    let height = row_height(theme);
    let cursor = ui.cursor_row();
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let rows = col()
        .w_full()
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            ui.rows.len(),
            height,
            |st: &AppState, index| std::borrow::Cow::Owned(st.repository_row_key(index)),
            move |st: &AppState, index| {
                let on = cursor == Some(index);
                match st.repositories.rows.get(index) {
                    Some(ListRow::Repository(at)) => {
                        repository_row(st, *at, on, height, &row_theme, &row_kit)
                    }
                    Some(ListRow::Worktree(at, worktree)) => {
                        worktree_row(st, *at, *worktree, on, height, &row_theme, &row_kit)
                    }
                    None => el().h(height),
                }
            },
        )
        // What is open is said on a heading, so the strip's version counts too.
        .virtual_rows_version((ui.revision, cursor, s.open_items.version()));
    pane.child(
        kit.scroll_bar(
            col()
                .key(REPOSITORIES_ROWS_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        ),
    )
}

/// What the pane says while it lists nothing, and how to start from a terminal.
fn render_nothing_listed(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let says = if s.remembers_repositories() {
        "Repositories you open are listed here."
    } else if s.app_config.ui.remember_recent_repositories {
        "No repository has been opened yet."
    } else {
        "Recent repositories are turned off in Settings."
    };
    let mut nothing = col().w_full().grow(1.0).padding(24.0).gap(8.0).child(
        text(says)
            .key(REPOSITORIES_EMPTY_KEY)
            .wrap()
            .font(theme.ui(kit))
            .color(theme.muted),
    );
    // The command that starts without a repository is no help to a review already open.
    if s.workspace.is_none() {
        nothing = nothing.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .flex_wrap()
                .child(
                    text("From a terminal:")
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(
                    text(OPEN_REPOSITORY_COMMAND)
                        .key("no-repository-command")
                        .font(theme.mono_small(kit))
                        .color(theme.ink_secondary),
                ),
        );
    }
    nothing
}

/// The heading of a repository: its name and place, and when it was last open. While it shows
/// no worktrees (not looked at yet, or gone) the row itself opens it.
fn repository_row(
    s: &AppState,
    at: usize,
    on: bool,
    height: f32,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let ui = &s.repositories;
    let Some(repository) = ui.listed.get(at) else {
        return el().h(height);
    };
    let name = repository.name.clone();
    let place = s.config_paths.display(&repository.path);
    let glance = repository.glance.as_ref();
    let problem = glance.and_then(RepositoryGlance::problem);
    let is_open = |path: &Path| s.open_items.of_worktree(path).is_some();
    let open = glance.is_some_and(|glance| glance.worktrees().any(|(path, _)| is_open(path)));
    let opened = if open {
        "open now".to_string()
    } else {
        s.clock.short(repository.opened_at)
    };
    let remove = repository.path.clone();
    let line = row()
        .key(repository_key(&repository.path))
        .w_full()
        .h(height)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(if on { theme.selected_bg } else { theme.panel })
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            text(name.clone())
                .truncate_middle()
                .font(theme.ui_semibold(kit))
                .color(if problem.is_some() {
                    theme.muted
                } else {
                    theme.ink
                }),
        )
        .child(
            text(place.clone())
                .truncate_middle()
                .shrink_by(8.0)
                .min_w(0.0)
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
        .child(el().grow(1.0))
        .children(problem.map(|problem| {
            text(problem)
                .truncate()
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.warn)
        }))
        .child(text(opened).font(theme.small(kit)).color(if open {
            theme.good
        } else {
            theme.muted
        }))
        .child(
            row()
                .key(repository_remove_key(&repository.path))
                .role("button")
                .label(format!("Remove {name} from the list"))
                .help("Remove from the list (x)")
                .px(6.0)
                .py(1.0)
                .radius(5.0)
                .hover(theme.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.forget_repository(&remove))
                .child(text("Remove").font(theme.small(kit)).color(theme.muted)),
        );
    if glance.is_some_and(|glance| glance.worktrees().next().is_some()) {
        return line.role("group").label(format!("{name}, {place}"));
    }
    let Some(folder) = repository.entries.first().cloned() else {
        return line;
    };
    line.role("button")
        .label(format!("Open {name}, {place}"))
        .checked(on)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.select_repository_folder(&folder);
            st.open_worktree_from_home(&folder);
        })
}

/// Whether the folder of `worktree` is gone: there is nothing to count in it.
fn is_gone(worktree: &WorktreeInfo) -> bool {
    worktree.is_prunable || worktree.is_missing
}

/// One worktree of a repository: its branch, its folder, the line of its review when there is
/// one, and what is not committed in it.
fn worktree_row(
    s: &AppState,
    at: usize,
    worktree: usize,
    on: bool,
    height: f32,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let ui = &s.repositories;
    let Some((path, info)) = ui.worktree(at, worktree) else {
        return el().h(height);
    };
    let small = theme.small(kit);
    let branch = info.head_label();
    let folder = format!("in {}", repository_name(path));
    let (state, color) = if is_gone(info) {
        ("the folder is gone".to_string(), theme.warn)
    } else {
        match ui.uncommitted(path) {
            // Being counted: the row says so without a word that would change its width much.
            None => ("…".to_string(), theme.muted),
            Some(None) => ("cannot be read".to_string(), theme.warn),
            Some(Some(0)) => (uncommitted_text(0), theme.muted),
            Some(Some(count)) => (uncommitted_text(count), theme.warn),
        }
    };
    let review = info.glance.as_ref().and_then(ReviewGlance::line);
    let opens = path.to_path_buf();
    row()
        .key(worktree_key(path))
        .role("button")
        .label(format!("Open {branch} {folder}, {state}"))
        .checked(on)
        .w_full()
        .h(height)
        .pl(24.0)
        .pr(12.0)
        .gap(8.0)
        .center_y()
        .fill(if on { theme.selected_bg } else { theme.bg })
        .hover(theme.hover)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.select_repository_folder(&opens);
            st.open_worktree_from_home(&opens);
        })
        .child(
            icon(&crate::frame_ui::BRANCH_ICON, theme.fonts.ui.line_height)
                .color(theme.muted)
                .a11y_hidden(),
        )
        .child(
            text(branch)
                .truncate_middle()
                .font(theme.mono_small(kit))
                .color(theme.ink),
        )
        .child(
            text(folder)
                .truncate_middle()
                .shrink_by(4.0)
                .min_w(0.0)
                .font(small)
                .color(theme.muted),
        )
        .children(review.map(|review| {
            text(review)
                .truncate()
                .shrink_by(12.0)
                .min_w(0.0)
                .font(small)
                .color(theme.ink_secondary)
        }))
        .child(el().grow(1.0))
        .child(
            text(state)
                .key(uncommitted_key(path))
                .font(small)
                .color(color),
        )
}

/// The card that is there while the queue is off: what it is, what turning it on asks of a
/// host, and the button that does.
fn render_queue_off(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    // The one backend that cannot read the queue is a setting of this provider.
    let host = ProviderKind::GitHub.title();
    let login = if s.app_config.github.backend == glintdiff_core::config::GitHubBackend::Mcp {
        format!("{host} is read through an MCP server: the queue needs a login (gh) instead.")
    } else {
        "It uses the login gh has. Nothing is written to a host.".to_string()
    };
    col()
        .key(QUEUE_OFF_KEY)
        .w_full()
        .max_w(640.0)
        .padding(16.0)
        .gap(8.0)
        .radius(10.0)
        .fill(theme.panel)
        .border(1.0, theme.border)
        .child(
            text("See what waits for you")
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(
                "The Review Queue lists the pull requests that wait for your review, across \
                 your repositories, in views such as Needs review and Re-review. Once it is on, \
                 opening Home asks for the pull requests that involve you.",
            )
            .wrap()
            .font(theme.ui(kit))
            .color(theme.ink_secondary),
        )
        .child(text(login).wrap().font(theme.small(kit)).color(theme.muted))
        .child(
            row().w_full().child(
                row()
                    .key(QUEUE_TURN_ON_KEY)
                    .role("button")
                    .label("Turn on the Review Queue")
                    .px(12.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(theme.accent)
                    .cursor(Cursor::Pointer)
                    .on_press(|st: &mut AppState| st.turn_on_review_queue())
                    .child(
                        text("Turn on the Review Queue")
                            .font(theme.ui_semibold(kit))
                            .color(theme.on_accent),
                    ),
            ),
        )
}
