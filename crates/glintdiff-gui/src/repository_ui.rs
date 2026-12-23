//! Opening, replacing and closing the repository of a running window: Open Repository (the
//! folder picker, a folder dropped on the window, a repository of the recent list), Close
//! Repository, the question asked before unsaved text is given up, and the File menu.
//!
//! **A switch starts over.** The state of the window after a switch is built by the code a
//! start uses ([`AppState::successor`], on `AppState::shell` and `AppState::attach`), so
//! everything that belongs to a review is as new as after a start, without a list of fields
//! to reset. What outlives a review is carried over by name there. The repository left
//! behind loses its worker (and with it the channel a late answer would arrive on), its file
//! watcher, a pull request fetch, a pattern import and an assistant turn: each ends when the
//! state that owned it is dropped.
//!
//! **Nothing is given up without asking.** A switch first checks that the folder is a
//! repository, which reads and writes nothing in it. Then, when there is text that is not
//! saved, it asks; the review is only opened (which creates its database) once the answer is
//! to go on. A switch that fails leaves the window as it was.
//!
//! **A handler of the repository left behind writes nothing.** Rune runs the input of a
//! frame against what the frame before built, so a click can reach a row of the previous
//! repository after the switch. Comment and proposal ids are only unique in one review
//! database: [`AppState::acts_on_drawn_repository`] refuses such a handler until a frame of
//! the new repository was built.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use chrono::Utc;
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::assistant::code_mode::AssistantMode;
use glintdiff_core::assistant::runner::AssistantRunners;
use glintdiff_core::git::{DiffTarget, GitRepository};
use glintdiff_core::pull_request::PullRequestRef;
use glintdiff_core::recent::{RecentRepositories, repository_name};
use glintdiff_core::refs::BrowseRef;
use glintdiff_core::thread_actions::REPLY_DRAFT;
use glintdiff_core::watch::DirtyWatcher;
use glintdiff_core::worker::WorkerNotify;
use rune::{
    El, FileDialogOptions, FileDialogResult, Key, KeyEvent, MenuItem, Tx, col, el, row, text,
};
use rune_kit::Kit;

use crate::WorkspaceView;
use crate::home_ui::HOME_KEY;
use crate::open_items::ItemTarget;
use crate::pull_request_ui::repository_label;
use crate::theme::GuiTheme;
use crate::worker::AfterReload;
use crate::{AppState, COMPOSER_INPUT_KEY, GuiConfig, PUBLISH_INPUT_KEY};

/// Rune key of the dialog that asks before unsaved text is given up. It takes the keyboard
/// while it is open.
pub const SWITCH_DIALOG_KEY: &str = "switch-repository-dialog";
/// Rune key of the button that goes back to the text.
pub const SWITCH_KEEP_KEY: &str = "switch-repository-keep";
/// Rune key of the button that gives the text up and goes on.
pub const SWITCH_DISCARD_KEY: &str = "switch-repository-discard";

/// Everything opened on a background thread for a repository switch, ready to attach on the
/// UI thread without blocking.
pub(crate) struct OpenedRepository {
    pub(crate) config: GuiConfig,
    pub(crate) workspace: ReviewWorkspace,
    pub(crate) watcher: Option<DirtyWatcher>,
    pub(crate) assistant_runners: AssistantRunners,
    pub(crate) recent: Option<Result<RecentRepositories, String>>,
}

/// What a repository is opened for, besides itself.
#[derive(Clone, Debug, Default)]
pub(crate) enum OpenFor {
    #[default]
    Nothing,
    /// A pull request of it, which is fetched once the repository is open.
    PullRequest(PullRequestRef),
    /// An item of the strip: the review it was.
    Item(ItemTarget),
}

/// Outcome of probing a folder off the UI thread (strictly read-only; writes no database).
enum ProbeOutcome {
    AlreadyOpen { root: PathBuf, open_for: OpenFor },
    Ready { root: PathBuf, open_for: OpenFor },
    Error(String),
}

/// A background job validating or opening a repository for a switch.
enum RepoJob {
    Probe(mpsc::Receiver<ProbeOutcome>),
    Open {
        rx: mpsc::Receiver<Result<OpenedRepository, String>>,
        /// The reviewer already confirmed discarding unsaved drafts before starting this open.
        confirmed: bool,
    },
}

/// What a switch does to the repository of the window.
pub(crate) enum Switch {
    /// Opens the repository whose working tree is `path`, and what it was opened for.
    Open { path: PathBuf, open_for: OpenFor },
    /// Applies a repository that already finished opening off the UI thread while a draft
    /// appeared.
    Apply(Box<OpenedRepository>),
    /// Shows another review of the repository already open: a comparison, a pull request that
    /// was fetched, another item of the strip. It replaces what belongs to the review on
    /// screen, so it asks first.
    Target {
        target: DiffTarget,
        then: AfterReload,
    },
    /// Reads the files of another commit in Code, with nothing checked out.
    Browse(BrowseRef),
    /// Closes the repository: the window shows Home.
    Close,
}

/// A switch that waits for the answer to "give up what is not saved?".
pub(crate) struct PendingSwitch {
    switch: Switch,
    /// What would be lost, each as a line of the dialog.
    drafts: Vec<&'static str>,
    /// The button `Enter` presses. It starts on the one that loses nothing.
    discard_selected: bool,
}

impl PendingSwitch {
    /// The dialog's heading.
    pub(crate) fn title(&self) -> &'static str {
        match self.switch {
            Switch::Open { .. } | Switch::Apply(_) => "Open another repository?",
            Switch::Target { .. } => "Show another review?",
            Switch::Browse(_) => "Browse another commit?",
            Switch::Close => "Close the repository?",
        }
    }

    /// The label of the button that goes on.
    pub(crate) fn discard_label(&self) -> &'static str {
        match self.switch {
            Switch::Open { .. } | Switch::Apply(_) => "Discard and open",
            Switch::Target { .. } => "Discard and show",
            Switch::Browse(_) => "Discard and browse",
            Switch::Close => "Discard and close",
        }
    }

    pub(crate) fn drafts(&self) -> &[&'static str] {
        &self.drafts
    }
}

