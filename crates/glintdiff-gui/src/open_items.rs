//! The work that is open: what the strip on the left lists, what each item remembers, and going
//! from one to another.
//!
//! **One review is loaded at a time.** The review on screen is the active item, and everything
//! that belongs to it is in [`AppState`]. The other items are a name, what it takes to open
//! them again and a [`ReviewPlace`]: a tab, two places in a file and what each view remembers,
//! which are paths and numbers, never a file, a diff or a list of changes. An item more
//! therefore costs next to no memory.
//!
//! **An item follows the review, not the other way round.** Whatever changes the review on
//! screen (the switcher, a comparison, a pull request, a folder dropped
//! on the window, `--pr`) goes through the same two moments: [`AppState::leave_item`] while the
//! review left behind is still there, and [`AppState::follow_review`] once the new one is. So
//! nothing that opens a review has to know the strip, and a review that is opened again some
//! other way comes back to where it was as well.
//!
//! The list lives as long as the window. It is not stored: a start begins with an empty strip.

use std::path::{Path, PathBuf};

use glintdiff_core::git::{DiffTarget, RepoContext};
use glintdiff_core::history::CommitLogQuery;
use glintdiff_core::pull_request::PullRequestKey;
use glintdiff_core::refs::{BrowseRef, WorktreeInfo, review_name, told_apart_by};
use glintdiff_core::review_queue::{Known, QueueRow};
use glintdiff_core::review_scope::RangePart;
use glintdiff_core::store::FilesDone;
use glintdiff_core::workspace_view::{TreeFilters, WorkspaceViews};

use crate::code_ui::CodePlace;
use crate::commits_ui::ListCursor;
use crate::file_time::TreePlace;
use crate::frame_ui::{TabKeyboard, WindowTab, nav_scope_of, shortcut};
use crate::history_ui::{CommitFile, Folds};
use crate::places::MainPlace;
use crate::strip_ui::{OpenKind, OpenTitle};
use crate::worker::AfterReload;
use crate::{AppState, MainViewMode, PaletteAction, WorkspaceView};

/// Where the reader was in a review that is not on screen.
#[derive(Clone, Debug)]
pub(crate) struct ReviewPlace {
    pub(crate) tab: WindowTab,
    /// What Changes and Code remember: the side panel's tab and the navigator.
    pub(crate) views: WorkspaceViews,
    pub(crate) changes: Option<MainPlace>,
    pub(crate) code: Option<MainPlace>,
    /// What Code showed beside its file: the search in its list.
    pub(crate) page: CodePlace,
    /// The commit's diff that was in the pane, and the list it was chosen from.
    pub(crate) commits: Option<MainPlace>,
    /// What its lists of files were filtered by.
    pub(crate) filters: TreeFilters,
    pub(crate) history: HistoryPlace,
    /// The side of Code that shows when the reader goes there from the Overview.
    pub(crate) side: Option<WindowTab>,
    /// How far the Overview was scrolled.
    pub(crate) overview: f32,
    /// The pane each tab had the keyboard in.
    pub(crate) keyboard: TabKeyboard,
}

/// Where the list of commits was: what it was filtered by, the row the cursor was on, what was
/// folded away and the commit that was open.
#[derive(Clone, Debug, Default)]
pub(crate) struct HistoryPlace {
    /// The commits of every branch were listed instead.
    pub(crate) all_branches: bool,
    pub(crate) query: CommitLogQuery,
    /// What the filter field held, applied or not.
    pub(crate) filter: String,
    pub(crate) cursor: ListCursor,
    pub(crate) cursor_at: usize,
    pub(crate) commit: Option<CommitPlace>,
    pub(crate) before_open: bool,
    pub(crate) files_folded: bool,
    pub(crate) every_file: bool,
    pub(crate) folds: Folds,
    pub(crate) message_open: bool,
}

/// Where a commit was read: the row of the cursor, and the row at the top of the pane by its
/// key with how far the pane was scrolled into it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CommitPlace {
    pub(crate) oid: String,
    pub(crate) cursor: usize,
    pub(crate) top: Option<(String, f64)>,
    /// Which of its files comes into the pane with it.
    pub(crate) file: CommitFile,
}

impl CommitPlace {
    /// The commit `oid` with `file`, its message at the top.
    pub(crate) fn of(oid: String, file: CommitFile) -> Self {
        Self {
            oid,
            cursor: 0,
            top: None,
            file,
        }
    }
}

/// One piece of open work.
///
/// The work checked out in a working tree is one item, whichever part of it is compared. A
/// review that is read from Git (a pull request, a comparison) is one item under its name
/// within the repository, and any worktree of the repository can show it.
#[derive(Clone, Debug)]
pub struct OpenItem {
    pub id: u64,
    pub title: OpenTitle,
    /// What tells it from another item that reads the same, if there is one: the folder
    /// (`in archive`), or what of the repository it is (`worktree wt-2`)
    /// ([`AppState::items_changed`]).
    pub apart: Option<String>,
    /// The working tree it is opened from, as it was opened and with its links resolved.
    workdir: PathBuf,
    tree: PathBuf,
    /// The repository, which its worktrees share: its common Git directory, resolved.
    repository: PathBuf,
    /// The name of the review ([`RepoContext::branch_name`]).
    review: String,
    target: DiffTarget,
    cli_base: Option<String>,
    /// How far it had come when it was left. [`AppState::item_status`] has it for every item,
    /// the one on screen too.
    status: ItemStatus,
    /// Where the reader was. `None` for the active item, and for one that was never left.
    place: Option<ReviewPlace>,
    /// Of the files at a commit: the item they were opened from last, which is where the way
    /// back leads, and the base that one compares with.
    opened_from: Option<u64>,
    base: Option<String>,
}

