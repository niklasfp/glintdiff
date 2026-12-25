//! The switcher: one list of everything the window can show, under the name in the title bar.
//! `⌘L`, `gw`, **+** in the strip and the name itself open it.
//!
//! It lists what is open, pull requests of the Review Queue, the repositories opened before, and
//! of the repository its worktrees, the pull requests fetched into it, its branches and its tags.
//! What is typed filters the list; a number, `owner/repo#123` or a URL is a pull request that can
//! be opened, and the dialog then shows the steps of fetching it; a path is a folder to open. What
//! a row offers besides opening it is one list, [`Offer`], which its keys, its menu, its button
//! and the footer all go by.
//!
//! Three modules do what a row asks for: `pull_request_ui` has the text field and everything
//! about fetching a pull request (the dialog is open while [`OpenPullRequestUi::open`] is),
//! `worktree_ui` what can be done with a worktree, and `switcher_folders` what leads to another
//! repository. This one has the rows, the cursor and the card.
//!
//! [`OpenPullRequestUi::open`]: crate::pull_request_ui::OpenPullRequestUi::open

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use glintdiff_core::pull_request::{FetchedPullRequest, PullRequestKey, PullRequestRef};
use glintdiff_core::refs::{
    self, AHEAD_BEHIND_BATCH, AheadBehind, AheadBehindTip, BrowseRef, RefEntry, RefKind,
};
use glintdiff_core::review_queue::QueueItemKey;
use rune::{
    Cursor, El, Key, KeyEvent, PointerPress, PopupItem, PopupMenu, ScrollSpec, TextEdit, Tx, col,
    el, icon, row, text,
};
use rune_kit::{Kit, TextInput};

use crate::frame_ui::{BRANCH_ICON, FILES_ICON, PULL_REQUEST_ICON, TAG_ICON};
use crate::links_ui::linked_text;
use crate::open_items::OpenItem;
use crate::pull_request_ui::{
    OPEN_PR_CHOOSE_FOLDER_KEY, OPEN_PR_INPUT_KEY, number_repositories, open_pull_request_key,
};
use crate::repository_ui::{OPEN_REPOSITORY_KEY_LABEL, is_open_repository_chord};
use crate::review_queue_ui::RowOrigin;
use crate::strip_ui::OpenKind;
use crate::switcher_folders::{
    FOLDER_HEADING, OPEN_FOLDER_ROW_KEY, RECENT_HEADING, SwitcherFrom, TypedFolder,
    switcher_repository_key,
};
use crate::theme::GuiTheme;
use crate::views::rows_land_at_once;
use crate::worktree_ui::{worktree_row, worktree_row_key};
use crate::{AppState, ListKey};

/// The switcher's card. It takes the keyboard while it is open.
pub const SWITCHER_KEY: &str = "switcher";
/// The scrim that closes the card.
pub const SWITCHER_SCRIM_KEY: &str = "switcher-scrim";
/// The list of rows, which scrolls.
pub const SWITCHER_SCROLL_KEY: &str = "switcher-scroll";
/// The most of the list that shows at once.
const LIST_HEIGHT: f32 = 420.0;

/// What a row of the switcher is. It names what it opens, never its place in the list, so a
/// listing that arrives while the list is open moves no choice.
#[derive(Clone, Debug, PartialEq)]
pub enum SwitcherRow {
    /// The heading of a group.
    Heading(&'static str),
    /// A listing that is on its way, or why there is none.
    Note(String),
    /// The pull request that was typed.
    Typed(String),
    /// An item of the strip.
    Item(u64),
    /// A pull request of the Review Queue's first view, and its place among the suggestions.
    PullRequest(usize, QueueItemKey),
    /// A worktree of the repository, by its key.
    Worktree(String),
    /// A pull request that was fetched into the repository, by the name of its head ref.
    Fetched(String),
    /// A branch, by its full name.
    Branch(String),
    /// A tag, by its full name.
    Tag(String),
    /// A repository opened before, by the folder it was opened at last.
    Repository(PathBuf),
    /// The repository of the folder whose path is typed, by its working tree.
    Folder(PathBuf),
    /// The folder picker: not in the list but on a line of its own below it, always in sight.
    OpenFolder,
}

/// What can be done with a row of the switcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// Shows it as a piece of open work.
    Open,
    /// Compares its branch or commit with the base of the review on screen.
    Compare,
    /// Reads the files of the repository as they are there.
    Files,
    CopyPath,
    CopyName,
    Editor,
}

impl Offer {
    /// Its item in the menu of a row.
    const fn menu(self) -> (&'static str, &'static str) {
        match self {
            Self::Open => ("open", "Open"),
            Self::Compare => ("compare", "Compare with Base"),
            Self::Files => ("files", "Browse Files Here"),
            Self::CopyPath => ("copy-path", "Copy Path"),
            Self::CopyName => ("copy-name", "Copy Name"),
            Self::Editor => ("editor", "Open in Editor"),
        }
    }

    /// Whether it shows nothing here: it copies, or opens another app.
    const fn leaves(self) -> bool {
        matches!(self, Self::CopyPath | Self::CopyName | Self::Editor)
    }

    /// What the footer calls it, after its key.
    const fn hint(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Compare => "compare",
            Self::Files => "its files",
            Self::CopyPath => "copy path",
            Self::CopyName => "copy name",
            Self::Editor => "editor",
        }
    }
}

impl SwitcherRow {
    /// Whether the row can be chosen.
    pub fn opens(&self) -> bool {
        !matches!(self, Self::Heading(_) | Self::Note(_))
    }