/// What the File menu shows: which items can act, and the repositories of Open Recent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileMenu {
    /// Close Repository can act: a repository is open, or one that failed to open is shown.
    pub can_close: bool,
    /// The repositories of Open Recent, the most recent first: path and label.
    pub recent: Vec<(PathBuf, String)>,
    /// A dialog is open over the window: no item acts until it closes, as no key of the
    /// window does.
    pub dialog_open: bool,
}

impl FileMenu {
    /// Open Recent and Clear Recent can act.
    pub fn has_recent(&self) -> bool {
        !self.dialog_open && !self.recent.is_empty()
    }
}

/// Puts a new set of menu items in the menu bar.
pub type MenuHook = Box<dyn Fn(Vec<MenuItem<AppState>>)>;

/// What opens, replaces and closes the repository of the window. It outlives the review on
/// screen.
#[derive(Default)]
pub(crate) struct RepositoryUi {
    /// A repository that is opened gets a file watcher (a window does, a headless state
    /// does not).
    pub(crate) watch: bool,
    /// Counts the repositories this window has shown: every open and every close is one more.
    epoch: u64,
    /// The epoch the last frame was built for.
    drawn_epoch: Cell<u64>,
    /// Wakes the window. Kept for the worker of a repository that is opened later.
    waker: Option<WorkerNotify>,
    /// The folder picker is to be shown by the next poll, which has what it takes to show
    /// it. With a pull request: the one to open in the chosen repository.
    pick: Option<Option<PullRequestRef>>,
    /// The switch that waits for an answer about unsaved text.
    pub(crate) confirm: Option<PendingSwitch>,
    /// Background probe or open in progress for a repository switch. Dropping it cancels
    /// applying its result.
    job: Option<RepoJob>,
    /// Replaces the items of the menu bar, where there is one.
    menu_hook: Option<MenuHook>,
    /// The menu the menu bar shows now.
    menu_shown: Option<FileMenu>,
}

impl RepositoryUi {
    pub(crate) fn waker(&self) -> Option<WorkerNotify> {
        self.waker.clone()
    }

    pub(crate) fn set_waker(&mut self, waker: WorkerNotify) {
        self.waker = Some(waker);
    }
}

/// The working tree of the repository `folder` is, or lies in, as an absolute path; or why
/// there is none, as a sentence for the reviewer. Reads the folder and the repository's own
/// files, and writes nothing.
///
/// When `exact_workdir` is true (an entry from the recent list), `folder` itself must be the
/// repository's working tree: a subfolder whose own `.git` was removed must not silently open
/// a parent repository.
///
/// `remedy` is what a sentence about a folder that is gone tells the reviewer to do.
fn repository_root(folder: &Path, exact_workdir: bool, remedy: &str) -> Result<PathBuf, String> {
    let shown = folder.display();
    let Ok(folder) = std::path::absolute(folder) else {
        return Err(format!("{shown} is not a folder that can be opened."));
    };
    if !folder.is_dir() {
        if exact_workdir {
            return Err(format!(
                "{shown} cannot be opened. Missing: the folder is not there any more. {remedy}"
            ));
        }
        return Err(format!(
            "{shown} is not a folder. Choose the folder of a Git repository."
        ));
    }
    let git = GitRepository::discover(&folder).map_err(|_| {
        if exact_workdir {
            format!(
                "{shown} cannot be opened. Missing: the folder is no Git repository any more. \
                 {remedy}"
            )
        } else {
            format!(
                "{shown} is not a Git repository, and no folder above it is one. Choose the \
                 folder of a clone."
            )
        }
    })?;
    let workdir =
        std::path::absolute(git.workdir()).unwrap_or_else(|_| git.workdir().to_path_buf());
    if exact_workdir && !same_folder(&folder, &workdir) {
        return Err(format!(
            "{shown} cannot be opened. Missing: the folder is no Git repository any more. \
             {remedy}"
        ));
    }
    Ok(workdir)
}

/// Whether two paths name the same folder, through links and other spellings.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Validates `folder` off the UI thread and checks whether it is already the open repository.
/// Strictly read-only: writes no database.
fn probe_folder(
    folder: &Path,
    open_for: OpenFor,
    exact_workdir: bool,
    current_open: Option<&Path>,
) -> ProbeOutcome {
    let remedy = match open_for {
        OpenFor::Item(_) => "Close it in the strip on the left.",
        _ => "Remove it from the list with x.",
    };
    let root = match repository_root(folder, exact_workdir, remedy) {
        Ok(root) => root,
        Err(why) => return ProbeOutcome::Error(why),
    };
    if current_open.is_some_and(|open| same_folder(open, &root)) {
        ProbeOutcome::AlreadyOpen { root, open_for }
    } else {
        ProbeOutcome::Ready { root, open_for }
    }
}

/// Opens a repository, its file watcher, its assistant history and updates `recent.json` on a
/// background thread, so switching repositories never blocks the UI thread.
fn open_repository_off_thread(
    config: GuiConfig,
    watch: bool,
    assistant_config: &glintdiff_core::config::AssistantConfig,
    recent_file: Option<&Path>,
    display_path: &str,
) -> Result<OpenedRepository, String> {
    let workspace = ReviewWorkspace::open(
        &config.repo_path,
        config.cli_base.as_deref(),
        config.target.clone(),
    )
    .map_err(|e| format!("{display_path} could not be opened: {e}"))?;
    let watcher = if watch {
        DirtyWatcher::start(
            workspace.git.workdir(),
            workspace.git.git_dir(),
            Duration::from_millis(300),
        )
        .ok()
    } else {
        None
    };
    let assistant_runners = AssistantRunners::load(&workspace, assistant_config);
    let recent = recent_file.and_then(|file| {
        let path = std::path::absolute(workspace.git.workdir()).ok()?;
        Some(RecentRepositories::record(file, &path, Utc::now()).map_err(|e| e.to_string()))
    });
    Ok(OpenedRepository {
        config,
        workspace,
        watcher,
        assistant_runners,
        recent,
    })
}

impl AppState {
    // ----- Asking for a switch ------------------------------------------------------------

    /// Open Repository: shows the system's folder picker. The chosen folder is opened.
    pub fn choose_repository(&mut self) {
        self.repository.pick = Some(None);
    }

    /// The folder picker, for the repository to open `reference` in.
    pub(crate) fn choose_repository_for(&mut self, reference: PullRequestRef) {
        self.repository.pick = Some(Some(reference));
    }

