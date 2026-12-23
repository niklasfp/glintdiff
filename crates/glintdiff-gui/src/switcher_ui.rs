//! The switcher: one list of everything the window can show, under the name in the title bar.
//! `⌘L`, `gw`, **+** in the strip and the name itself open it.
//!
//! It lists what is open, pull requests of the Review Queue, the worktrees of the repository and
//! its branches. What is typed filters the list; a number, `owner/repo#123` or a URL is a pull
//! request that can be opened, and the dialog then shows the steps of fetching it.
//!
//! Two modules do what a row asks for: `pull_request_ui` has the text field and everything
//! about fetching a pull request (the dialog is open while [`OpenPullRequestUi::open`] is), and
//! `worktree_ui` what can be done with a worktree. This one has the rows, the cursor and the
//! card.
//!
//! [`OpenPullRequestUi::open`]: crate::pull_request_ui::OpenPullRequestUi::open

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use glintdiff_core::pull_request::PullRequestRef;
use glintdiff_core::refs::{AHEAD_BEHIND_BATCH, AheadBehindTip, RefEntry, RefKind};
use glintdiff_core::review_queue::QueueItemKey;
use rune::{
    Cursor, El, Key, KeyEvent, PointerPress, PopupItem, PopupMenu, ScrollSpec, TextEdit, Tx, col,
    el, icon, row, text,
};
use rune_kit::{Kit, TextInput};

use crate::frame_ui::{BRANCH_ICON, PULL_REQUEST_ICON};
use crate::open_items::OpenItem;
use crate::pull_request_ui::{
    OPEN_PR_CHOOSE_FOLDER_KEY, OPEN_PR_INPUT_KEY, number_repositories, open_pull_request_key,
};
use crate::review_queue_ui::RowOrigin;
use crate::strip_ui::OpenKind;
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
    /// A branch, by its full name.
    Branch(String),
}

impl SwitcherRow {
    /// Whether the row can be chosen.
    pub fn opens(&self) -> bool {
        !matches!(self, Self::Heading(_) | Self::Note(_))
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
            Self::Branch(name) => format!("switcher-branch-{name}"),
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
}

/// The switcher's cursor and its rows.
#[derive(Default)]
pub struct SwitcherUi {
    /// The row the arrow keys chose. `None`: the one `Enter` opens without a choice.
    pub picked: Option<SwitcherRow>,
    rows: RefCell<Option<(Stamp, Rc<Vec<SwitcherRow>>)>>,
    /// Counts the lists that were made, so the drawn one is built again with each.
    made: Cell<u64>,
}

impl AppState {
    // ----- Opening and closing ------------------------------------------------------------