/// The files at a commit that were asked for. They go with what is on its way
/// ([`crate::on_its_way::OnItsWay`]), so nothing is left of them when they do not come.
#[derive(Clone, Debug)]
pub(crate) struct FilesAsked {
    target: DiffTarget,
    /// The file the reader was in, and whether it was asked for in the version of it that is
    /// there: then it shows also where these files are open already, at another one.
    place: Option<TreePlace>,
    of_place: bool,
    from: Option<u64>,
    base: String,
}

/// How far the review of an item has come, and whether it needs the reviewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ItemStatus {
    /// How many of its files are reviewed, and how many it has.
    pub reviewed: usize,
    pub total: usize,
    /// An agent waits for the reviewer there.
    pub waiting: bool,
}

impl ItemStatus {
    /// How far the review has come, from 0 to 1. Without a file there is nothing to do.
    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        self.reviewed as f32 / self.total as f32
    }

    /// How many of its files are done, for the words about it.
    pub fn files_done(&self) -> FilesDone {
        FilesDone::Reviewed {
            reviewed: self.reviewed as u64,
            total: self.total as u64,
        }
    }

    /// The status in words, each after a comma, to follow the item's name.
    pub fn spoken(&self) -> String {
        let mut words = String::new();
        if let Some(done) = self.files_done().text() {
            words.push_str(&format!(", {done}"));
        }
        if self.waiting {
            words.push_str(", an agent waits for your answer");
        }
        words
    }
}