    /// Opens the repository `folder` is, or lies in, in place of what the window shows. The
    /// reviewer is asked first when text would be lost.
    pub fn open_repository(&mut self, folder: impl Into<PathBuf>) {
        self.ask(None);
        self.start_probe(folder.into(), OpenFor::Nothing, false);
    }

    /// Opens a repository from the recent list: the folder itself must still be the working
    /// tree of its repository (never walking up into a parent repository).
    pub(crate) fn open_recent_repository(&mut self, folder: PathBuf) {
        self.ask(None);
        self.start_probe(folder, OpenFor::Nothing, true);
    }

    /// [`Self::open_repository`], and then `reference` is opened in it: a step on the way to
    /// the pull request the reader asked for.
    pub(crate) fn open_repository_for(&mut self, folder: PathBuf, reference: PullRequestRef) {
        self.start_probe(folder, OpenFor::PullRequest(reference), false);
    }

    /// [`Self::open_recent_repository`], and then `reference` is opened in it.
    pub(crate) fn open_recent_repository_for(
        &mut self,
        folder: PathBuf,
        reference: PullRequestRef,
    ) {
        self.start_probe(folder, OpenFor::PullRequest(reference), true);
    }

    /// A worktree of this repository is opened as its own working tree: the folder must still
    /// be one, and the probe never walks up to a parent repository when its `.git` file is
    /// gone (a worktree that was removed).
    pub(crate) fn open_worktree_repository(&mut self, folder: PathBuf) {
        self.ask(None);
        self.start_probe(folder, OpenFor::Nothing, true);
    }

    /// An item of the strip is opened again: its folder must still be the working tree it was.
    pub(crate) fn open_item_repository(&mut self, folder: PathBuf, item: ItemTarget) {
        self.start_probe(folder, OpenFor::Item(item), true);
    }

    /// Close Repository: the window goes back to Home. The reviewer is asked first
    /// when text would be lost.
    pub fn close_repository(&mut self) {
        self.request_close();
    }

    /// Whether Close Repository can act.
    pub fn can_close_repository(&self) -> bool {
        self.workspace.is_some() || (self.startup_error.is_some() && !self.no_repository)
    }

    /// The repository on its way, if there is one, does not come: dropping the job cancels it.
    pub(crate) fn stop_opening_repository(&mut self) {
        self.repository.job = None;
    }

    /// Whether a repository probe or open is running on a background thread.
    pub fn is_opening_repository(&self) -> bool {
        self.repository.job.is_some()
    }

    /// Folders dropped on the window: the first one is opened. Files are not repositories.
    pub fn open_dropped(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        if self.repository.confirm.is_some() || self.quit_awaits_answer() {
            return;
        }
        if self.is_publishing() {
            self.status_message = Some(
                "A review is being published to the pull request. Wait until this line says \
                 it was published, then open the repository."
                    .to_string(),
            );
            return;
        }
        self.ask(None);
        let paths = paths.to_vec();
        let current = self
            .workspace
            .as_ref()
            .map(|ws| ws.git.workdir().to_path_buf());
        let waker = self.repository.waker();
        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("glintdiff-probe-repo".to_string())
            .spawn(move || {
                let outcome = match paths.iter().find(|p| p.is_dir()) {
                    Some(folder) => {
                        probe_folder(folder, OpenFor::Nothing, false, current.as_deref())
                    }
                    None => ProbeOutcome::Error(
                        "Drop the folder of a Git repository to open it.".to_string(),
                    ),
                };
                let _ = tx.send(outcome);
                if let Some(notify) = waker {
                    notify();
                }
            });
        if self.background.waits() {
            if let Ok(outcome) = rx.recv() {
                self.finish_probe(outcome);
            }
        } else {
            self.repository.job = Some(RepoJob::Probe(rx));
        }
    }

    fn start_probe(&mut self, path: PathBuf, open_for: OpenFor, exact_workdir: bool) {
        if self.repository.confirm.is_some() || self.quit_awaits_answer() {
            // One question at a time: the one on screen is answered first.
            return;
        }
        if self.is_publishing() {
            self.status_message = Some(
                "A review is being published to the pull request. Wait until this line says \
                 it was published, then open the repository."
                    .to_string(),
            );
            return;
        }
        let current = self
            .workspace
            .as_ref()
            .map(|ws| ws.git.workdir().to_path_buf());
        let name = repository_name(&path);
        let waker = self.repository.waker();
        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("glintdiff-probe-repo".to_string())
            .spawn(move || {
                let outcome = probe_folder(&path, open_for, exact_workdir, current.as_deref());
                let _ = tx.send(outcome);
                if let Some(notify) = waker {
                    notify();
                }
            });
        if self.background.waits() {
            if let Ok(outcome) = rx.recv() {
                self.finish_probe(outcome);
            }
        } else {
            self.status_message = Some(format!("Opening {name}…"));
            self.repository.job = Some(RepoJob::Probe(rx));
        }
    }

    fn finish_probe(&mut self, outcome: ProbeOutcome) {
        if self.repository.confirm.is_some() || self.quit_awaits_answer() {
            return;
        }
        if self.is_publishing() {
            self.status_message = Some(
                "A review is being published to the pull request. Wait until this line says \
                 it was published, then open the repository."
                    .to_string(),
            );
            return;
        }
        match outcome {
            ProbeOutcome::Error(why) => self.status_message = Some(why),
            ProbeOutcome::AlreadyOpen { root, open_for } => match open_for {
                OpenFor::PullRequest(reference) => self.fetch_pull_request_here(reference),
                OpenFor::Item(item) => {
                    self.request_target_switch_with(item.target, AfterReload::Switched);
                }
                OpenFor::Nothing => {
                    let already = format!("{} is already open.", repository_name(&root));
                    // The repository asked for is the one open behind Home: the press is a way
                    // back to that review, not a switch.
                    self.uncover_review();
                    self.status_message = Some(already);
                }
            },
            ProbeOutcome::Ready { root, open_for } => {
                let switch = Switch::Open {
                    path: root,
                    open_for,
                };
                let drafts = self.unsaved_drafts();
                if drafts.is_empty() {
                    self.switch_now(switch, false);
                } else {
                    self.palette_open = false;
                    self.repository.confirm = Some(PendingSwitch {
                        switch,
                        drafts,
                        discard_selected: false,
                    });
                    self.pending_focus = Some(SWITCH_DIALOG_KEY);
                }
            }
        }
    }