    /// `⌘L`, `gw`, **+** and the name in the title bar: opens the switcher with nothing typed,
    /// or closes it.
    pub fn toggle_switcher(&mut self) {
        if self.open_pr.open {
            self.close_open_pull_request();
            return;
        }
        self.open_switcher();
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

    /// The branches in the list whose distance from the default branch is not counted yet, in
    /// the order they are listed.
    pub(crate) fn switcher_tips(&self) -> Vec<AheadBehindTip> {
        let rows = self.switcher_rows();
        let names = rows.iter().filter_map(|row| match row {
            SwitcherRow::Branch(name) => Some(name),
            _ => None,
        });
        let refs = &self.branches.refs.rows;
        let entries = names.filter_map(|name| refs.iter().find(|entry| entry.full_name == *name));
        entries
            .filter(|entry| entry.ahead.is_none() && !entry.counts_unavailable)
            .filter_map(AheadBehindTip::of)
            .take(AHEAD_BEHIND_BATCH)
            .collect()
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
        let items = self.open_items.items().iter();
        group(
            "OPEN",
            items
                .filter(|item| has(&item.title.spoken()))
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

        // A branch that is checked out in a worktree is that worktree's row, and tags are
        // listed with the branches of History.
        let checked_out: HashSet<&str> = self
            .worktrees
            .iter()
            .filter_map(|w| w.head_branch.as_deref())
            .collect();
        let listed = |entry: &RefEntry| match entry.kind {
            RefKind::LocalBranch => {
                !entry.is_head && !checked_out.contains(entry.short_name.as_str())
            }
            RefKind::RemoteBranch => true,
            RefKind::Tag => false,
        };
        let mut branches: Vec<SwitcherRow> = self
            .branches
            .refs
            .rows
            .iter()
            .filter(|entry| listed(entry) && has(&entry.short_name))
            .map(|entry| SwitcherRow::Branch(entry.full_name.clone()))
            .collect();
        if self.branches.loading && self.branches.refs.rows.is_empty() {
            branches.push(SwitcherRow::Note("Reading the branches…".to_string()));
        } else if self.branches.refs.truncated {
            branches.push(SwitcherRow::Note(
                "There are more branches than are listed here.".to_string(),
            ));
        }
        group("BRANCHES, COMPARED WITH THE BASE", branches);
        rows
    }

    // ----- The choice ---------------------------------------------------------------------

    /// The row `Enter` opens: the one that was chosen while it is in the list, else what was
    /// typed when it is a pull request, else the first row that leads somewhere else.
    pub fn switcher_choice(&self) -> Option<SwitcherRow> {
        let rows = self.switcher_rows();
        if let Some(picked) = &self.switcher.picked
            && rows.contains(picked)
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
        rows.iter().find(|row| row.opens() && !here(row)).cloned()
    }

    /// Moves the choice to the row after or before it. Returns the row it is on.
    fn step_switcher(&mut self, back: bool) -> Option<SwitcherRow> {
        let rows = self.switcher_rows();
        let at = self
            .switcher_choice()
            .and_then(|choice| rows.iter().position(|row| *row == choice));
        let next = match (at, back) {
            (None, false) => rows.iter().find(|row| row.opens()),
            (None, true) => None,
            (Some(at), false) => rows[at + 1..].iter().find(|row| row.opens()),
            (Some(at), true) => rows[..at].iter().rev().find(|row| row.opens()),
        };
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
            SwitcherRow::Branch(name) => self.compare_branch(name),
        }
    }

    /// Says why a row does nothing, and gives the keyboard back to the field: a press on the
    /// row took it.
    pub(crate) fn refuse_in_switcher(&mut self, why: String) {
        self.open_pr.error = Some(why);
        self.pending_focus = Some(OPEN_PR_INPUT_KEY);
    }

    /// Compares the branch `name` with the base of the review on screen: a review of its own,
    /// read from Git, with nothing checked out.
    pub(crate) fn compare_branch(&mut self, name: &str) {
        let base = self.review_base();
        let Some(entry) = self
            .branches
            .refs
            .rows
            .iter()
            .find(|entry| entry.full_name == name)
        else {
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

/// The keys of the open switcher. The card installs it as its key preview too, so they work
/// from the text field: `↑` / `↓` choose a row, `Enter` opens it and `Esc` closes the switcher
/// or stops what it is busy with. On a worktree `⌘Enter` compares its branch, `⇧⌘C` copies its
/// path and `⌘E` opens it in the editor.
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
    if !s.open_pull_request_is_busy()
        && let Some(SwitcherRow::Worktree(key)) = s.switcher_choice()
    {
        match (&e.key, letter.as_str()) {
            (Key::Enter, _) if command => {
                s.compare_worktree(&key);
                return true;
            }
            (_, "c") if e.mods.shift => {
                s.copy_worktree_path(&key, tx);
                return true;
            }
            (_, "e") if !e.mods.shift => {
                s.open_worktree_in_editor(&key);
                return true;
            }
            _ => {}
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
            match s.switcher_choice() {
                Some(row) => s.open_switcher_row(&row),
                // Nothing in the list is what was typed: why it is no pull request either.
                None => s.submit_open_pull_request(),
            }
            true
        }
        Some(step @ (ListKey::Next | ListKey::Previous)) => {
            if let Some(row) = s.step_switcher(step == ListKey::Previous) {
                let first = s.switcher_rows().iter().find(|row| row.opens()).cloned();
                if first.as_ref() == Some(&row) {
                    // All the way up, so the heading above the first row shows too.
                    tx.scroll_to_y(SWITCHER_SCROLL_KEY, 0.0);
                } else {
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
            .placeholder("Find, or type 412, owner/repo#412 or a pull request's address")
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
        if s.workspace.is_none() {
            card = card.child(number_repositories(s, theme, kit));
        }
        card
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
        .virtual_rows_version((s.switcher.made.get(), at, status))
        .no_scroll_anchor();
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
            format!("Open pull request {reference}"),
            TYPED_DETAIL.to_string(),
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
                two_lines(&PULL_REQUEST_ICON, title, detail, None, theme, kit).label(label)
            }
            None => return el(),
        },
        SwitcherRow::Worktree(key) => match s.worktrees.iter().find(|w| w.key() == *key) {
            Some(worktree) => {
                let compare = {
                    let key = key.clone();
                    end_button(format!("switcher-compare-{key}"), "Compare", theme, kit)
                        .label(format!("Compare {} with the base", worktree.name))
                        .help("Compares its branch with the base. Nothing is checked out.")
                        .on_press(move |st: &mut AppState| st.compare_worktree(&key))
                };
                let end = if worktree.is_current { el() } else { compare };
                let key = key.clone();
                worktree_row(s, worktree, end, theme, kit).on_secondary_press(
                    move |_: &mut AppState, at: PointerPress, tx: &mut Tx| {
                        worktree_menu(key.clone(), at, tx);
                    },
                )
            }
            None => return el(),
        },
        SwitcherRow::Branch(name) => {
            let entry = s.branches.refs.rows.iter().find(|r| r.full_name == *name);
            let Some(entry) = entry else { return el() };
            let stale = if entry.stale { "stale · " } else { "" };
            two_lines(
                &BRANCH_ICON,
                entry.short_name.clone(),
                format!("{stale}{}", entry.tip_subject),
                None,
                theme,
                kit,
            )
            .label(format!(
                "Compare {} with the base, {stale}{}",
                entry.short_name, entry.tip_subject
            ))
        }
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

/// A row of an icon, a name with what it is on the line below, and what can be done to it.
fn two_lines(
    glyph: &'static rune::Icon,
    name: String,
    detail: String,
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
                .child(text(name).truncate().font(theme.ui(kit)).color(theme.ink))
                .child(
                    text(detail)
                        .truncate()
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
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

/// What a right click on a worktree offers, for a reader without the keys of the footer.
fn worktree_menu(key: String, at: PointerPress, tx: &mut Tx) {
    let menu = PopupMenu::new()
        .item(PopupItem::new("open", "Open"))
        .item(PopupItem::new("compare", "Compare with Base"))
        .separator()
        .item(PopupItem::new("copy", "Copy Path"))
        .item(PopupItem::new("editor", "Open in Editor"));
    tx.popup_menu(
        menu,
        at,
        move |st: &mut AppState, picked, tx| match picked {
            Some("open") => st.switch_to_worktree(&key),
            Some("compare") => st.compare_worktree(&key),
            Some("copy") => st.copy_worktree_path(&key, tx),
            Some("editor") => st.open_worktree_in_editor(&key),
            _ => {}
        },
    );
}

/// The row of an item of the strip: what it is, how far it has come, and **Close**.
fn item_row(s: &AppState, item: &OpenItem, theme: &GuiTheme, kit: &Kit) -> El {
    let id = item.id;
    let title = &item.title;
    let mut detail = vec![match title.kind {
        OpenKind::PullRequest(number) => format!("{} #{number}", title.repository),
        OpenKind::Worktree => format!("{}, checked out", title.repository),
        OpenKind::Comparison => format!("{}, comparison", title.repository),
    }];
    let status = s.item_status(item);
    detail.extend(status.files_done().text());
    if status.waiting {
        detail.push("an agent waits for your answer".to_string());
    }
    if s.open_items.active() == Some(id) {
        detail.push("on screen".to_string());
    }
    let close = end_button(format!("switcher-close-{id}"), "✕", theme, kit)
        .label(format!("Close {}", title.spoken()))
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
        title.name.clone(),
        detail,
        Some(close),
        theme,
        kit,
    )
    .label(label)
}

/// What the keys do, and the buttons of what the switcher is busy with.
fn footer(s: &AppState, busy: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let hint = if busy {
        String::new()
    } else if matches!(s.switcher_choice(), Some(SwitcherRow::Worktree(_))) {
        if cfg!(target_os = "macos") {
            "Enter open · ⌘Enter compare · ⇧⌘C copy path · ⌘E editor".to_string()
        } else {
            "Enter open · Ctrl+Enter compare · Ctrl+Shift+C copy path · Ctrl+E editor".to_string()
        }
    } else {
        "↑ ↓ choose · Enter open".to_string()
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
            .truncate()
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