    /// What can be done with it: first what `Enter` and a press do, then what `⌘Enter` and the
    /// button at its end do, and then the rest.
    pub fn offers(&self) -> &'static [Offer] {
        use Offer::*;
        match self {
            Self::Heading(_) | Self::Note(_) => &[],
            Self::Typed(_)
            | Self::Item(_)
            | Self::PullRequest(..)
            | Self::Repository(_)
            | Self::Folder(_)
            | Self::OpenFolder => &[Open],
            Self::Worktree(_) => &[Open, Compare, Files, CopyPath, Editor],
            Self::Fetched(_) => &[Open, Files],
            Self::Branch(_) => &[Compare, Files, CopyName],
            // A tag is a place in the history more often than work to look over.
            Self::Tag(_) => &[Files, Compare, CopyName],
        }
    }

    /// The element of the row.
    pub fn key(&self) -> String {
        match self {
            Self::Heading(title) => format!("switcher-heading-{title}"),
            Self::Note(note) => format!("switcher-note-{note}"),
            Self::Typed(_) => TYPED_ROW_KEY.to_string(),
            Self::Item(id) => switcher_item_key(*id),
            Self::PullRequest(index, _) => crate::review_queue_ui::queue_suggestion_key(*index),
            Self::Worktree(key) => worktree_row_key(key),
            Self::Fetched(name) => format!("switcher-fetched-{name}"),
            Self::Branch(name) => format!("switcher-branch-{name}"),
            Self::Tag(name) => format!("switcher-tag-{name}"),
            Self::Repository(folder) => switcher_repository_key(folder),
            Self::Folder(_) => TYPED_ROW_KEY.to_string(),
            Self::OpenFolder => OPEN_FOLDER_ROW_KEY.to_string(),
        }
    }
}

/// The row that opens what was typed.
pub const TYPED_ROW_KEY: &str = "switcher-typed";

/// What opening a pull request does.
const TYPED_DETAIL: &str = "Reads it from its host. What you have checked out is not touched.";

/// The row of an item of the strip.
pub fn switcher_item_key(id: u64) -> String {
    format!("switcher-item-{id}")
}

/// What the rows were made from: while it is the same, so are they.
#[derive(Clone, Debug, PartialEq)]
struct Stamp {
    typed: String,
    items: u64,
    suggestions: u64,
    worktrees: (u64, bool),
    branches: (u64, bool),
    counts_failed: bool,
    repositories: u64,
    folder: u64,
    from: SwitcherFrom,
}

/// The switcher's cursor and its rows.
#[derive(Default)]
pub struct SwitcherUi {
    /// The row the arrow keys chose. `None`: the one `Enter` opens without a choice.
    pub picked: Option<SwitcherRow>,
    /// What it was opened with.
    pub from: SwitcherFrom,
    /// The path that is typed.
    pub(crate) folder: TypedFolder,
    rows: RefCell<Option<(Stamp, Rc<Vec<SwitcherRow>>)>>,
    /// Counts the lists that were made, so the drawn one is built again with each.
    made: Cell<u64>,
    /// The rows on screen: their branches are counted.
    pub(crate) in_view: Range<usize>,
}

impl AppState {
    // ----- Opening and closing ------------------------------------------------------------

    /// `⌘L`, `gw`, **+** and the name in the title bar: opens the switcher with nothing typed,
    /// or closes it.
    pub fn toggle_switcher(&mut self, from: SwitcherFrom) {
        if self.open_pr.open {
            self.close_open_pull_request();
            return;
        }
        self.open_switcher();
        self.switcher.from = from;
    }

    /// Opens the switcher with nothing typed. A pull request that is being fetched shows with
    /// its steps.
    pub fn open_switcher(&mut self) {
        if self.show_switcher() && !self.open_pull_request_is_busy() {
            self.open_pr.input = TextEdit::default();
        }
    }

    // ----- The rows -----------------------------------------------------------------------

    /// The rows for what is typed. Made again only when something they are made from changed.
    pub fn switcher_rows(&self) -> Rc<Vec<SwitcherRow>> {
        let stamp = Stamp {
            typed: self.open_pr.input.text.trim().to_lowercase(),
            items: self.open_items.version(),
            suggestions: self.queue.suggestions_version(),
            worktrees: (self.worktrees_seq, self.worktrees_loading),
            branches: (self.branches.version, self.branches.loading),
            counts_failed: self.branches.counts_error.is_some(),
            repositories: self.repositories.version(),
            folder: self.switcher.folder.version(),
            from: self.switcher.from,
        };
        let mut kept = self.switcher.rows.borrow_mut();
        if let Some((of, rows)) = kept.as_ref()
            && *of == stamp
        {
            return rows.clone();
        }
        let rows = Rc::new(self.make_switcher_rows(&stamp.typed));
        self.switcher.made.set(self.switcher.made.get() + 1);
        *kept = Some((stamp, rows.clone()));
        rows
    }

    /// The branches and fetched pull requests in the list whose distance from the default branch
    /// is not counted yet, of the rows on screen: what is out of sight is counted once it is
    /// scrolled there, so a long list does not hold up the files the same worker loads.
    pub(crate) fn switcher_tips(&self) -> Vec<AheadBehindTip> {
        let rows = self.switcher_rows();
        let refs = &self.branches.refs;
        let pending = |row: &SwitcherRow| match row {
            SwitcherRow::Branch(name) => refs.find(name).and_then(uncounted),
            SwitcherRow::Worktree(key) => {
                let worktree = self.worktrees.iter().find(|w| w.key() == *key)?;
                let name = branch_ref(worktree.head_branch.as_deref()?);
                refs.find(&name).and_then(uncounted)
            }
            SwitcherRow::Fetched(name) => {
                let request = self.fetched_request(name)?;
                let wanted = request.ahead.is_none() && !request.counts_unavailable;
                wanted.then(|| AheadBehindTip {
                    key: name.clone(),
                    oid: request.head_oid.clone(),
                })
            }
            _ => None,
        };
        let shown = &self.switcher.in_view;
        let shown = rows.iter().take(shown.end).skip(shown.start);
        let mut tips: Vec<AheadBehindTip> = Vec::new();
        for tip in shown.filter_map(pending) {
            // A worktree and the branch it has checked out are counted once.
            if tips.iter().all(|other| other.key != tip.key) {
                tips.push(tip);
            }
            if tips.len() == AHEAD_BEHIND_BATCH {
                break;
            }
        }
        tips
    }

    /// The fetched pull request whose head ref is `name`.
    fn fetched_request(&self, name: &str) -> Option<&FetchedPullRequest> {
        let mut requests = self.branches.refs.pull_requests.iter();
        requests.find(|request| request.key.head_ref() == name)
    }

    fn make_switcher_rows(&self, typed: &str) -> Vec<SwitcherRow> {
        let mut rows = Vec::new();
        let mut group = |title: &'static str, of: Vec<SwitcherRow>| {
            if !of.is_empty() {
                rows.push(SwitcherRow::Heading(title));
                rows.extend(of);
            }
        };
        let has = |text: &str| typed.is_empty() || text.to_lowercase().contains(typed);