    fn request_close(&mut self) {
        if self.repository.confirm.is_some() || self.quit_awaits_answer() {
            return;
        }
        if self.is_publishing() {
            self.status_message = Some(
                "A review is being published to the pull request. Wait until this line says \
                 it was published, then close the repository."
                    .to_string(),
            );
            return;
        }
        if !self.can_close_repository() {
            return;
        }
        let drafts = self.unsaved_drafts();
        if drafts.is_empty() {
            self.switch_now(Switch::Close, false);
        } else {
            self.palette_open = false;
            self.repository.confirm = Some(PendingSwitch {
                switch: Switch::Close,
                drafts,
                discard_selected: false,
            });
            self.pending_focus = Some(SWITCH_DIALOG_KEY);
        }
    }

    /// What a switch would lose: text the reviewer typed and has not saved or sent, and an
    /// answer that is still being written. One line each, as the dialog lists them.
    ///
    /// Looks at the text buffers directly rather than the modal-open flags, so text that was
    /// hidden without being explicitly cancelled is never silently lost.
    pub(crate) fn unsaved_drafts(&self) -> Vec<&'static str> {
        let typed = |edit: &rune::TextEdit| !edit.text.trim().is_empty();
        let mut drafts = Vec::new();
        if typed(&self.composer_body) {
            drafts.push("The comment you are writing");
        }
        if typed(&self.publish_summary) {
            drafts.push("The review summary you are writing");
        }
        drafts.extend(self.changes.finish.unsaved());
        let reply_confirming = matches!(
            &self.thread_dialog,
            Some(crate::thread_actions_ui::ThreadDialog::Confirm { pending, .. })
                if matches!(pending.action, glintdiff_core::thread_actions::ThreadAction::Reply(_))
        );
        // One put aside, or one GitHub refused, waits for its thread's composer to open again.
        let kept = self.thread_actions.kept_reply_drafts(self.pr_threads());
        if (typed(&self.thread_reply) || reply_confirming) && !kept.contains(&REPLY_DRAFT) {
            drafts.push(REPLY_DRAFT);
        }
        drafts.extend(kept);
        if self.thread_actions.reply_on_its_way() {
            drafts.push("The reply GitHub has not taken yet");
        }
        if typed(&self.assistant_input) {
            drafts.push("The question to the assistant you have not sent");
        }
        if self
            .assistant_runners
            .is_busy(AssistantMode::ReviewReadOnly)
        {
            drafts.push("The answer the assistant is still writing");
        }
        if self.assistant_runners.is_busy(AssistantMode::Code) {
            drafts.push("The change the Code Mode agent is still making");
        }
        if self.patterns_ui.form.draft_is_unsaved() {
            drafts.push("The issue tracker pattern you are adding");
        }
        drafts
    }

    // ----- The question -------------------------------------------------------------------

    /// "Keep editing": the switch is dropped and nothing changes.
    pub fn cancel_switch(&mut self) {
        if self.repository.confirm.take().is_none() {
            return;
        }
        // A pull request that was fetched and is not shown after all.
        self.fetched_pull_request_dropped();
        // Back to the text, when it is in a dialog of its own.
        if self.composer_open {
            self.pending_focus = Some(COMPOSER_INPUT_KEY);
        } else if self.publish_open {
            self.pending_focus = Some(PUBLISH_INPUT_KEY);
        } else {
            match &self.thread_dialog {
                Some(crate::thread_actions_ui::ThreadDialog::Reply { .. }) => {
                    self.pending_focus = Some(crate::thread_actions_ui::THREAD_REPLY_INPUT_KEY);
                }
                Some(crate::thread_actions_ui::ThreadDialog::Confirm { .. }) => {
                    self.pending_focus = Some(crate::thread_actions_ui::THREAD_CONFIRM_KEY);
                }
                None => {}
            }
        }
    }

    /// "Discard and open" / "Discard and close": the switch goes on.
    pub fn confirm_switch(&mut self) {
        if let Some(pending) = self.repository.confirm.take() {
            // The question was answered on top of Home or Settings: this is what the reader wants
            // to see.
            if let Some(asked) = &mut self.on_its_way {
                asked.covered = false;
                asked.settings = false;
            }
            self.switch_now(pending.switch, true);
        }
    }

    /// Whether the question about unsaved text is on screen.
    pub fn switch_awaits_answer(&self) -> bool {
        self.repository.confirm.is_some()
    }

    /// Shows another review of the repository in place of this one (a comparison with another
    /// worktree's branch), asking first when text or an answer would be lost. Other changes of
    /// the review on screen are shown at once, and Home closes for them.
    pub(crate) fn request_target_switch(&mut self, target: DiffTarget) {
        self.ask_for_target(&target);
        self.request_target_switch_with(target, AfterReload::Switched);
    }

    /// The reader asks for `target`. Other changes of the review on screen are there at once:
    /// they overtake nothing that is on its way.
    pub(crate) fn ask_for_target(&mut self, target: &DiffTarget) {
        if !target.same_review(&self.config.target) {
            self.ask(None);
        } else if !self.switch_awaits_answer() && !self.quit_awaits_answer() {
            self.close_home();
        }
    }

    /// Shows a pull request that was fetched, after the same question. `notice` says what was
    /// fetched.
    pub(crate) fn request_pull_request_switch(&mut self, target: DiffTarget, notice: String) {
        self.request_target_switch_with(target, AfterReload::PullRequest { notice });
    }

    /// [`Self::request_target_switch`] that ends with `then` once the new review is resolved.
    /// Until that answer is here the review on screen keeps its tab, its files and its place:
    /// they are what its item comes back to, and what stays when the new one does not resolve.
    pub(crate) fn request_target_switch_with(&mut self, target: DiffTarget, then: AfterReload) {
        if self.repository.confirm.is_some() || self.quit_awaits_answer() {
            return;
        }
        if target.same_review(&self.config.target) {
            // Other changes of the review on screen: nothing of it is left.
            self.switch_target(target, then);
            return;
        }
        let switch = Switch::Target { target, then };
        let mut drafts = self.unsaved_drafts();
        // It is kept with its review, whichever one shows.
        drafts.retain(|draft| *draft != glintdiff_core::providers::REVIEW_NOT_SENT);
        if drafts.is_empty() {
            self.switch_now(switch, false);
        } else {
            self.palette_open = false;
            self.repository.confirm = Some(PendingSwitch {
                switch,
                drafts,
                discard_selected: false,
            });
            self.pending_focus = Some(SWITCH_DIALOG_KEY);
        }
    }

    /// Shows the repository as `browse` has it, asking first when text or an answer would be
    /// lost: what is written belongs to the work itself, and the assistant's question too.
    pub(crate) fn request_browse(&mut self, browse: BrowseRef) {
        if self.repository.confirm.is_some() || self.quit_awaits_answer() {
            return;
        }
        let drafts = self.unsaved_drafts();
        if drafts.is_empty() {
            self.switch_now(Switch::Browse(browse), false);
            return;
        }
        self.palette_open = false;
        self.repository.confirm = Some(PendingSwitch {
            switch: Switch::Browse(browse),
            drafts,
            discard_selected: false,
        });
        self.pending_focus = Some(SWITCH_DIALOG_KEY);
    }

    // ----- The switch ---------------------------------------------------------------------

    /// The drafts the question was about go with what they were written in.
    fn give_up_drafts(&mut self) {
        // The agent of Code Mode is stopped before another view or review shows.
        self.leave_code_mode();
        self.assistant_runners.cancel();
        self.assistant_input = rune::TextEdit::default();
        self.composer_open = false;
        self.composer_body = rune::TextEdit::default();
        self.publish_open = false;
        self.publish_summary = rune::TextEdit::default();
        self.thread_dialog = None;
        self.thread_reply = rune::TextEdit::default();
    }

    fn switch_now(&mut self, switch: Switch, confirmed: bool) {
        match switch {
            Switch::Close => {
                let closes = self.open_items.active();
                self.ask(closes);
                let stopped_fetch = self.open_pr.fetching.is_some();
                let name = self
                    .workspace
                    .as_ref()
                    .map(|ws| repository_name(ws.git.workdir()));
                let config = GuiConfig {
                    cli_base: None,
                    target: DiffTarget::BranchAndWorkingTree,
                    open_pr: None,
                    view: WorkspaceView::Review,
                    ..self.config.clone()
                };
                let mut next = self.successor(config);
                next.no_repository = true;
                next.status_message = match (name, stopped_fetch) {
                    (Some(name), true) => Some(format!(
                        "Closed {name} and stopped fetching the pull request."
                    )),
                    (Some(name), false) => Some(format!("Closed {name}.")),
                    (None, true) => Some("Stopped fetching the pull request.".to_string()),
                    (None, false) => None,
                };
                next.pending_focus = Some(HOME_KEY);
                *self = next;
                self.home_shown();
            }
            Switch::Apply(opened) => {
                self.apply_opened(*opened);
            }
            Switch::Target { target, then } => {
                self.give_up_drafts();
                self.switch_target(target, then);
            }
            Switch::Browse(browse) => {
                if confirmed {
                    self.give_up_drafts();
                }
                let label = browse.label.clone();
                self.set_browse_ref(Some(browse));
                self.status_message = Some(format!("Browsing {label} · read-only."));
            }
            Switch::Open { path, open_for } => {
                // `--base` and `--mode` were given for the repository of the start: only the
                // item of that start has them.
                let (pull_request, item) = match open_for {
                    OpenFor::Nothing => (None, None),
                    OpenFor::PullRequest(reference) => (Some(reference), None),
                    OpenFor::Item(item) => (None, Some(item)),
                };
                let (target, cli_base) =
                    item.map_or((DiffTarget::default(), None), |i| (i.target, i.cli_base));
                let config = GuiConfig {
                    repo_path: path.clone(),
                    cli_base,
                    target,
                    cli_theme: self.config.cli_theme.clone(),
                    open_pr: pull_request,
                    view: WorkspaceView::Review,
                };
                let watch = self.repository.watch;
                let assistant_cfg = self.app_config.assistant.clone();
                let recent_file = self.recent_file_path();
                let display_path = self.config_paths.display(&config.repo_path);
                let name = repository_name(&path);
                let waker = self.repository.waker();
                let (tx, rx) = mpsc::channel();
                let _ = thread::Builder::new()
                    .name("glintdiff-open-repo".to_string())
                    .spawn(move || {
                        let outcome = open_repository_off_thread(
                            config,
                            watch,
                            &assistant_cfg,
                            recent_file.as_deref(),
                            &display_path,
                        );
                        let _ = tx.send(outcome);
                        if let Some(notify) = waker {
                            notify();
                        }
                    });
                if self.background.waits() {
                    if let Ok(outcome) = rx.recv() {
                        self.finish_open(outcome, confirmed);
                    }
                } else {
                    self.status_message = Some(format!("Opening {name}…"));
                    self.repository.job = Some(RepoJob::Open { rx, confirmed });
                }
            }
        }
    }

    fn finish_open(&mut self, outcome: Result<OpenedRepository, String>, confirmed: bool) {
        match outcome {
            Ok(opened) => {
                if self.is_publishing() {
                    self.status_message = Some(
                        "A review is being published to the pull request. Wait until this line \
                         says it was published, then open the repository."
                            .to_string(),
                    );
                    return;
                }
                if confirmed {
                    self.apply_opened(opened);
                    return;
                }
                let drafts = self.unsaved_drafts();
                if drafts.is_empty() {
                    self.apply_opened(opened);
                } else {
                    self.palette_open = false;
                    self.repository.confirm = Some(PendingSwitch {
                        switch: Switch::Apply(Box::new(opened)),
                        drafts,
                        discard_selected: false,
                    });
                    self.pending_focus = Some(SWITCH_DIALOG_KEY);
                }
            }
            Err(why) => self.status_message = Some(why),
        }
    }

    fn apply_opened(&mut self, opened: OpenedRepository) {
        let stopped_fetch = self.open_pr.fetching.is_some();
        let mut next = self.successor(opened.config.clone());
        next.attach_opened(opened);
        // What was opened on top since stayed there. It lists the repository that is open now.
        if next.home.open {
            next.home_stays();
        }
        if next.settings.open {
            next.settings_stay();
        }
        if let Some(reference) = &next.config.open_pr {
            // The reviewer named the pull request, not the repository:
            // which one was opened for it is said.
            let opened_label = repository_label(&next, &next.config.repo_path);
            next.status_message = Some(format!(
                "Opened {opened_label} for pull request {reference}."
            ));
            next.open_pr.opened_in = Some(opened_label);
        } else if stopped_fetch && next.status_message.is_none() {
            next.status_message = Some("Stopped fetching the previous pull request.".to_string());
        }
        next.open_pull_request_of_config();
        *self = next;
    }

    /// The state of the window for another repository (or none): everything that belongs to
    /// a review as a start has it, and what belongs to the window carried over from `self`.
    ///
    /// `self` is dropped by the caller right after, which ends what its review had running.
    pub(crate) fn successor(&mut self, config: GuiConfig) -> Self {
        // Settings gives way to what was asked for, unless it was opened after that.
        if !self.settings_since_asked() {
            self.close_settings();
        }
        // The theme picker shows a theme that is not chosen yet: it closes as Cancel does.
        if self.theme_picker_open {
            self.cancel_theme_picker();
        }
        self.leave_item(false);
        let mut next = Self::shell(config, self.app_config.clone(), self.theme_registry.clone());
        // A warning of the start (a theme that could not be loaded) was said then.
        next.status_message = None;
        next.config_paths = self.config_paths.clone();
        next.renderer = self.renderer.clone();
        next.theme_spec = self.theme_spec.clone();
        next.fonts_ui = std::mem::take(&mut self.fonts_ui);
        // The settings belong to the window, with what is typed there and the writes on their
        // way.
        next.settings = std::mem::take(&mut self.settings);
        next.patterns_ui.fetcher = self.patterns_ui.fetcher;
        next.open_pr.starter = self.open_pr.starter;
        // How the window is laid out is the reviewer's, not the review's.
        next.nav_open = self.nav_open;
        next.nav_width = self.nav_width;
        next.inspector_open = self.inspector_open;
        next.inspector_width = self.inspector_width;
        next.inspector_tab = self.inspector_tab;
        next.pane_lines = std::mem::take(&mut self.pane_lines);
        next.outline = self.outline.for_another_review();
        next.frame = self.frame.for_another_review();
        // The strip lists the open work of the window. Where the reader was in the review left
        // behind is with its item, and the new one starts with views of its own.
        next.open_items = std::mem::take(&mut self.open_items);
        next.views = self.views_for_new_item();
        next.diff_layout = self.diff_layout;
        next.diff_opts.ignore_whitespace = self.diff_opts.ignore_whitespace;
        next.nav_modifier_held = self.nav_modifier_held;
        next.window_visible = self.window_visible;
        next.window_focused = self.window_focused;
        next.background.set_wait(self.background.waits());
        #[cfg(test)]
        if self.holds_answers() {
            next.hold_answers();
        }
        // Stamps and keys of rows go on counting, so none of the repository left behind
        // names a row of the new one.
        next.rows = self.rows.continued();
        let home_stays = self.covered_since_asked() && self.shows_home();
        // Home, the repositories opened before and the Review Queue belong to the window, not to
        // a review.
        next.home = std::mem::take(&mut self.home);
        next.repositories = std::mem::take(&mut self.repositories);
        next.queue = std::mem::take(&mut self.queue);
        // What was opened after the new review was asked for stays as it is, with what is typed
        // there and the keyboard where it was.
        if home_stays || next.settings.open {
            next.pending_focus = self.pending_focus.take();
        }
        if next.settings.open && !self.trusted.list().is_stopping() {
            next.trusted = std::mem::take(&mut self.trusted);
        }
        if !home_stays {
            // It covered the review left behind: the new one is what shows, with no question
            // or card of the queue's left to come back on the next Home.
            next.home.open = false;
            next.repositories_left();
            next.leave_home_questions();
            next.queue_details_dropped();
        }
        // The notice about an earlier crash is about the app, not the review: it stays, and so
        // does a check that has not answered yet.
        next.crash = std::mem::take(&mut self.crash);
        // So is the updater: a check on its way, a staged release and the window's waker.
        next.updates = std::mem::take(&mut self.updates);
        next.cold_trim = std::mem::take(&mut self.cold_trim);
        if self.workspace.is_some() {
            next.cold_trim.repository_left();
        }
        next.on_its_way = self.on_its_way.take();
        next.repository = std::mem::take(&mut self.repository);
        next.repository.epoch += 1;
        next.repository.confirm = None;
        next.repository.job = None;
        if let Some(waker) = next.repository.waker() {
            next.preview.set_waker(waker);
        }
        next
    }

    /// Whether a handler that writes by an id may act: the frame its element was built in
    /// showed the repository that is open now. When it did not, nothing happens and the
    /// status bar says why (see the module documentation).
    pub(crate) fn acts_on_drawn_repository(&mut self) -> bool {
        if self.repository.epoch == self.repository.drawn_epoch.get() {
            return true;
        }
        self.status_message = Some("Another repository was opened. Try again.".to_string());
        false
    }

    /// The version of a list whose own count starts over with each repository, for
    /// `virtual_rows_version`: Rune keeps the rows of a list that is off the screen, and would
    /// show those of the repository before for a version it knows.
    pub(crate) fn list_version(&self, version: u64) -> (u64, u64) {
        (self.repository.epoch, version)
    }

    /// The view is being built for the repository that is open now.
    pub(crate) fn repository_drawn(&self) {
        self.repository.drawn_epoch.set(self.repository.epoch);
    }

    // ----- The folder picker --------------------------------------------------------------

    /// Waits for any background probe/open job to finish and applies it. For tests that drive
    /// an async `AppState` directly without a `Runtime`.
    #[cfg(test)]
    pub(crate) fn wait_for_repository_open(&mut self) {
        while let Some(job) = self.repository.job.take() {
            match job {
                RepoJob::Probe(rx) => {
                    if let Ok(outcome) = rx.recv() {
                        self.finish_probe(outcome);
                    }
                }
                RepoJob::Open { rx, confirmed } => {
                    if let Ok(outcome) = rx.recv() {
                        self.finish_open(outcome, confirmed);
                    }
                }
            }
        }
    }

    /// Polls any background repository probe/open and shows the folder picker when asked for.
    /// Returns whether anything changed.
    pub(crate) fn poll_repository(&mut self, tx: &mut Tx) -> bool {
        if self.quit_awaits_answer() {
            return false;
        }
        #[cfg(test)]
        if self.holds_answers() {
            let next = self.repository_is_next() && self.takes_answer();
            if next {
                self.wait_for_repository_open();
            }
            return next;
        }
        let mut changed = false;
        let waits = self.repository_waits_for_dialog();
        if let Some(job) = self.repository.job.take_if(|_| !waits) {
            match job {
                RepoJob::Probe(rx) => match rx.try_recv() {
                    Ok(outcome) => {
                        self.finish_probe(outcome);
                        changed = true;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        self.repository.job = Some(RepoJob::Probe(rx));
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        changed = true;
                    }
                },
                RepoJob::Open { rx, confirmed } => match rx.try_recv() {
                    Ok(outcome) => {
                        self.finish_open(outcome, confirmed);
                        changed = true;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        self.repository.job = Some(RepoJob::Open { rx, confirmed });
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        changed = true;
                    }
                },
            }
        }
        let Some(pull_request) = self.repository.pick.take() else {
            return changed;
        };
        let options = FileDialogOptions {
            title: "Open Repository".to_string(),
            // Next to the repository that is open, where the next one often is.
            directory: self
                .workspace
                .as_ref()
                .and_then(|ws| ws.git.workdir().parent())
                .map(Path::to_path_buf),
            ..FileDialogOptions::default()
        };
        tx.open_folder(
            options,
            move |s: &mut AppState, answer: FileDialogResult, _: &mut Tx| {
                s.folder_chosen(answer, pull_request.clone());
            },
        );
        true
    }

    fn folder_chosen(&mut self, answer: FileDialogResult, pull_request: Option<PullRequestRef>) {
        match answer {
            Ok(Some(folder)) => match pull_request {
                Some(reference) => {
                    self.ask(None);
                    self.open_repository_for(folder, reference);
                }
                None => self.open_repository(folder),
            },
            // Cancelled: nothing was asked for.
            Ok(None) => {}
            Err(e) => {
                self.status_message = Some(format!(
                    "The folder picker could not be shown ({e}). Drop the repository's \
                     folder on the window instead."
                ));
            }
        }
    }

    // ----- The File menu ------------------------------------------------------------------

    /// What the File menu shows now.
    pub fn file_menu(&self) -> FileMenu {
        FileMenu {
            can_close: self.can_close_repository(),
            recent: self
                .recent_repositories()
                .iter()
                .map(|r| (r.path.clone(), self.config_paths.display(&r.path)))
                .collect(),
            dialog_open: self.dialog_open(),
        }
    }

    /// Has `hook` put the menu items in the menu bar, now and whenever the File menu changes.
    pub fn set_menu_hook(&mut self, hook: MenuHook) {
        self.repository.menu_hook = Some(hook);
        self.repository.menu_shown = None;
    }

    /// Brings the menu bar up to date when the File menu changed. Cheap when it did not.
    pub(crate) fn sync_menu(&mut self) {
        if self.repository.menu_hook.is_none() {
            return;
        }
        let menu = self.file_menu();
        if self.repository.menu_shown.as_ref() == Some(&menu) {
            return;
        }
        if let Some(hook) = &self.repository.menu_hook {
            hook(menu_items(&menu));
        }
        self.repository.menu_shown = Some(menu);
    }
}