impl OpenItem {
    /// Whether it is the review `context` of `target`, opened in `tree` of `repository`.
    fn is_review(
        &self,
        target: &DiffTarget,
        context: &RepoContext,
        tree: &Path,
        repository: &Path,
    ) -> bool {
        match (self.target.is_checked_out(), target.is_checked_out()) {
            (true, true) => self.tree == tree,
            (false, false) => self.repository == repository && self.review == context.branch_name,
            _ => false,
        }
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// The whole of it in words: what it is, and where, when something else reads the same.
    pub fn spoken(&self) -> String {
        let title = self.title.spoken();
        match &self.apart {
            Some(apart) => format!("{title}, {apart}"),
            None => title,
        }
    }

    /// The folder it is told apart by: the working tree of what is checked out, else that of the
    /// repository, whichever of its worktrees it was opened from.
    fn folder_path(&self) -> &Path {
        if self.target.is_checked_out() {
            return &self.tree;
        }
        match self.repository.parent() {
            Some(folder) if self.repository.ends_with(".git") => folder,
            _ => &self.repository,
        }
    }

    /// What tells it from those of `items` that read the same: the folder where that is another
    /// one, and of two reviews that one repository has under a name (the branch of a worktree and
    /// the same branch compared by itself) what each was made from.
    fn told_apart(&self, items: &[Self], home: Option<&str>) -> Option<String> {
        let alike =
            || (items.iter()).filter(|other| self.id != other.id && self.title == other.title);
        let others: Vec<String> = alike().map(Self::folder_text).collect();
        let folder = telling_part(&self.folder_text(), &others, home)
            // Its name says it already.
            .filter(|folder| *folder != self.title.repository)
            .map(|folder| format!("in {folder}"));
        let beside = alike()
            .any(|other| !self.target.is_checked_out() && self.repository == other.repository);
        let made_from = beside.then(|| told_apart_by(&self.review)).flatten();
        let words: Vec<String> = folder.into_iter().chain(made_from).collect();
        (!words.is_empty()).then(|| words.join(", "))
    }

    fn folder_text(&self) -> String {
        self.folder_path().to_string_lossy().into_owned()
    }
}

/// The names in `path`, from the outermost folder to the innermost. A drive or a server of Windows
/// is the first of them. It goes by the text, so it reads a path of any system the same on
/// every one.
fn path_parts(path: &str) -> Vec<&str> {
    if !is_windows_path(path) {
        return path.split('/').filter(|part| !part.is_empty()).collect();
    }
    // Without the `\\?\` a resolved path starts with, and its `UNC` before a server.
    let (path, verbatim) = match path.strip_prefix(r"\\?\") {
        Some(rest) => (rest, true),
        None => (path, false),
    };
    let path = path
        .strip_prefix(r"UNC\")
        .filter(|_| verbatim)
        .unwrap_or(path);
    let parts = path.split(['\\', '/']);
    parts.filter(|part| !part.is_empty()).collect()
}

/// Whether `path` starts with a drive (`C:`) or a server (`\\server`).
fn is_windows_path(path: &str) -> bool {
    let start = path.as_bytes();
    path.starts_with(r"\\") || start.len() > 1 && start[0].is_ascii_alphabetic() && start[1] == b':'
}

/// The shortest part of the path `folder` that none of `others` has at its place, seen from the
/// end: `work` of `work/shop` beside `archive/shop`. The home folder is `~`, so nobody's name is
/// in it. `None` without others.
fn telling_part(folder: &str, others: &[String], home: Option<&str>) -> Option<String> {
    let home = home.map(path_parts).filter(|home| !home.is_empty());
    let parts = |path| {
        let mut parts = path_parts(path);
        if let Some(home) = home.as_ref().filter(|home| parts.starts_with(home)) {
            parts.splice(..home.len(), ["~"]);
        }
        parts
    };
    let own = parts(folder);
    let mut others: Vec<Vec<&str>> = others.iter().map(|other| parts(other)).collect();
    others.retain(|other| *other != own);
    if others.is_empty() {
        return None;
    }
    // How many parts each has in common with this one, from the end.
    let common = |other: &Vec<&str>| {
        let pairs = own.iter().rev().zip(other.iter().rev());
        pairs.take_while(|(a, b)| a == b).count()
    };
    let (least, most) = (
        others.iter().map(common).min()?,
        others.iter().map(common).max()?,
    );
    let end = own.len() - least;
    let start = own.len().saturating_sub(most + 1);
    let part = own.get(start..end).filter(|part| !part.is_empty());
    // One of them is the end of another: its whole path is what there is to say.
    let separator = if is_windows_path(folder) { r"\" } else { "/" };
    Some(part.unwrap_or(&own).join(separator))
}

/// The items of the strip, in the order they were opened.
#[derive(Default)]
pub struct OpenItems {
    items: Vec<OpenItem>,
    active: Option<u64>,
    last_id: u64,
    /// The active item was not in the strip before this review was opened.
    new: Option<u64>,
    /// Where the reader was in the item that is being opened, until its tab shows
    /// ([`AppState::show_arriving_item`]).
    arriving: Option<ReviewPlace>,
    /// Counts the changes to which items there are and what they are called.
    version: u64,
}

impl OpenItems {
    pub fn items(&self) -> &[OpenItem] {
        &self.items
    }

    /// The item on screen, or under Home while it covers the review.
    pub fn active(&self) -> Option<u64> {
        self.active
    }

    pub fn get(&self, id: u64) -> Option<&OpenItem> {
        self.items.iter().find(|item| item.id == id)
    }

    /// Another number after every change to which items there are and what they are called.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The item of the work checked out in the working tree at `path`, a path whose links are
    /// resolved.
    pub(crate) fn of_worktree(&self, path: &Path) -> Option<u64> {
        self.items
            .iter()
            .find(|item| {
                // The path is written with its links or without them.
                item.target.is_checked_out() && (item.tree == path || item.workdir == path)
            })
            .map(|item| item.id)
    }

    fn active_mut(&mut self) -> Option<&mut OpenItem> {
        let id = self.active?;
        self.items.iter_mut().find(|item| item.id == id)
    }
}

/// What it takes to open an item again, handed to the thread that opens its repository.
#[derive(Clone, Debug)]
pub(crate) struct ItemTarget {
    pub(crate) target: DiffTarget,
    pub(crate) cli_base: Option<String>,
}

impl AppState {
    // ----- Following the review -----------------------------------------------------------

    /// The review on screen is about to be replaced: where the reader is in it is put aside.
    /// Called while everything of it is still there. An item that is being closed goes away
    /// instead, and so does one that was only on the way to a pull request.
    pub(crate) fn leave_item(&mut self, for_pull_request: bool) {
        self.keep_asked_part();
        let Some(id) = self.open_items.active.take() else {
            return;
        };
        self.open_items.new = None;
        let asked = self.on_its_way.as_ref();
        let passed = asked.is_some_and(|asked| asked.passes == Some(id)) && for_pull_request;
        let closed = asked.is_some_and(|asked| asked.closes == Some(id));
        if passed || closed {
            self.open_items.items.retain(|item| item.id != id);
            self.items_changed();
            return;
        }
        let status = ItemStatus {
            // An agent of it is stopped with the review: nothing waits there any more.
            waiting: false,
            ..self.status_on_screen()
        };
        // Before its changes are listed there is nothing to count.
        let listed = self.changes_are_listed();
        let place = self.review_place();
        if let Some(item) = self.open_items.items.iter_mut().find(|item| item.id == id) {
            item.place = Some(place);
            if listed {
                item.status = status;
            }
        }
    }

    /// The part of the review that was asked for last is where the reader is in it, also when
    /// they leave before it shows: the item comes back with it. Called before another review
    /// takes its place in `config.target`.
    pub(crate) fn keep_asked_part(&mut self) {
        let asked = &self.config.target;
        if let Some(item) = self.open_items.active_mut()
            && item.target.same_review(asked)
        {
            item.target.clone_from(asked);
        }
    }

    /// The part `review`, of the repository that is open, was left at: all of it when it is not
    /// among the open items.
    pub(crate) fn part_left_at(&self, review: &DiffTarget) -> RangePart {
        let items = &self.open_items;
        let here = items.active.and_then(|id| items.get(id));
        let left = here.and_then(|here| {
            let mut of_repository = items
                .items
                .iter()
                .filter(|item| item.repository == here.repository);
            of_repository.find(|item| item.target.same_review(review))
        });
        left.map_or(RangePart::All, |item| {
            if self.config.target.same_review(review) {
                self.config.target.range_part()
            } else {
                item.target.range_part()
            }
        })
    }

    /// Where the reader is in the review on screen.
    fn review_place(&mut self) -> ReviewPlace {
        let tab = self.tab();
        self.remember_view_state();
        ReviewPlace {
            tab,
            views: self.views.clone(),
            changes: self.frame.changes_place.clone(),
            code: self.code_place_kept(),
            page: self.code_page_place(),
            commits: self.frame.commits_place.clone(),
            filters: self.tree_filters.clone(),
            history: self.history_place(),
            side: Some(self.code_side()),
            overview: self.frame.overview_offset(),
            keyboard: self.frame.keyboard,
        }
    }

    /// Where Code was left, or the file it opens once the files of its tree are listed.
    pub(crate) fn code_place_kept(&self) -> Option<MainPlace> {
        let waiting = || {
            let (path, line) = self.pending_repo_handoff.clone()?;
            Some(MainPlace::in_source(path, line))
        };
        self.frame.code_place.clone().or_else(waiting)
    }

    /// The places of the review on screen as they are kept now. Reading them keeps nothing: a
    /// place that was not kept when its tab was left is missing here too.
    #[cfg(test)]
    pub(crate) fn places_now(
        &self,
    ) -> (
        Option<MainPlace>,
        Option<MainPlace>,
        Option<MainPlace>,
        HistoryPlace,
    ) {
        let of = |tab: WindowTab, kept: &Option<MainPlace>| {
            let shown = (self.tab() == tab).then(|| self.main_place()).flatten();
            shown.or_else(|| kept.clone())
        };
        (
            of(WindowTab::Changes, &self.frame.changes_place),
            of(WindowTab::Code, &self.code_place_kept()),
            of(WindowTab::History, &self.frame.commits_place),
            self.history_place(),
        )
    }

    /// The review on screen is `self.workspace` now: its item becomes the active one, new at
    /// the end of the strip when it was not open. What was put aside when it was left is kept
    /// for [`Self::show_arriving_item`]. While the review stays the same this only brings the item's name
    /// and target up to date.
    pub(crate) fn follow_review(&mut self) {
        let (Some(ws), Some(title)) = (&self.workspace, self.open_title()) else {
            return;
        };
        let target = ws.target.clone();
        let context = &ws.context;
        let workdir = ws.git.workdir();
        let known = self.open_items.active_mut().filter(|item| {
            item.workdir == workdir
                && item.target.same_review(&target)
                && (target.is_checked_out() || item.review == context.branch_name)
        });
        if let Some(item) = known {
            let renamed = item.title != title;
            item.title = title;
            item.review.clone_from(&context.branch_name);
            item.target = target;
            // Another base can have been chosen since.
            item.cli_base.clone_from(&self.config.cli_base);
            if renamed {
                self.items_changed();
            }
            return;
        }
        // A path that cannot be resolved is compared as it is written.
        let resolved = |path: &Path| {
            glintdiff_core::paths::resolved(path).unwrap_or_else(|_| path.to_path_buf())
        };
        let (tree, repository) = (resolved(workdir), resolved(&context.git_common_dir));
        let open = self
            .open_items
            .items
            .iter()
            .position(|item| item.is_review(&target, context, &tree, &repository));
        let mut item = OpenItem {
            id: self.open_items.last_id + 1,
            title,
            apart: None,
            workdir: workdir.to_path_buf(),
            tree,
            repository,
            review: context.branch_name.clone(),
            target,
            cli_base: self.config.cli_base.clone(),
            status: ItemStatus::default(),
            place: None,
            opened_from: None,
            base: None,
        };
        if let Some(asked) = self.files_asked()
            && asked.target == item.target
        {
            item.opened_from = asked.from;
            item.base = Some(asked.base.clone());
        }
        let items = &mut self.open_items;
        items.active = Some(item.id);
        match open {
            Some(at) => {
                let before = &mut items.items[at];
                item.id = before.id;
                item.status = before.status;
                item.opened_from = item.opened_from.or(before.opened_from);
                item.base = item.base.or_else(|| before.base.take());
                items.active = Some(item.id);
                items.arriving = before.place.take();
                *before = item;
            }
            None => {
                items.last_id = item.id;
                items.new = Some(item.id);
                items.arriving = None;
                items.items.push(item);
            }
        }
        self.items_changed();
    }

    /// Which items there are, or what one is called, has changed.
    fn items_changed(&mut self) {
        self.open_items.version += 1;
        let items = &self.open_items.items;
        let home = self.config_paths.home().map(Path::to_string_lossy);
        let told = |item: &OpenItem| item.told_apart(items, home.as_deref());
        let apart: Vec<Option<String>> = items.iter().map(told).collect();
        for (item, apart) in self.open_items.items.iter_mut().zip(apart) {
            item.apart = apart;
        }
    }

    /// How far `item` has come: what the review on screen says for the active one, and what it
    /// had come to when it was left for the others.
    pub fn item_status(&self, item: &OpenItem) -> ItemStatus {
        if self.open_items.active != Some(item.id) {
            return item.status;
        }
        let on_screen = self.status_on_screen();
        if self.changes_are_listed() {
            on_screen
        } else {
            // It is opened again: until its changes are listed it says what it said before.
            ItemStatus {
                waiting: on_screen.waiting,
                ..item.status
            }
        }
    }

    /// How far the review of what is checked out in `worktree` has come, when it is open.
    ///
    /// Home and the switcher list reviews by what is stored of them, which is not what a review
    /// counts: a file that changed since it was marked is marked still. Of a review that is open
    /// they say what its item says, so that one review never shows two numbers.
    pub(crate) fn worktree_files_done(&self, worktree: &WorktreeInfo) -> Option<FilesDone> {
        let id = self.open_items.of_worktree(worktree.path.as_deref()?)?;
        let item = self.open_items.get(id)?;
        // Another branch or commit was checked out since: the item is still about the one before.
        let same = match &worktree.head_branch {
            Some(branch) => *branch == item.review,
            None => review_name(None, worktree.head_oid.as_deref()) == item.review,
        };
        same.then(|| self.item_status(item).files_done())
    }

    /// [`Self::worktree_files_done`] for the pull request of a row of the Review Queue.
    pub(crate) fn pull_request_files_done(&self, row: &QueueRow) -> Option<FilesDone> {
        let Known::Known(local) = &row.local else {
            return None;
        };
        let (repository, remote) = (local.repository.as_ref()?, local.remote.as_ref()?);
        let review = PullRequestKey::new(remote, row.item.key.number).ok()?;
        self.open_items
            .items
            .iter()
            .find(|item| {
                item.repository == *repository
                    && PullRequestKey::from_target(&item.target).as_ref() == Some(&review)
            })
            .map(|item| self.item_status(item).files_done())
    }

    /// Another value whenever a list has to say something else about the open items: which they
    /// are, or how far one has come.
    pub(crate) fn open_items_stamp(&self) -> (u64, Vec<ItemStatus>) {
        let items = self.open_items.items.iter();
        (
            self.open_items.version,
            items.map(|item| self.item_status(item)).collect(),
        )
    }

    fn status_on_screen(&self) -> ItemStatus {
        ItemStatus {
            reviewed: self.summary.reviewed_files,
            total: self.summary.total_files,
            waiting: self.code_assistant.waiting_permission().is_some(),
        }
    }

    /// The repository was only opened for a pull request of it, which is being fetched. A
    /// branch that was open already stays.
    pub(crate) fn item_is_passing(&mut self) {
        self.on_its_way.get_or_insert_default().passes = self.open_items.new;
    }

    // ----- Coming back --------------------------------------------------------------------

    /// The item that is being opened comes on screen: the tab it was left on, before any of its
    /// files. Every place it was left at goes to the frame at once and stays there until its
    /// tab shows it, so the reader can go to any tab, or leave again, without waiting for the
    /// changes to be listed. A review that is new here starts at its changes, with the side
    /// panel the reader had. The worker has to run: Commits asks it for them at once.
    pub(crate) fn show_arriving_item(&mut self) {
        let mut arriving = self.open_items.arriving.take();
        let asked = self.files_asked().cloned();
        let asked = asked.filter(|asked| asked.target == self.config.target);
        let asked = asked.filter(|asked| arriving.is_none() || asked.of_place);
        if let Some(place) = arriving.as_mut().filter(|_| asked.is_some()) {
            // One of its files was asked for: it takes the place of the one it was left at.
            place.code = None;
            place.tab = WindowTab::Code;
            place.views.set_active(WorkspaceView::Repo);
        }
        self.views = match &arriving {
            Some(place) => place.views.clone(),
            None => self.views_for_new_item(),
        };
        // A pull request opened from Home starts at what it is about.
        if arriving.is_none() && self.shows_row_being_opened() {
            self.frame.overview = true;
        }
        self.nav_scope = nav_scope_of(self.view());
        self.main_view_mode = match self.view() {
            WorkspaceView::Review => MainViewMode::Diff,
            WorkspaceView::Repo => MainViewMode::Source,
        };
        self.restore_view_state();
        let page = arriving.as_ref().map(|place| place.page.clone());
        self.restore_code_page(page.unwrap_or_default());
        let filters = arriving.as_ref().map(|place| place.filters.clone());
        self.restore_list_filters(filters.unwrap_or_default());
        if let Some(place) = arriving {
            self.frame.changes_place = place.changes;
            self.frame.code_place = place.code;
            self.frame.commits_place = place.commits;
            self.frame.side = place.side;
            self.keep_history_place(place.history);
            self.frame.overview_again = Some(place.overview);
            self.frame.keyboard = place.keyboard;
            self.frame.overview = place.tab == WindowTab::Overview;
            if place.tab == WindowTab::History {
                self.enter_history();
            }
        }
        if let Some(asked) = asked {
            self.open_in_tree(asked.place);
        }
        self.nav_rows_changed();
        self.keyboard_to_kept_pane();
    }

    /// The views of a review nobody has been in yet. Which tab the side panel shows is the
    /// reader's habit, so it is the one thing taken over.
    pub(crate) fn views_for_new_item(&self) -> WorkspaceViews {
        let mut views = WorkspaceViews::new();
        for view in [WorkspaceView::Review, WorkspaceView::Repo] {
            views.memory_of_mut(view).inspector_tab = self.views.memory_of(view).inspector_tab;
        }
        if self.is_read_only_browse() {
            // There is no review to start at.
            views.set_active(WorkspaceView::Repo);
        }
        views
    }

    /// The changes of the review on screen are listed, or cannot be: the tab that shows by now
    /// gets its file, line and scroll position back. A review that is new here shows its first
    /// file.
    pub(crate) fn arrive(&mut self) {
        let line =
            |place: &Option<MainPlace>| place.as_ref().map(|p| (p.path.clone(), p.line.max(1)));
        match self.tab() {
            // Commits has shown its place since it came on screen.
            WindowTab::Overview | WindowTab::History => {}
            WindowTab::Changes => match line(&self.frame.code_place) {
                Some((path, _)) if self.frame.changes_place.is_none() => {
                    self.return_to_changes(Some(path), None);
                }
                _ => self.show_changes_place_again(),
            },
            WindowTab::Code => self.return_to_code(line(&self.frame.changes_place), None),
        }
    }

    // ----- Going to an item ---------------------------------------------------------------

    /// What is checked out in the working tree the review on screen is read from, as its item
    /// was left: `None` when that is what shows.
    pub(crate) fn checked_out_here(&self) -> Option<ItemTarget> {
        let active = self.open_items.get(self.open_items.active?)?;
        if active.target.is_checked_out() && !self.is_switching_review() {
            return None;
        }
        let there = self.checked_out_at(&active.tree);
        Some(there.unwrap_or_else(|| ItemTarget {
            target: DiffTarget::default(),
            cli_base: None,
        }))
    }

    /// The same of the working tree at `path`: `None` when it has no item.
    pub(crate) fn checked_out_at(&self, path: &Path) -> Option<ItemTarget> {
        let item = self.open_items.get(self.open_items.of_worktree(path)?)?;
        Some(ItemTarget {
            target: item.target.clone(),
            cli_base: item.cli_base.clone(),
        })
    }

    /// Shows the item `id`: back from Home when it is the one open, else its review in place of
    /// the one on screen. Asks first when text would be lost.
    pub fn switch_to_item(&mut self, id: u64) {
        self.go_to_item(id, None);
    }

    /// `closes` is the item that is closed by going to `id`.
    fn go_to_item(&mut self, id: u64, closes: Option<u64>) {
        if self.switch_awaits_answer() || self.quit_awaits_answer() {
            return;
        }
        let Some(item) = self.open_items.get(id).cloned() else {
            return;
        };
        let stopped = self.is_opening_repository();
        // Asked for once more, it still takes the place of the item that is being closed.
        let again = self.asked_for_item(id).and_then(|asked| asked.closes);
        self.ask(closes.or(again));
        if let Some(asked) = &mut self.on_its_way {
            asked.item = Some(id);
        }
        if self.open_items.active == Some(id) && !self.is_switching_review() {
            // It never left the screen, and what was on its way in its place does not come.
            if stopped {
                self.status_message = None;
            }
            self.close_home();
            return;
        }
        let again = ItemTarget {
            target: item.target,
            cli_base: item.cli_base,
        };
        // Another review of the repository that is open needs no other worker.
        let checked_out = again.target.is_checked_out();
        let same_repository = self
            .open_items
            .active
            .and_then(|active| self.open_items.get(active))
            .is_some_and(|open| {
                if checked_out {
                    open.tree == item.tree
                } else {
                    open.repository == item.repository
                }
            });
        if same_repository {
            if checked_out {
                self.config.cli_base = again.cli_base;
            }
            self.request_target_switch_with(again.target, AfterReload::Switched);
        } else {
            self.open_item_repository(item.workdir, again);
        }
    }

    // ----- The files at a commit ----------------------------------------------------------

    /// Opens the files of the repository as `browse` has them, an item of its own beside the
    /// review, which stays open; read-only, with nothing checked out. Asks first when text
    /// would be lost. They open at the file and line the reader is at, or where they were left.
    pub fn request_browse(&mut self, browse: BrowseRef) {
        self.open_files_at(browse, false);
    }

    /// [`Self::request_browse`] for the very version of the file that is on screen: it shows
    /// there, also when these files are open at another one.
    pub(crate) fn browse_version(&mut self, browse: BrowseRef) {
        self.open_files_at(browse, true);
    }

    fn open_files_at(&mut self, browse: BrowseRef, of_place: bool) {
        if self.switch_awaits_answer() || self.quit_awaits_answer() {
            return;
        }
        let shown = self.browse_ref().filter(|_| !self.is_switching_review());
        if shown.is_some_and(|shown| shown.rev == browse.rev) {
            self.show_tab(WindowTab::Code, None);
            self.status_message = Some("These are the files of that commit.".to_string());
            return;
        }
        let target = browse.review_target();
        // The way back leads to a review, also from files that were opened from other files.
        let from = match self.is_read_only_browse() {
            true => self.item_beside_files(),
            false => self.open_items.active,
        };
        let asked = FilesAsked {
            target: target.clone(),
            place: self.place_in_tree(&browse.rev),
            of_place,
            from,
            base: self.review_base(),
        };
        self.ask_for_target(&target);
        self.on_its_way.get_or_insert_default().files = Some(asked);
        self.request_target_switch_with(target, AfterReload::Switched);
    }

    /// The files at a commit that are on their way, or have just come.
    fn files_asked(&self) -> Option<&FilesAsked> {
        self.on_its_way.as_ref()?.files.as_ref()
    }

    /// From the files at a commit to the item they were opened from, or to what is checked out
    /// when that was closed since. They stay in the strip.
    pub(crate) fn leave_files_at_commit(&mut self) {
        match self.item_beside_files() {
            Some(item) => self.switch_to_item(item),
            None => self.request_target_switch(DiffTarget::default()),
        }
    }

    /// The item the files on screen were opened from, while it is open.
    pub(crate) fn item_beside_files(&self) -> Option<u64> {
        let from = self.open_items.get(self.open_items.active?)?.opened_from?;
        self.open_items.get(from).map(|item| item.id)
    }

    /// The base the review they were opened from compares with.
    pub(crate) fn base_beside_files(&self) -> Option<String> {
        self.open_items.get(self.open_items.active?)?.base.clone()
    }

    /// A worktree on Home: what is checked out in the working tree at `path`. Its item when it is
    /// open already, else its repository as a new one.
    pub(crate) fn open_worktree_from_home(&mut self, path: &Path) {
        let on_screen = self
            .open_items
            .active
            .and_then(|id| self.open_items.get(id));
        if let Some(item) = self.open_items.of_worktree(path) {
            self.switch_to_item(item);
        } else if on_screen.is_some_and(|item| item.tree == path) {
            // A pull request or a comparison read from this repository is on screen.
            self.request_target_switch(DiffTarget::default());
        } else {
            self.open_recent(path);
        }
    }

    /// `⌘1`–`⌘9`: the item at `place` of the strip, counted from one.
    pub fn switch_to_item_at(&mut self, place: usize) {
        let item = place
            .checked_sub(1)
            .and_then(|at| self.open_items.items.get(at));
        match item.map(|item| item.id) {
            Some(id) => self.switch_to_item(id),
            None => {
                self.status_message = Some(match self.open_items.items.len() {
                    0 => "Nothing is open yet.".to_string(),
                    1 => "One item is open.".to_string(),
                    n => format!("{n} items are open."),
                });
            }
        }
    }

    /// The item that shows, or `None` while Home covers it.
    pub(crate) fn item_on_screen(&self) -> Option<u64> {
        self.open_items.active.filter(|_| !self.covers_review())
    }

    /// The commands of the palette that show and close the open items.
    pub(crate) fn item_palette_entries(&self) -> Vec<(String, Option<String>, PaletteAction)> {
        let items = self.open_items.items();
        let on_screen = self.item_on_screen();
        let show = items
            .iter()
            .enumerate()
            .filter(|(_, item)| on_screen != Some(item.id))
            .map(|(at, item)| {
                let key = (at < 9).then(|| shortcut(&(at + 1).to_string()));
                let label = format!("Switch to {}", item.spoken());
                (label, key, PaletteAction::SwitchToItem(item.id))
            });
        let close = items.iter().map(|item| {
            let label = format!("Close {}", item.spoken());
            (label, None, PaletteAction::CloseItem(item.id))
        });
        show.chain(close).collect()
    }

    // ----- Closing an item ----------------------------------------------------------------

    /// Takes an item out of the strip. Nothing else happens to it: its review, comments and
    /// branch stay as they are. When it is the one on screen, the item beside it shows, or Home
    /// after the last one.
    pub fn close_item(&mut self, id: u64) {
        if self.switch_awaits_answer() || self.quit_awaits_answer() {
            return;
        }
        let items = &mut self.open_items.items;
        let Some(at) = items.iter().position(|item| item.id == id) else {
            return;
        };
        let active = self.open_items.active;
        if active != Some(id) {
            items.remove(at);
            self.items_changed();
            if let Some(closes) = self.asked_for_item(id).map(|asked| asked.closes) {
                self.call_off_item();
                // It was to take the place of the item on screen: another one does.
                if let Some(active) = active.filter(|active| closes == Some(*active)) {
                    self.close_item(active);
                }
            }
            return;
        }
        // Another one is on its way already: it is the one that takes its place.
        let next = self.on_its_way.as_ref().and_then(|asked| asked.item);
        let next = next.filter(|next| *next != id && self.asked_for_item(*next).is_some());
        if let Some(next) = next {
            self.go_to_item(next, Some(id));
            return;
        }
        let items = &self.open_items.items;
        let beside = items
            .get(at + 1)
            .or_else(|| at.checked_sub(1).map(|at| &items[at]));
        match beside.map(|item| item.id) {
            Some(beside) => self.go_to_item(beside, Some(id)),
            None => self.close_repository(),
        }
    }

    /// The item on its way was closed: it does not come, and the review on screen stays.
    fn call_off_item(&mut self) {
        if self.is_opening_repository() {
            self.stop_opening_repository();
            self.status_message = None;
        }
        if self.is_switching_review() {
            let open = self
                .open_items
                .active
                .and_then(|id| self.open_items.get(id));
            if let Some(open) = open {
                self.config.cli_base.clone_from(&open.cli_base);
            }
            self.call_off_review_switch();
        }
    }
}

// ----- Scenes ------------------------------------------------------------------------------

impl AppState {
    /// Adds open work of other repositories and branches after the item on screen, for the
    /// scenes: of every kind, with a branch name two repositories have, one that is checked out
    /// in two worktrees, and an agent that waits.
    pub(crate) fn sample_items_for_scene(&mut self) {
        const PLATFORM: &str = "acme-platform";
        let sample = [
            (
                OpenKind::Worktree,
                PLATFORM,
                PLATFORM,
                "main",
                (0, 0, false),
            ),
            (
                OpenKind::Worktree,
                "storefront",
                "storefront",
                "main",
                (2, 6, false),
            ),
            (
                OpenKind::PullRequest(412),
                PLATFORM,
                PLATFORM,
                "Retry failed webhooks with backoff",
                (8, 12, false),
            ),
            (
                OpenKind::Worktree,
                PLATFORM,
                "platform-csv",
                "feat/csv-export",
                (3, 14, true),
            ),
            (
                OpenKind::Worktree,
                PLATFORM,
                "platform-review",
                "feat/csv-export",
                (14, 14, false),
            ),
            (
                OpenKind::Files,
                PLATFORM,
                PLATFORM,
                "3f2c1ab",
                (0, 0, false),
            ),
            (
                OpenKind::Comparison,
                PLATFORM,
                PLATFORM,
                "release/2.4",
                (0, 9, false),
            ),
        ];
        for (kind, repository, folder, name, (reviewed, total, waiting)) in sample {
            let folder = PathBuf::from(format!("/work/{folder}"));
            self.open_items.last_id += 1;
            self.open_items.items.push(OpenItem {
                id: self.open_items.last_id,
                title: OpenTitle {
                    kind,
                    repository: repository.to_string(),
                    name: name.to_string(),
                },
                apart: None,
                workdir: folder.clone(),
                tree: folder,
                repository: PathBuf::from(format!("/work/{repository}/.git")),
                review: name.to_string(),
                target: DiffTarget::BranchAndWorkingTree,
                cli_base: None,
                status: ItemStatus {
                    reviewed,
                    total,
                    waiting,
                },
                place: None,
                opened_from: None,
                base: None,
            });
        }
        self.items_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(folder: &str, others: &[&str]) -> Option<String> {
        told_at_home(folder, others, "/home/reviewer")
    }

    fn told_at_home(folder: &str, others: &[&str], home: &str) -> Option<String> {
        let others: Vec<String> = others.iter().map(|other| other.to_string()).collect();
        telling_part(folder, &others, Some(home))
    }

    #[test]
    fn a_folder_is_told_apart_by_the_shortest_part_of_its_path() {
        assert_eq!(told("/src/shop", &[]), None);
        // The name of the folder itself, as of two worktrees.
        assert_eq!(told("/src/shop", &["/src/shop-review"]).unwrap(), "shop");
        // The one above it, when that is where they differ.
        let work = "/home/reviewer/work/shop";
        let archive = "/home/reviewer/archive/shop";
        assert_eq!(told(work, &[archive]).unwrap(), "work");
        assert_eq!(told(archive, &[work]).unwrap(), "archive");
        // More of it when one part is not enough for all of them.
        let three = ["/a/one/x/shop", "/a/two/x/shop", "/a/one/y/shop"];
        assert_eq!(told(three[0], &[three[1], three[2]]).unwrap(), "one/x");
        assert_eq!(told(three[1], &[three[0], three[2]]).unwrap(), "two/x");
    }

    #[test]
    fn the_home_folder_has_no_name() {
        let home = "/home/reviewer/shop";
        assert_eq!(told(home, &["/srv/shop"]).unwrap(), "~");
        assert_eq!(told("/srv/shop", &[home]).unwrap(), "srv");
        // One path that is the end of another is said whole.
        assert_eq!(told("/shop", &["/srv/shop"]).unwrap(), "shop");
        assert_eq!(told("/srv/shop", &["/shop"]).unwrap(), "srv");
        // The same folder twice cannot be told apart.
        assert_eq!(told(home, &[home]), None);
        // Another folder whose name only starts like it is not under it.
        assert_eq!(told("/home/reviewer2/shop", &[home]).unwrap(), "reviewer2");
    }

    /// As text, so this holds on every system the tests run on.
    #[test]
    fn a_path_of_windows_has_its_drive_and_its_server() {
        let told = |folder: &str, other: &str| {
            told_at_home(folder, &[other], r"C:\Users\reviewer").unwrap()
        };
        assert_eq!(told(r"C:\src\shop", r"D:\src\shop"), "C:");
        assert_eq!(told(r"D:\src\shop", r"C:\src\shop"), "D:");
        // As a resolved path is written there.
        let (here, there) = (r"\\?\C:\src\shop", r"\\?\D:\src\shop");
        assert_eq!(told(here, there), "C:");
        assert_eq!(told(here, r"D:\work\shop"), "src");
        let (home, server) = (r"\\?\C:\Users\reviewer\shop", r"\\?\UNC\build\src\shop");
        assert_eq!(told(home, server), "~");
        assert_eq!(told(server, home), "src");
        assert_eq!(told(r"\\build\src\shop", r"\\other\src\shop"), "build");
    }
}