        if let Ok(reference) = self.open_pr.input.text.parse::<PullRequestRef>() {
            group(
                "PULL REQUEST",
                vec![SwitcherRow::Typed(reference.to_string())],
            );
        }
        // A folder that can be opened is what was typed; that there is none is said last, since
        // the words can be part of a name just as well.
        let mut folder: Vec<SwitcherRow> = self.typed_folder_row().into_iter().collect();
        let no_folder = folder.extract_if(.., |row| !row.opens()).collect();
        group(FOLDER_HEADING, folder);
        let mut repositories = self.switcher_repositories(typed);
        if self.repositories_come_first() {
            group(RECENT_HEADING, std::mem::take(&mut repositories));
        }
        let items = self.open_items.items().iter();
        group(
            "OPEN",
            items
                .filter(|item| has(&item.spoken()))
                .map(|item| SwitcherRow::Item(item.id))
                .collect(),
        );
        group(
            "FROM YOUR REVIEW QUEUE",
            (0..self.suggestion_count())
                .filter_map(|at| Some(SwitcherRow::PullRequest(at, self.suggestion_key(at)?)))
                .collect(),
        );
        if self.workspace.is_none() {
            group(FOLDER_HEADING, no_folder);
            return rows;
        }

        let mut worktrees: Vec<SwitcherRow> = self
            .worktrees
            .iter()
            .filter(|w| {
                has(&w.name) || has(&w.head_label()) || w.issue_keys.iter().any(|key| has(key))
            })
            .map(|w| SwitcherRow::Worktree(w.key()))
            .collect();
        if self.worktrees.is_empty() {
            let note = match &self.worktrees_error {
                Some(error) => error.clone(),
                None if self.worktrees_loading => "Reading the worktrees…".to_string(),
                None => "No worktree is listed.".to_string(),
            };
            worktrees.push(SwitcherRow::Note(note));
        }
        group("WORKTREES", worktrees);
        group(RECENT_HEADING, repositories);

        let refs = &self.branches.refs;
        let requests = refs.pull_requests.iter().filter(|request| {
            has(&request.title)
                || has(&format!("#{}", request.key.number()))
                || request.base_branch.as_deref().is_some_and(has)
        });
        group(
            "PULL REQUESTS FETCHED HERE",
            requests
                .map(|request| SwitcherRow::Fetched(request.key.head_ref()))
                .collect(),
        );