/// The key that opens a repository, as a menu shows it and Rune reads it: `⌘O` on macOS,
/// `Ctrl+Shift+O` elsewhere, where `Ctrl+O` is "jump back".
pub const OPEN_REPOSITORY_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "mod+o"
} else {
    "mod+shift+o"
};

/// The same key as the app's own text names it.
pub const OPEN_REPOSITORY_KEY_LABEL: &str = if cfg!(target_os = "macos") {
    "⌘O"
} else {
    "Ctrl+Shift+O"
};

/// Command palette shortcut label for the current platform.
pub const PALETTE_KEY_LABEL: &str = if cfg!(target_os = "macos") {
    "⌘K"
} else {
    "Ctrl+K"
};

/// Settings shortcut label for the current platform.
pub const SETTINGS_KEY_LABEL: &str = if cfg!(target_os = "macos") {
    "⌘,"
} else {
    "Ctrl+,"
};

/// The key that opens Settings, as a menu shows it and Rune reads it: `⌘,` on macOS,
/// `Ctrl+,` elsewhere.
pub const SETTINGS_SHORTCUT: &str = "mod+comma";

/// Id of the Settings item: in the app menu on macOS, in File elsewhere.
pub const SETTINGS_MENU_ID: &str = if cfg!(target_os = "macos") {
    "app-settings"
} else {
    "file-settings"
};