        // A branch that is checked out in a worktree is that worktree's row, which says of it
        // what a branch's own row would.
        let checked_out: HashSet<&str> = self
            .worktrees
            .iter()
            .filter_map(|w| w.head_branch.as_deref())
            .collect();
        let of = |kind: RefKind| {
            refs.of_kind(kind)
                .filter(|entry| has(&entry.short_name) || has(&entry.tip_subject))
        };
        let mut branches: Vec<SwitcherRow> = of(RefKind::LocalBranch)
            .filter(|entry| !entry.is_head && !checked_out.contains(entry.short_name.as_str()))
            .map(|entry| SwitcherRow::Branch(entry.full_name.clone()))
            .collect();
        if let Some(error) = &self.branches.error {
            branches.push(SwitcherRow::Note(error.clone()));
        } else if self.branches.loading && refs.rows.is_empty() {
            branches.push(SwitcherRow::Note("Reading the branches…".to_string()));
        }
        let counted = !branches.is_empty();
        if let Some(error) = self.branches.counts_error.as_ref().filter(|_| counted) {
            branches.push(SwitcherRow::Note(format!(
                "How far they are ahead and behind could not be counted: {error}"
            )));
        }
        group("BRANCHES", branches);
        group(
            "BRANCHES OF REMOTES",
            of(RefKind::RemoteBranch)
                .map(|entry| SwitcherRow::Branch(entry.full_name.clone()))
                .collect(),
        );
        group(
            "TAGS",
            of(RefKind::Tag)
                .map(|entry| SwitcherRow::Tag(entry.full_name.clone()))
                .collect(),
        );
        group(FOLDER_HEADING, no_folder);
        if refs.truncated {
            rows.push(SwitcherRow::Note(
                "There are more branches and tags than are listed here.".to_string(),
            ));
        }
        rows
    }

    // ----- The choice ---------------------------------------------------------------------

    /// The row `Enter` opens: the one that was chosen while it is in the list, else what was
    /// typed when it is a pull request or a folder, else the first row that leads somewhere
    /// else. With nothing to list and nothing typed it is the folder picker.
    pub fn switcher_choice(&self) -> Option<SwitcherRow> {
        let rows = self.switcher_rows();
        if let Some(picked) = &self.switcher.picked
            && (rows.contains(picked) || *picked == SwitcherRow::OpenFolder)
        {
            return Some(picked.clone());
        }
        let here = |row: &SwitcherRow| match row {
            SwitcherRow::Item(id) => self.open_items.active() == Some(*id) && !self.covers_review(),
            SwitcherRow::Worktree(key) => self
                .current_worktree()
                .is_some_and(|w| w.key() == *key && self.config.target.is_checked_out()),
            _ => false,
        };
        let first = rows.iter().find(|row| row.opens() && !here(row)).cloned();
        let nothing_typed = self.open_pr.input.text.trim().is_empty();
        first.or_else(|| (rows.is_empty() && nothing_typed).then_some(SwitcherRow::OpenFolder))
    }

    /// Moves the choice to the row after or before it, the folder picker being the last. Returns
    /// the row it is on.
    fn step_switcher(&mut self, back: bool) -> Option<SwitcherRow> {
        let rows = self.switcher_rows();
        let at = self
            .switcher_choice()
            .and_then(|choice| rows.iter().position(|row| *row == choice));
        let picker = self.switcher_choice() == Some(SwitcherRow::OpenFolder);
        let next = match (at, back) {
            (None, false) if picker => None,
            (None, false) => rows.iter().find(|row| row.opens()),
            (None, true) if picker => rows.iter().rev().find(|row| row.opens()),
            (None, true) => None,
            (Some(at), false) => rows[at + 1..].iter().find(|row| row.opens()),
            (Some(at), true) => rows[..at].iter().rev().find(|row| row.opens()),
        };
        let next = next.or((!back).then_some(&SwitcherRow::OpenFolder));
        if let Some(row) = next.or_else(|| at.map(|at| &rows[at])) {
            self.switcher.picked = Some(row.clone());
        }
        self.switcher.picked.clone()
    }

    /// Opens what `row` is.
    pub fn open_switcher_row(&mut self, row: &SwitcherRow) {
        if self.open_pull_request_is_busy() {
            return;
        }
        match row {
            SwitcherRow::Heading(_) | SwitcherRow::Note(_) => {}
            SwitcherRow::Typed(_) => self.submit_open_pull_request(),
            SwitcherRow::Item(id) => {
                self.close_open_pull_request();
                self.switch_to_item(*id);
            }
            SwitcherRow::PullRequest(_, key) => {
                self.open_review_queue_row_from(key, RowOrigin::Prompt);
            }
            SwitcherRow::Worktree(key) => self.switch_to_worktree(key),
            SwitcherRow::Fetched(name) => self.open_fetched(name),
            SwitcherRow::Branch(name) => self.compare_branch(name),
            SwitcherRow::Tag(_) => self.browse_switcher_row(row),
            SwitcherRow::Repository(folder) => {
                self.close_open_pull_request();
                self.open_worktree_from_home(folder);
            }
            SwitcherRow::Folder(folder) => {
                self.close_open_pull_request();
                self.open_typed_folder(folder.clone());
            }
            SwitcherRow::OpenFolder => self.choose_folder_from_switcher(),
        }
    }

    /// Does what was picked in the menu of `row`, or asked for with a key or its button.
    pub(crate) fn take_offer(&mut self, row: &SwitcherRow, offer: Offer, tx: &mut Tx) {
        if self.open_pull_request_is_busy() {
            return;
        }
        match (offer, row) {
            (Offer::Compare, SwitcherRow::Worktree(key)) => self.compare_worktree(key),
            (Offer::Compare, SwitcherRow::Branch(name) | SwitcherRow::Tag(name)) => {
                self.compare_branch(name);
            }
            (Offer::CopyPath, SwitcherRow::Worktree(key)) => self.copy_worktree_path(key, tx),
            (Offer::Editor, SwitcherRow::Worktree(key)) => self.open_worktree_in_editor(key),
            (Offer::CopyName, SwitcherRow::Branch(name) | SwitcherRow::Tag(name)) => {
                if let Some(entry) = self.branches.refs.find(name) {
                    let name = entry.short_name.clone();
                    self.status_message = Some(format!("Copied {name}."));
                    tx.copy(name);
                }
            }
            (Offer::Files, row) => self.browse_switcher_row(row),
            (_, row) => self.open_switcher_row(row),
        }
    }

    /// Shows the review of a pull request that is here already, as it was fetched: its host is
    /// not asked for anything first.
    fn open_fetched(&mut self, name: &str) {
        let Some(key) = PullRequestKey::from_head_ref(name) else {
            return;
        };
        self.close_open_pull_request();
        let notice = format!("Pull request #{}, as it was fetched.", key.number());
        self.compare_in_review(key.target(), notice);
    }

    /// Reads the files of the repository as they are at the commit of `row`, asking first when
    /// text would be lost. Nothing is checked out.
    pub(crate) fn browse_switcher_row(&mut self, row: &SwitcherRow) {
        let browse = match row {
            SwitcherRow::Branch(name) | SwitcherRow::Tag(name) => {
                self.branches.refs.find(name).and_then(BrowseRef::of_entry)
            }
            SwitcherRow::Fetched(name) => self.fetched_request(name).map(|request| {
                let label = format!("#{}", request.key.number());
                BrowseRef::new(request.head_oid.clone(), label)
            }),
            SwitcherRow::Worktree(key) => {
                let worktree = self.worktrees.iter().find(|w| w.key() == *key);
                worktree.and_then(|w| Some(BrowseRef::new(w.head_oid.clone()?, w.head_label())))
            }
            _ => return,
        };
        match browse {
            Some(browse) => {
                self.close_open_pull_request();
                self.request_browse(browse);
            }
            None => self.refuse_in_switcher("It has no commit yet, so there are no files.".into()),
        }
    }

    /// Says why a row does nothing, and gives the keyboard back to the field: a press on the
    /// row took it.
    pub(crate) fn refuse_in_switcher(&mut self, why: String) {
        self.open_pr.error = Some(why);
        self.pending_focus = Some(OPEN_PR_INPUT_KEY);
    }

    /// Compares the branch or tag `name` with the base of the review on screen: a review of its
    /// own, read from Git, with nothing checked out.
    pub(crate) fn compare_branch(&mut self, name: &str) {
        let base = self.review_base();
        let Some(entry) = self.branches.refs.find(name) else {
            return;
        };
        let (short, target) = (entry.short_name.clone(), entry.compare_target(&base));
        match target {
            Some(target) => {
                self.close_open_pull_request();
                self.compare_in_review(target, format!("Comparing {short} with {base}."));
            }
            None => {
                self.refuse_in_switcher(format!("{short} has no commit to compare yet."));
            }
        }
    }
}

/// The full name of the local branch `name`.
fn branch_ref(name: &str) -> String {
    format!("refs/heads/{name}")
}

/// What has to be counted for a branch, unless it was or cannot be.
fn uncounted(entry: &RefEntry) -> Option<AheadBehindTip> {
    let wanted = entry.ahead.is_none() && !entry.counts_unavailable;
    wanted.then(|| AheadBehindTip::of(entry)).flatten()
}