/// The menu bar's Settings item. On macOS it is the app menu's, right after About, where every
/// Mac app keeps it; Rune drops app-menu items outside macOS, so elsewhere it goes in File,
/// which Linux shows as a global menu and Windows, whose window draws its own title bar, not
/// at all.
/// Picking it does what `⌘,` does from the review: Settings, at General.
fn settings_item(menu: &FileMenu) -> MenuItem<AppState> {
    let mut item = MenuItem::new("Settings…", |s: &mut AppState, _| {
        if !s.dialog_open() {
            s.open_settings();
        }
    })
    .id(SETTINGS_MENU_ID)
    .enabled(!menu.dialog_open);
    if !cfg!(target_os = "macos") {
        item = item.menu("File");
    }
    if let Ok(shortcut) = SETTINGS_SHORTCUT.parse() {
        // The window sees the key first, so `⌘,` still closes Settings when it is open.
        item = item.key_equivalent(shortcut).keys_first();
    }
    item
}

/// The custom items of the menu bar for `menu`: About GlintDiff, the File menu with Open
/// Repository, Open Pull Request, Open Recent (with Clear Recent) and Close Repository, and
/// Settings (`settings_item`). An item that cannot act is disabled, and every item while a
/// dialog is open.
pub fn menu_items(menu: &FileMenu) -> Vec<MenuItem<AppState>> {
    let mut open = MenuItem::new("Open Repository…", |s: &mut AppState, _| {
        if !s.dialog_open() {
            s.choose_repository();
        }
    })
    .id("file-open-repository")
    .menu("File")
    .enabled(!menu.dialog_open);
    if let Ok(shortcut) = OPEN_REPOSITORY_SHORTCUT.parse() {
        // The window sees the key first, so a dialog that is open keeps its keys.
        open = open.key_equivalent(shortcut).keys_first();
    }

    let mut recent: Vec<MenuItem<AppState>> = menu
        .recent
        .iter()
        .enumerate()
        .map(|(index, (path, label))| {
            let path = path.clone();
            MenuItem::with_action(label.clone(), move |s: &mut AppState, _: &mut Tx| {
                if !s.dialog_open() {
                    s.open_recent(&path);
                }
            })
            .id(format!("file-open-recent-{index}"))
        })
        .collect();
    if !recent.is_empty() {
        recent.push(MenuItem::separator());
    }
    recent.push(
        MenuItem::new("Clear Recent", |s: &mut AppState, _| {
            if !s.dialog_open() {
                s.clear_recents();
            }
        })
        .id("file-clear-recent")
        .enabled(menu.has_recent()),
    );

    vec![
        MenuItem::about("About GlintDiff", |s: &mut AppState, _| {
            if !s.dialog_open() {
                s.open_about_modal();
            }
        })
        .enabled(!menu.dialog_open),
        open,
        MenuItem::new("Open Pull Request…", |s: &mut AppState, _| {
            if !s.dialog_open() {
                s.open_pull_request_prompt();
            }
        })
        .id("file-open-pull-request")
        .menu("File")
        .enabled(!menu.dialog_open),
        MenuItem::submenu("Open Recent", recent)
            .id("file-open-recent")
            .menu("File")
            .enabled(menu.has_recent()),
        settings_item(menu),
        MenuItem::separator().menu("File"),
        MenuItem::new("Close Repository", |s: &mut AppState, _| {
            if !s.dialog_open() {
                s.close_repository();
            }
        })
        .id("file-close-repository")
        .menu("File")
        .enabled(menu.can_close && !menu.dialog_open),
    ]
}