/// The keys of the open switcher. The card installs it as its key preview too, so they work
/// from the text field: `↑` / `↓` choose a row, `Enter` opens it and `Esc` closes the switcher
/// or stops what it is busy with. `⌘Enter`, `⌘B`, `⇧⌘C` and `⌘E` are for the rows that offer
/// something for them ([`SwitcherRow::offers`]); elsewhere they are what they always are.
pub fn switcher_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    // While an input method composes, the keys that walk its candidates are its own.
    if s.open_pr.input.preedit().is_some() {
        return false;
    }
    let command = e.mods.cmd || e.mods.ctrl;
    let letter = match &e.key {
        Key::Command(letter) => letter.to_ascii_lowercase().to_string(),
        Key::Text(t) if command => t.to_lowercase(),
        _ => String::new(),
    };
    // The suggestions follow what is typed, and a key can come before the poll that does it.
    s.sync_open_pr_suggestions();
    if letter == "l" {
        s.close_open_pull_request();
        return true;
    }
    if is_open_repository_chord(e) {
        s.open_switcher_row(&SwitcherRow::OpenFolder);
        return true;
    }
    if !s.open_pull_request_is_busy()
        && let Some(row) = s.switcher_choice()
    {
        let offers = row.offers();
        let copy = |offer: &&Offer| matches!(offer, Offer::CopyPath | Offer::CopyName);
        let offer = match (&e.key, letter.as_str()) {
            (Key::Enter, _) if command => offers.get(1),
            (_, "c") if e.mods.shift => offers.iter().find(copy),
            (_, "e") if !e.mods.shift => offers.iter().find(|offer| **offer == Offer::Editor),
            (_, "b") if !e.mods.shift => offers.iter().find(|offer| **offer == Offer::Files),
            _ => None,
        };
        if let Some(offer) = offer {
            s.take_offer(&row, *offer, tx);
            return true;
        }
    }
    // Without a repository a number needs one: the arrows choose it.
    if open_pull_request_key(s, e) {
        return true;
    }
    if s.open_pull_request_is_busy() {
        return false;
    }
    match ListKey::from_event(e) {
        Some(ListKey::Accept) => {
            let folder = s.typed_folder_not_looked_at();
            match (folder, s.switcher_choice()) {
                // Pasted and confirmed at once: it is looked at as it is opened.
                (Some(folder), _) if s.switcher.picked.is_none() => {
                    s.close_open_pull_request();
                    s.open_typed_folder(folder);
                }
                (_, Some(row)) => s.open_switcher_row(&row),
                // Nothing in the list is what was typed: why it is no pull request either.
                (_, None) => s.submit_open_pull_request(),
            }
            true
        }
        Some(step @ (ListKey::Next | ListKey::Previous)) => {
            if let Some(row) = s.step_switcher(step == ListKey::Previous) {
                let first = s.switcher_rows().iter().find(|row| row.opens()).cloned();
                if first.as_ref() == Some(&row) {
                    // All the way up, so the heading above the first row shows too.
                    tx.scroll_to_y(SWITCHER_SCROLL_KEY, 0.0);
                } else if row != SwitcherRow::OpenFolder {
                    tx.scroll_into_view_in(SWITCHER_SCROLL_KEY, row.key());
                }
            }
            true
        }
        Some(ListKey::Dismiss) => {
            s.close_open_pull_request();
            true
        }
        None => false,
    }
}

// ----- The card -----------------------------------------------------------------------------

/// Mounts the switcher when it is open.
pub(crate) fn mount(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.open_pr.open {
        return;
    }
    let busy = s.open_pull_request_is_busy() || s.open_pr.searching.is_some();
    let failed = s.open_pr.error.is_some();
    let mut card = col()
        .key(SWITCHER_KEY)
        .role("dialog")
        .label("Open or switch to")
        .w(600.0)
        .radius(9.0)
        .padding(12.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, if failed { theme.crit } else { theme.border })
        .on_key_preview(switcher_key);

    card = if busy {
        card.child(steps(s, theme, kit))
    } else {
        let input = TextInput::new(&s.open_pr.input)
            .label("Find what to open")
            .placeholder("Find, or type 412, owner/repo#412, a link or a folder")
            .width(None)
            .on_edit(|st: &mut AppState| &mut st.open_pr.input)
            .on_change(|st: &mut AppState, tx: &mut Tx| {
                // A row chosen for what was typed before is not one for what is typed.
                st.switcher.picked = None;
                st.open_pr.error = None;
                st.open_pr.unmatched = None;
                tx.scroll_to_y(SWITCHER_SCROLL_KEY, 0.0);
            })
            .build(kit);
        let mut card = card.child(col().key(OPEN_PR_INPUT_KEY).w_full().child(input));
        if let Some(list) = rows(s, theme, kit) {
            card = card.child(list);
        }
        if s.offers_repositories_for_a_number() {
            card = card.child(number_repositories(s, theme, kit));
        }
        card.child(open_folder_line(s, theme, kit))
    };

    if let Some(error) = &s.open_pr.error {
        card = card.child(
            text(error.clone())
                .key("open-pr-error")
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }
    card = card.child(footer(s, busy, theme, kit));

    overlays.push(crate::dialog_ui::scrim(SWITCHER_SCRIM_KEY, theme));
    overlays.push(
        col()
            .key("switcher-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pt(46.0)
            .pb(16.0)
            .items_center()
            .child(crate::dialog_ui::modal(
                card,
                SWITCHER_KEY,
                AppState::close_open_pull_request,
            )),
    );
}

/// What a pull request that is being opened is at, in place of the list.
fn steps(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let (key, heading, detail) = match (&s.open_pr.fetching, &s.open_pr.searching) {
        (Some(reference), _) => (
            "open-pr-fetching",
            match &s.open_pr.opened_in {
                Some(repository) => format!("Fetching pull request {reference} in {repository}…"),
                None => format!("Fetching pull request {reference}…"),
            },
            "What you have checked out is not touched.",
        ),
        (None, reference) => (
            "open-pr-searching",
            format!(
                "Looking for the repository of {}…",
                reference.as_deref().unwrap_or("the pull request")
            ),
            "Reading the Git remotes of the repositories opened before.",
        ),
    };
    col()
        .key(key)
        .w_full()
        .gap(6.0)
        .child(
            text(heading)
                .wrap()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .children(s.opening_activity().map(|activity| {
            crate::activity_ui::indicator(
                crate::activity_ui::OPEN_PR_ACTIVITY_KEY,
                &activity,
                0,
                theme,
                kit,
            )
        }))
        .child(
            text(detail)
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        )
}

/// The height of a row: two lines of text and the space around them. A heading is lower.
fn row_height(theme: &GuiTheme, row: &SwitcherRow) -> f32 {
    match row {
        SwitcherRow::Heading(_) => theme.fonts.small.line_height + 10.0,
        SwitcherRow::Note(_) => theme.fonts.small.line_height + 8.0,
        _ => theme.fonts.ui.line_height + theme.fonts.small.line_height + 10.0,
    }
}

/// The list, built by index: a repository can have a branch for every issue there ever was.
fn rows(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let rows = s.switcher_rows();
    if rows.is_empty() {
        return None;
    }
    let choice = s.switcher_choice();
    let at = choice
        .as_ref()
        .and_then(|choice| rows.iter().position(|row| row == choice));
    let height: f32 = rows
        .iter()
        .take(40)
        .map(|row| row_height(theme, row))
        .sum::<f32>();
    let estimate = row_height(theme, &SwitcherRow::Item(0));
    // The one item whose progress can change while the list is open.
    let status = s
        .open_items
        .active()
        .and_then(|id| s.open_items.get(id))
        .map(|item| s.item_status(item));
    let keys = rows.clone();
    let count = rows.len();
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let list = col()
        .key("switcher-rows")
        .w_full()
        .growth(rows_land_at_once())
        .virtual_rows(
            count,
            estimate,
            move |_: &AppState, index| {
                keys.get(index)
                    .map_or(Cow::Borrowed(""), |row| Cow::Owned(row.key()))
            },
            move |st: &AppState, index| match rows.get(index) {
                Some(row) => row_el(st, row, at == Some(index), &row_theme, &row_kit),
                None => el(),
            },
        )
        .virtual_rows_version((
            s.switcher.made.get(),
            at,
            status,
            // Counts are put into the rows that are there.
            (s.branches.counts_seq, s.branches.counts_in_flight),
        ))
        .no_scroll_anchor()
        .on_visible_rows(|st: &mut AppState, in_view| {
            st.switcher.in_view = in_view;
            let before = st.branches.counts_seq;
            st.request_branch_counts();
            // Nothing the view draws depends on the range, but the counts can be here at once
            // where each answer is waited for.
            st.branches.counts_seq != before && !st.branches.counts_in_flight
        });
    Some(
        kit.scroll_bar(
            col()
                .key(SWITCHER_SCROLL_KEY)
                .w_full()
                .h(height.min(LIST_HEIGHT))
                .min_h(0.0)
                .shrink()
                .scroll(ScrollSpec::default())
                .child(list),
        ),
    )
}

/// One row. `chosen`: it is what `Enter` opens.
fn row_el(s: &AppState, of: &SwitcherRow, chosen: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let small = |words: String| text(words).font(theme.small(kit)).color(theme.muted);
    let card = match of {
        SwitcherRow::Heading(title) => {
            return row().w_full().px(8.0).pt(6.0).pb(4.0).child(
                text(*title)
                    .font(theme.section_heading(kit))
                    .color(theme.muted),
            );
        }
        SwitcherRow::Note(note) => {
            return row()
                .w_full()
                .px(8.0)
                .py(4.0)
                .child(small(note.clone()).key("switcher-note"));
        }
        SwitcherRow::Typed(reference) => two_lines(
            &PULL_REQUEST_ICON,
            text(format!("Open pull request {reference}")),
            text(TYPED_DETAIL),
            None,
            theme,
            kit,
        )
        .label(format!("Open pull request {reference}. {TYPED_DETAIL}")),
        SwitcherRow::Item(id) => match s.open_items.get(*id) {
            Some(item) => item_row(s, item, theme, kit),
            None => return el(),
        },
        SwitcherRow::PullRequest(index, _) => match s.queue.suggestions().get(*index) {
            Some(shown) => {
                let (name, title, local) = crate::review_queue_ui::suggestion_words(s, shown);
                let detail = match local {
                    Some(local) => format!("{name} · {local}"),
                    None => name,
                };
                let label = format!("Open {title}, {detail}");
                two_lines(
                    &PULL_REQUEST_ICON,
                    text(title),
                    text(detail),
                    None,
                    theme,
                    kit,
                )
                .label(label)
            }
            None => return el(),
        },
        SwitcherRow::Worktree(key) => match s.worktrees.iter().find(|w| w.key() == *key) {
            Some(worktree) => {
                let branch = worktree.head_branch.as_deref();
                let entry = branch.and_then(|name| s.branches.refs.find(&branch_ref(name)));
                let count = entry.and_then(|entry| branch_count(s, entry));
                let age = entry.and_then(|entry| branch_age(s, entry));
                let end = if worktree.is_current {
                    None
                } else {
                    second_button(of, &worktree.name, theme, kit)
                };
                let end = row_end(count, end, theme, kit);
                worktree_row(s, worktree, age, end, theme, kit)
            }
            None => return el(),
        },
        SwitcherRow::Fetched(name) => match s.fetched_request(name) {
            Some(request) => fetched_row(s, of, request, theme, kit),
            None => return el(),
        },
        SwitcherRow::Branch(name) | SwitcherRow::Tag(name) => match s.branches.refs.find(name) {
            Some(entry) => ref_row(s, of, entry, theme, kit),
            None => return el(),
        },
        SwitcherRow::Repository(folder) => match s.listed_repository(folder) {
            Some(repository) => {
                let name = repository.name.clone();
                folder_row(s, name, folder, theme, kit)
            }
            None => return el(),
        },
        SwitcherRow::Folder(root) => {
            let name = format!("Open {}", s.config_paths.display(root));
            let detail = if s.typed_folder_is_inside() {
                "The repository that folder is in"
            } else {
                "A repository on this machine"
            };
            let label = format!("{name}. {detail}");
            lines(
                &FILES_ICON,
                text(name).truncate_middle(),
                text(detail),
                None,
                theme,
                kit,
            )
            .label(label)
        }
        SwitcherRow::OpenFolder => row()
            .gap(8.0)
            .center_y()
            .label("Open a folder")
            .help("Choose the folder of a repository")
            .child(
                icon(&FILES_ICON, 16.0)
                    .color(theme.ink_secondary)
                    .a11y_hidden(),
            )
            .child(
                text("Open a Folder…")
                    .grow(1.0)
                    .min_w(0.0)
                    .font(theme.ui(kit))
                    .color(theme.ink),
            )
            .child(small(OPEN_REPOSITORY_KEY_LABEL.to_string())),
    };
    let card = if of.offers().len() > 1 {
        let of = of.clone();
        card.on_secondary_press(move |_: &mut AppState, at: PointerPress, tx: &mut Tx| {
            row_menu(of.clone(), at, tx);
        })
    } else {
        card
    };
    let pressed = of.clone();
    let mut card = card
        .key(of.key())
        .role("button")
        .checked(chosen)
        .w_full()
        .px(8.0)
        .py(4.0)
        .radius(6.0)
        .fill(if chosen { theme.cursor_bg } else { theme.bg })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.open_switcher_row(&pressed));
    if chosen {
        // A bar and not only a fill: a link in the row stays readable on the card's own.
        card = card.border_sides([0.0, 0.0, 0.0, 2.0], theme.accent);
    }
    card
}

/// **Open a Folder…**, below the list and not in it, so it is in sight however long the list is.
fn open_folder_line(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let chosen = s.switcher_choice() == Some(SwitcherRow::OpenFolder);
    col()
        .w_full()
        .pt(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
        .child(row_el(s, &SwitcherRow::OpenFolder, chosen, theme, kit))
}

/// A repository opened before, with its folder, which tells two of one name apart.
fn folder_row(s: &AppState, name: String, folder: &Path, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = s.config_paths.display(folder);
    let label = format!("Open {name}, {shown}");
    let shown = text(shown).truncate_middle();
    lines(&FILES_ICON, text(name), shown, None, theme, kit).label(label)
}

/// A row of an icon, a name with what it is on the line below, and what can be done to it.
fn two_lines(
    glyph: &'static rune::Icon,
    name: El,
    detail: El,
    end: Option<El>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    lines(glyph, name, detail.truncate(), end, theme, kit)
}

/// [`two_lines`], with `detail` shortened the way its caller chose.
fn lines(
    glyph: &'static rune::Icon,
    name: El,
    detail: El,
    end: Option<El>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .gap(8.0)
        .center_y()
        .child(icon(glyph, 16.0).color(theme.ink_secondary).a11y_hidden())
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(name.truncate().font(theme.ui(kit)).color(theme.ink))
                .child(detail.font(theme.small(kit)).color(theme.muted)),
        )
        .children(end)
}

/// A small button at the right end of a row.
fn end_button(key: String, words: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key(key)
        .role("button")
        .px(8.0)
        .py(3.0)
        .radius(5.0)
        .hover(theme.selected_bg)
        .child(text(words).font(theme.small(kit)).color(theme.muted))
}

/// The right end of a row: how far its branch is from the default branch, and its button.
fn row_end(count: Option<Count>, button: Option<El>, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .gap(6.0)
        .center_y()
        .children(count.map(|count| {
            text(count.short)
                .font(theme.mono_small(kit))
                .color(theme.muted)
        }))
        .children(button)
}

/// The button for the second thing a row offers, the one of `⌘Enter`. `name` is what the row is
/// called.
fn second_button(of: &SwitcherRow, name: &str, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let (key, words, label, help) = match of.offers().get(1)? {
        Offer::Compare => (
            format!("switcher-compare-{}", of.key()),
            "Compare",
            format!("Compare {name} with the base"),
            "Compares it with the base. Nothing is checked out.",
        ),
        _ => (
            format!("switcher-files-{}", of.key()),
            "Files",
            format!("Browse the files of {name}"),
            "The files of the repository as they are there, read-only. Nothing is checked out.",
        ),
    };
    let of = of.clone();
    Some(
        end_button(key, words, theme, kit)
            .label(label)
            .help(help)
            .on_press(move |st: &mut AppState, tx: &mut Tx| {
                if let Some(offer) = of.offers().get(1) {
                    st.take_offer(&of, *offer, tx);
                }
            }),
    )
}

/// How far a branch is from the default branch: as a row draws it, and as it is read out.
struct Count {
    short: String,
    spoken: String,
}

impl Count {
    /// `None` while it is not known whether there will be one.
    fn of(count: Option<AheadBehind>, unavailable: bool, base: Option<&str>) -> Self {
        let (short, spoken) = match count {
            Some(count) => {
                let base = base.unwrap_or("the default branch");
                (
                    count.label_compact(),
                    format!("{}, compared with {base}", count.label()),
                )
            }
            None if unavailable => (
                "n/a".to_string(),
                "ahead and behind are not known".to_string(),
            ),
            None => ("…".to_string(), "ahead and behind are being counted".into()),
        };
        Self { short, spoken }
    }
}

/// The count of a branch that has a commit.
fn branch_count(s: &AppState, entry: &RefEntry) -> Option<Count> {
    let counted = entry.is_branch() && entry.tip_oid.is_some();
    let base = s.branches.base.as_deref();
    counted.then(|| Count::of(entry.ahead, entry.counts_unavailable, base))
}

/// How old the last commit of a branch or tag is, and that nobody has gone on with a branch for
/// long. A tag is meant to stay where it is.
fn branch_age(s: &AppState, entry: &RefEntry) -> Option<String> {
    let age = entry.age_label(s.branches.now)?;
    Some(if entry.stale && entry.is_branch() {
        format!("{age} · stale")
    } else {
        age
    })
}

/// A branch or a tag: how old it is, what it points at, and how far it is from the default
/// branch.
fn ref_row(s: &AppState, of: &SwitcherRow, entry: &RefEntry, theme: &GuiTheme, kit: &Kit) -> El {
    let mut detail: Vec<String> = branch_age(s, entry).into_iter().collect();
    detail.extend(entry.target_label().map(|target| format!("→ {target}")));
    let subject = entry.annotation.as_deref().unwrap_or(&entry.tip_subject);
    if !subject.is_empty() {
        detail.push(subject.to_string());
    }
    detail.extend(entry.tagger.clone());
    let detail = detail.join(" · ");
    let count = branch_count(s, entry);
    let does = match of {
        SwitcherRow::Tag(_) => format!("Browse the files of {}", entry.short_name),
        _ => format!("Compare {} with the base", entry.short_name),
    };
    let mut label = format!("{does}, {detail}");
    if let Some(count) = &count {
        label = format!("{label}, {}", count.spoken);
    }
    let button = second_button(of, &entry.short_name, theme, kit);
    let glyph = match of {
        SwitcherRow::Tag(_) => &TAG_ICON,
        _ => &BRANCH_ICON,
    };
    two_lines(
        glyph,
        linked_text(s, &entry.short_name, theme),
        linked_text(s, &detail, theme),
        Some(row_end(count, button, theme, kit)),
        theme,
        kit,
    )
    .label(label)
}

/// A pull request that is here already: its number, where it goes and how old it is.
fn fetched_row(
    s: &AppState,
    of: &SwitcherRow,
    request: &FetchedPullRequest,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let number = format!("#{}", request.key.number());
    let mut detail = vec![number.clone()];
    // The number alone says which one it is while there is one remote.
    let mut all = s.branches.refs.pull_requests.iter();
    if all.any(|other| other.key.remote() != request.key.remote()) {
        detail.push(request.key.remote().to_string());
    }
    detail.extend(
        request
            .base_branch
            .as_ref()
            .map(|base| format!("into {base}")),
    );
    let age = request.tip_time.map(|time| s.branches.now - time);
    detail.extend(age.map(|age| refs::age_text(age.max(0))));
    let detail = detail.join(" · ");
    let base = s.branches.base.as_deref();
    let count = Count::of(request.ahead, request.counts_unavailable, base);
    let label = format!(
        "Open {}, {detail}, as it was fetched, {}",
        request.title, count.spoken
    );
    let button = second_button(of, &number, theme, kit);
    two_lines(
        &PULL_REQUEST_ICON,
        linked_text(s, &request.title, theme),
        text(detail),
        Some(row_end(Some(count), button, theme, kit)),
        theme,
        kit,
    )
    .label(label)
}

/// What a right click on a row offers, for a reader without the keys of the footer.
fn row_menu(of: SwitcherRow, at: PointerPress, tx: &mut Tx) {
    let mut menu = PopupMenu::new();
    for (index, offer) in of.offers().iter().enumerate() {
        let (id, words) = offer.menu();
        // What shows something else comes first, what copies or leaves the app after it.
        if index > 0 && offer.leaves() && !of.offers()[index - 1].leaves() {
            menu = menu.separator();
        }
        menu = menu.item(PopupItem::new(id, words));
    }
    tx.popup_menu(menu, at, move |st: &mut AppState, picked, tx| {
        let offer = of
            .offers()
            .iter()
            .find(|offer| picked == Some(offer.menu().0));
        if let Some(offer) = offer {
            st.take_offer(&of, *offer, tx);
        }
    });
}

/// The row of an item of the strip: what it is, how far it has come, and **Close**.
fn item_row(s: &AppState, item: &OpenItem, theme: &GuiTheme, kit: &Kit) -> El {
    let id = item.id;
    let title = &item.title;
    let mut detail = vec![match title.kind {
        OpenKind::PullRequest(number) => format!("{} #{number}", title.repository),
        OpenKind::Worktree => format!("{}, checked out", title.repository),
        OpenKind::Comparison => format!("{}, comparison", title.repository),
        OpenKind::Files => format!("{}, files to read", title.repository),
    }];
    let status = s.item_status(item);
    detail.extend(status.files_done().text());
    if status.waiting {
        detail.push("an agent waits for your answer".to_string());
    }
    if let Some(apart) = &item.apart {
        detail.insert(1, apart.clone());
    }
    if s.open_items.active() == Some(id) {
        detail.push("on screen".to_string());
    }
    let close = end_button(format!("switcher-close-{id}"), "✕", theme, kit)
        .label(format!("Close {}", item.spoken()))
        .help("Takes it out of the strip. Nothing else happens to it.")
        .on_press(move |st: &mut AppState| {
            // Another item shows in place of the one on screen, and of the one on its way.
            if st.open_items.active() == Some(id) || st.asked_for_item(id).is_some() {
                st.close_open_pull_request();
            } else {
                st.pending_focus = Some(OPEN_PR_INPUT_KEY);
            }
            st.close_item(id);
        });
    let detail = detail.join(" · ");
    let label = format!("Switch to {}, {detail}", title.name);
    two_lines(
        title.kind.icon(),
        text(title.name.clone()),
        text(detail),
        Some(close),
        theme,
        kit,
    )
    .label(label)
}

/// The keys for what a row offers, in one line.
fn offers_hint(offers: &[Offer]) -> String {
    let (command, files, copy, editor) = if cfg!(target_os = "macos") {
        ("⌘Enter", "⌘B", "⇧⌘C", "⌘E")
    } else {
        ("Ctrl+Enter", "Ctrl+B", "Ctrl+Shift+C", "Ctrl+E")
    };
    let mut hints = Vec::new();
    if offers.len() < 2 {
        hints.push("↑ ↓ choose".to_string());
    }
    for (index, offer) in offers.iter().enumerate() {
        let key = match (index, offer) {
            (0, _) => "Enter",
            (1, _) => command,
            (_, Offer::Files) => files,
            (_, Offer::CopyPath | Offer::CopyName) => copy,
            (_, Offer::Editor) => editor,
            // What a row opens and compares is always one of its first two.
            (_, Offer::Open | Offer::Compare) => continue,
        };
        hints.push(format!("{key} {}", offer.hint()));
    }
    hints.join(" · ")
}

/// What the keys do, and the buttons of what the switcher is busy with.
fn footer(s: &AppState, busy: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let hint = if busy {
        String::new()
    } else {
        s.switcher_choice().map_or_else(
            || "↑ ↓ choose · Enter open".to_string(),
            |row| offers_hint(row.offers()),
        )
    };
    let button = |key: &'static str, words: &'static str| {
        row()
            .key(key)
            .role("button")
            .px(10.0)
            .py(5.0)
            .radius(5.0)
            .fill(theme.panel)
            .child(
                text(words)
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            )
    };
    let mut footer = row().w_full().gap(8.0).center_y().child(
        text(hint)
            .grow(1.0)
            .min_w(0.0)
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted),
    );
    if !busy && s.open_pr.unmatched.is_some() {
        footer = footer.child(
            button(OPEN_PR_CHOOSE_FOLDER_KEY, "Choose its folder…")
                .label("Choose the folder of its clone")
                .border(1.0, theme.accent)
                .on_press(|st: &mut AppState| st.choose_folder_for_pull_request()),
        );
    }
    footer.child(
        button("open-pr-cancel", if busy { "Stop" } else { "Close" })
            .help("Esc")
            .on_press(|st: &mut AppState| st.close_open_pull_request()),
    )
}