/// Keys of the question about unsaved text: `Esc` keeps editing, `Tab` and the arrows move
/// between the two buttons, `Enter` presses the one that is selected, which is "Keep
/// editing" until it is moved.
pub fn switch_confirm_key(s: &mut AppState, e: &KeyEvent) -> bool {
    let Some(pending) = &mut s.repository.confirm else {
        return false;
    };
    match e.key {
        Key::Escape => s.cancel_switch(),
        Key::Tab | Key::Left | Key::Right => pending.discard_selected = !pending.discard_selected,
        Key::Enter => {
            if pending.discard_selected {
                s.confirm_switch();
            } else {
                s.cancel_switch();
            }
        }
        // Nothing else answers: a focused button is answered with `Enter`, as the selection
        // says, and not with `Space`.
        _ => {}
    }
    true
}

/// Element keys for an unsaved-drafts confirmation modal dialog.
pub(crate) struct UnsavedConfirmKeys {
    pub(crate) scrim: &'static str,
    pub(crate) layer: &'static str,
    pub(crate) dialog: &'static str,
    pub(crate) drafts: &'static str,
    pub(crate) discard: &'static str,
    pub(crate) keep: &'static str,
}

/// Mounts a modal confirmation dialog listing unsaved drafts, with a danger discard button on
/// the left and a default-selected "Keep editing" button on the right.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mount_unsaved_confirm_dialog(
    keys: UnsavedConfirmKeys,
    title: &'static str,
    drafts: &[impl std::fmt::Display],
    discard_label: &'static str,
    discard_selected: bool,
    on_discard: impl Fn(&mut AppState, &mut Tx) + 'static,
    on_keep: impl Fn(&mut AppState, &mut Tx) + 'static,
    theme: &GuiTheme,
    kit: &Kit,
    overlays: &mut Vec<El>,
) {
    let scrim = crate::dialog_ui::scrim(keys.scrim, theme);

    let mut lost = col().key(keys.drafts).w_full().gap(3.0);
    for draft in drafts {
        lost = lost.child(
            text(format!("• {draft}"))
                .wrap()
                .font(theme.ui(kit))
                .color(theme.ink),
        );
    }

    let button = |key: &'static str, label: &'static str, selected: bool, danger: bool| {
        let ink = if danger { theme.crit } else { theme.ink };
        row()
            .key(key)
            .role("button")
            .label(label)
            .checked(selected)
            .px(12.0)
            .py(5.0)
            .radius(5.0)
            .fill(theme.panel)
            .border(
                if selected { 2.0 } else { 1.0 },
                if selected {
                    theme.border_focus
                } else {
                    theme.border
                },
            )
            .child(text(label).font(theme.small(kit)).color(ink))
    };

    let dialog = col()
        .key(keys.dialog)
        .role("dialog")
        .label(title)
        .w(520.0)
        .radius(9.0)
        .padding(16.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.warn)
        .child(text(title).font(theme.ui_semibold(kit)).color(theme.ink))
        .child(
            text("This is not saved and will be lost:")
                .font(theme.ui(kit))
                .color(theme.muted),
        )
        .child(lost)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .pt(4.0)
                .child(el().grow(1.0))
                .child(
                    button(keys.discard, discard_label, discard_selected, true)
                        .on_press(on_discard),
                )
                .child(
                    button(keys.keep, "Keep editing", !discard_selected, false).on_press(on_keep),
                ),
        );

    let layer = col()
        .key(keys.layer)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(120.0)
        .items_center()
        .child(crate::dialog_ui::modal_trap(dialog, keys.dialog));

    overlays.push(scrim);
    overlays.push(layer);
}

/// Mounts the question about unsaved text when a switch waits for its answer.
pub fn mount_switch_confirm(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(pending) = &s.repository.confirm else {
        return;
    };

    mount_unsaved_confirm_dialog(
        UnsavedConfirmKeys {
            scrim: "switch-repository-scrim",
            layer: "switch-repository-layer",
            dialog: SWITCH_DIALOG_KEY,
            drafts: "switch-repository-drafts",
            discard: SWITCH_DISCARD_KEY,
            keep: SWITCH_KEEP_KEY,
        },
        pending.title(),
        pending.drafts(),
        pending.discard_label(),
        pending.discard_selected,
        |st: &mut AppState, _: &mut Tx| st.confirm_switch(),
        |st: &mut AppState, _: &mut Tx| st.cancel_switch(),
        theme,
        kit,
        overlays,
    );
}
