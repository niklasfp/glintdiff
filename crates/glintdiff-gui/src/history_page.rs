//! The page of the History tab: the worktrees, pull requests, branches and tags on the left
//! (`branches_ui.rs`), the commits of the one that is chosen in the middle, and the chosen
//! commit on the right.
//!
//! The commits that are its own stand under a heading of their own, above the ones it builds on
//! ([`HistoryRow`]); the core tells them apart. A line runs beside them, with a dot for each. It
//! is a plain line, not a graph.
//!
//! The commit on the right is the one the cursor of the list is on. A window with no room for
//! both shows it in place of the list ([`AppState::commit_is_beside`]), with the way back.
//!
//! What is listed and asked for is in `history_ui.rs`; this module lays the page out, draws the
//! two panes and has the keys.

use std::borrow::Cow;

use glintdiff_core::focus::FocusPane;
use glintdiff_core::history::{CommitLogEntry, FileHistoryEntry};
use glintdiff_core::refs::BrowseRef;
use rune::{
    Cursor, El, Key, KeyEvent, PointerPress, PopupItem, PopupMenu, TextStyle, Tx, col, el, row,
    text,
};
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::focus_ui::{MAIN_PANE_KEY, pane_region};
use crate::frame_ui::{Panes, WindowTab};
use crate::history_ui::{
    COMMIT_FILTER_KEY, COMMIT_INSPECTOR_KEY, COMMIT_LIST_KEY, COMMIT_SCROLL_KEY,
    COMMITS_SCROLL_KEY, HistoryOf, HistoryRow, InspectorRow,
};
use crate::rows::BranchRow;
use crate::theme::GuiTheme;

/// The chosen commit, where it has a pane of its own beside the list.
pub const COMMIT_PANE_KEY: &str = "commit-pane";
/// The way back from a commit that shows in place of the list.
pub const COMMIT_BACK_KEY: &str = "commit-back";
/// Opens the changes of the commit.
pub const COMMIT_OPEN_KEY: &str = "commit-open-review";
/// Reads the files of the commit.
pub const COMMIT_BROWSE_KEY: &str = "commit-browse";

const COMMIT_WIDTH: f32 = 420.0;
const MIN_COMMIT_WIDTH: f32 = 340.0;
const MAX_COMMIT_WIDTH: f32 = 760.0;
/// The least room the list of commits has beside another pane, and beside a commit.
const MIN_LIST_WIDTH: f32 = 340.0;
const LIST_BESIDE_COMMIT: f32 = 400.0;
/// The line beside the commits, and its dots.
const RAIL_WIDTH: f32 = 18.0;
const DOT: f32 = 9.0;

impl AppState {
    // ----- The layout ---------------------------------------------------------------------

    /// Which panes of the page fit in `room` points. The branches fold away first, then the
    /// commit takes the place of the list; the branches that were asked for (`⌘B`) take the
    /// place of the commit.
    pub(crate) fn history_panes(&self, room: f32) -> Panes {
        let gap = crate::frame_ui::SPLITTER_WIDTH;
        let refs = (!self.frame.history_list_hidden).then_some(self.nav_width);
        let wanted = self.frame.commit_width.unwrap_or(COMMIT_WIDTH);
        // It gives way until the list has its room.
        let commit = |left: f32| {
            let width = wanted.min(left - gap - LIST_BESIDE_COMMIT);
            (width >= MIN_COMMIT_WIDTH.min(wanted)).then_some(width)
        };
        if let Some(refs) = refs {
            let left = room - refs - gap;
            if let Some(commit) = commit(left) {
                return Panes {
                    list: Some(refs),
                    panel: Some(commit),
                };
            }
            // A commit that shows in place of the list has the page to itself.
            let only_list = commit(room).is_none() && !self.history.alone;
            if (self.frame.list_brought_out || only_list) && left >= MIN_LIST_WIDTH {
                return Panes {
                    list: Some(refs),
                    panel: None,
                };
            }
        }
        Panes {
            list: None,
            panel: commit(room),
        }
    }

    /// Whether the page has room for a commit beside the list of commits.
    pub(crate) fn commit_is_beside(&self) -> bool {
        self.tab() == WindowTab::History && self.panes().panel.is_some()
    }

    /// `⌘B` in History: hides or shows the branches. In a window with no room for them they
    /// take the place of the commit, and give it back.
    pub(crate) fn toggle_refs(&mut self) {
        if self.list_shown() {
            match self.frame.list_brought_out {
                true => self.frame.list_brought_out = false,
                false => self.frame.history_list_hidden = true,
            }
        } else {
            self.bring_refs_out();
        }
    }

    pub(crate) fn bring_refs_out(&mut self) {
        self.frame.history_list_hidden = false;
        if !self.list_shown() {
            self.frame.list_brought_out = true;
            self.history.alone = false;
        }
    }

    /// Back from a commit that shows in place of the list.
    pub(crate) fn back_to_commits(&mut self) {
        self.history.alone = false;
        self.keyboard_to(FocusPane::Diff);
    }

    // ----- What can be done with a commit -------------------------------------------------

    /// The commit a key is for: the open one while its pane has the keyboard, else the one the
    /// cursor of the list is on.
    fn commit_for_key(&self) -> Option<String> {
        let open = self.history.inspector.as_ref();
        if self.commit_shows() && self.focused_pane() == self.commit_pane() {
            return open.map(|commit| commit.detail.oid.clone());
        }
        self.history.selected_oid().map(str::to_string)
    }

    /// `b` on a commit: reads the files of the repository as it has them.
    pub fn browse_commit(&mut self, oid: &str) {
        self.request_browse(BrowseRef::of_commit(oid));
    }
}

/// The keys of the History tab beyond the ones that move ([`crate::focus_ui::Move`]). They come
/// before the keys of the window that mean something else on the other tabs.
pub(crate) fn history_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if s.tab() != WindowTab::History || e.mods.cmd || e.mods.ctrl || e.mods.alt {
        return false;
    }
    let pane = s.focused_pane();
    if e.key == Key::Escape {
        return escape(s, pane);
    }
    let Key::Text(t) = &e.key else {
        return false;
    };
    let on_refs = pane == FocusPane::Files;
    match t.as_str() {
        "f" if on_refs => s.focus_branch_filter(tx),
        "o" if on_refs => s.branch_open(),
        "c" if on_refs => s.branch_compare(),
        "b" if on_refs => s.branch_browse(),
        "v" if on_refs => s.branch_view_commits(),
        "y" | "e" if on_refs => {
            let row = s.branch_selected();
            let Some(BranchRow::Worktree(at)) = row else {
                s.status_message = Some("Only a worktree has a folder.".to_string());
                return true;
            };
            if let Some(key) = s.worktrees.get(at).map(|worktree| worktree.key()) {
                match t.as_str() {
                    "y" => s.copy_worktree_path(&key, tx),
                    _ => s.open_worktree_in_editor(&key),
                }
            }
        }
        "b" => {
            if let Some(oid) = s.commit_for_key() {
                s.browse_commit(&oid);
            }
        }
        "f" => tx.focus_when_shown(COMMIT_FILTER_KEY, false),
        "a" => s.history_cycle_scope(),
        "m" => s.history_toggle_merges(),
        "H" => s.history_toggle_file(),
        // The side panel and its keys belong to other tabs.
        "R" | "z" | "U" => {}
        _ => return false,
    }
    true
}

/// `Esc` takes one step back: from the commit to the list, from a file's commits to all.
fn escape(s: &mut AppState, pane: FocusPane) -> bool {
    if s.commit_shows() && pane == s.commit_pane() {
        s.back_to_commits();
    } else if s.history.file_only() && pane == FocusPane::Diff {
        s.history_toggle_file();
    } else {
        return false;
    }
    true
}

/// What a right click on a row of the list on the left offers, for the row under the cursor.
pub(crate) fn ref_menu(s: &AppState, at: PointerPress, tx: &mut Tx) {
    let row = s.branch_selected();
    let mut menu = PopupMenu::new().item(PopupItem::new("open", "Open"));
    if !matches!(row, Some(BranchRow::Item | BranchRow::PullRequest(_))) {
        menu = menu.item(PopupItem::new("compare", "Compare with Base"));
    }
    menu = menu.item(PopupItem::new("browse", "Browse Files"));
    if matches!(row, Some(BranchRow::Worktree(_))) {
        menu = menu
            .separator()
            .item(PopupItem::new("copy", "Copy Path"))
            .item(PopupItem::new("editor", "Open in Editor"));
    }
    let key = match row {
        Some(BranchRow::Worktree(at)) => s.worktrees.get(at).map(|worktree| worktree.key()),
        _ => None,
    };
    tx.popup_menu(menu, at, move |st: &mut AppState, picked, tx| {
        match (picked, &key) {
            (Some("open"), _) => st.branch_open(),
            (Some("compare"), _) => st.branch_compare(),
            (Some("browse"), _) => st.branch_browse(),
            (Some("copy"), Some(key)) => st.copy_worktree_path(key, tx),
            (Some("editor"), Some(key)) => st.open_worktree_in_editor(key),
            _ => {}
        }
    });
}

// ----- Drawing ----------------------------------------------------------------------------

/// What is under the bar of the page beside the branches: the commits and the chosen one, or
/// the one in place of the other.
pub(crate) fn render_page(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    if s.commit_is_beside() {
        let splitter = commit_splitter(theme);
        return vec![
            commits_pane(s, theme, kit),
            splitter,
            commit_beside(s, theme, kit),
        ];
    }
    if s.commit_shows() {
        return vec![render_commit(s, FocusPane::Diff, theme, kit)];
    }
    vec![commits_pane(s, theme, kit)]
}

fn commit_splitter(theme: &GuiTheme) -> El {
    el().key("commit-splitter")
        .w(crate::frame_ui::SPLITTER_WIDTH)
        .h_full()
        .fill(theme.border_subtle.alpha(0.5))
        .cursor(Cursor::ResizeColumn)
        .on_drag(
            |st: &mut AppState, d: &mut rune::Drag, _tx: &mut Tx| match d.phase {
                rune::Phase::Down => d.data = st.panes().panel.unwrap_or(COMMIT_WIDTH),
                rune::Phase::Move | rune::Phase::Up => {
                    let width = (d.data - d.dx).clamp(MIN_COMMIT_WIDTH, MAX_COMMIT_WIDTH);
                    st.frame.commit_width = Some(width);
                }
            },
        )
        .on_double_press(|st: &mut AppState| st.frame.commit_width = None)
}

/// A button of the page.
fn button(
    key: &'static str,
    label: &'static str,
    keys: &'static str,
    help: &'static str,
    primary: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let (fill, ink) = match primary {
        true => (theme.accent, theme.on_accent),
        false => (theme.bar, theme.ink),
    };
    row()
        .key(key)
        .role("button")
        .label(label)
        .help(help)
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(5.0)
        .fill(fill)
        .border(
            1.0,
            if primary {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .cursor(Cursor::Pointer)
        .child(text(label).font(theme.small(kit)).color(ink))
        .children((!keys.is_empty()).then(|| {
            text(keys)
                .font(theme.mono_small(kit))
                .color(if primary {
                    theme.on_accent
                } else {
                    theme.muted
                })
                .a11y_hidden()
        }))
}

fn semibold(theme: &GuiTheme, kit: &Kit) -> TextStyle {
    TextStyle {
        weight: 600.0,
        ..theme.small(kit)
    }
}

/// The names the headings of the list are made of: what is chosen, the words for its own
/// commits, and the branch it builds on.
struct Names {
    chosen: String,
    own: String,
    base: Option<String>,
}

fn names(s: &AppState) -> Names {
    let context = s.workspace.as_ref().map(|ws| &ws.context);
    let base = context.map(|context| context.base_ref.clone());
    let base = base.map(|base| short_ref(&base).to_string());
    let on = |chosen: String| Names {
        own: format!("On {chosen}"),
        base: base.clone(),
        chosen,
    };
    let refs = &s.branches.refs;
    match &s.history.of {
        HistoryOf::Item => {
            let request = s.external.pull_request.as_ref();
            let label = s.history_item_label();
            let number = request.map(|pr| pr.number).or_else(|| {
                let key = s.workspace.as_ref()?.pull_request_key()?;
                Some(key.number())
            });
            let title = context.map(|context| {
                glintdiff_core::pull_request::review_title(context, request).to_string()
            });
            Names {
                chosen: match number {
                    Some(number) => format!("#{number}"),
                    None => title.unwrap_or_default(),
                },
                own: match label {
                    "This branch" => "On this branch".to_string(),
                    label => format!("In {}", label.to_lowercase()),
                },
                base,
            }
        }
        HistoryOf::Worktree(key) => {
            let worktree = s.worktrees.iter().find(|worktree| worktree.key() == *key);
            on(worktree.map_or_else(|| key.clone(), |worktree| worktree.head_label()))
        }
        HistoryOf::PullRequest(key) => {
            let request = refs.pull_requests.iter().find(|pr| pr.key == *key);
            let number = format!("#{}", key.number());
            Names {
                own: format!("In {number}"),
                base: request.and_then(|pr| pr.base_branch.clone()),
                chosen: number,
            }
        }
        HistoryOf::Ref(name) => on(short_ref(name).to_string()),
    }
}

fn short_ref(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/"]
        .into_iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

/// The list in the middle: whose commits it lists and what can be done with that, its filters,
/// and the commits in view.
fn commits_pane(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let history = &s.history;
    let names = names(s);
    let heading = if let Some(file) = &history.file {
        format!("Commits of {}", file.path)
    } else if history.all_branches {
        "Commits of every branch".to_string()
    } else if history.own.as_ref().is_some_and(|own| !own.is_empty()) {
        format!("{} and what it builds on", names.chosen)
    } else {
        names.chosen.clone()
    };
    let title = text(heading)
        .key("commits-heading")
        .truncate()
        .grow(1.0)
        .min_w(80.0)
        .font(theme.ui_semibold(kit))
        .color(theme.ink);
    let chosen_other =
        history.of != HistoryOf::Item && !history.file_only() && !history.all_branches;
    let actions = chosen_other.then(|| {
        [
            button(
                "ref-open",
                "Open",
                "o",
                "Open it as a piece of work (o)",
                false,
                theme,
                kit,
            )
            .on_press(|st: &mut AppState| st.for_listed_ref(AppState::branch_open)),
            button(
                "ref-browse",
                "Browse files",
                "b",
                "Read its files in Code, without checking it out (b)",
                false,
                theme,
                kit,
            )
            .on_press(|st: &mut AppState| st.for_listed_ref(AppState::branch_browse)),
        ]
    });
    let compare = matches!(history.of, HistoryOf::Worktree(_)).then(|| {
        button(
            "ref-compare",
            "Compare",
            "c",
            "Compare its branch with the base of this review (c)",
            false,
            theme,
            kit,
        )
        .on_press(|st: &mut AppState| st.for_listed_ref(AppState::branch_compare))
    });
    let line = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(title)
        .children(actions.into_iter().flatten())
        .children(compare.filter(|_| chosen_other));

    let filter = TextInput::new(&history.filter)
        .label("Commit filter")
        .placeholder("Filter by author or message")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.history.filter)
        .on_change(|_: &mut AppState, _: &mut Tx| {})
        .on_submit(|st: &mut AppState, tx: &mut Tx| {
            st.apply_commit_filter();
            tx.focus_when_shown(MAIN_PANE_KEY, false);
        })
        .on_key(|st: &mut AppState, e: &rune::KeyEvent, tx: &mut Tx| {
            if e.key == rune::Key::Escape {
                st.apply_commit_filter();
                tx.focus_when_shown(MAIN_PANE_KEY, false);
                return true;
            }
            false
        })
        .build(kit);
    let toggle = |key, label, on, help, act: fn(&mut AppState)| {
        crate::code_ui::header_toggle(key, label, on, help, act, theme, kit)
    };
    let filters = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(
            col()
                .key(COMMIT_FILTER_KEY)
                .grow(1.0)
                .min_w(140.0)
                .child(filter),
        )
        .child(toggle(
            "hist-scope",
            "All branches",
            history.all_branches,
            "List the commits of every branch (a)",
            AppState::history_cycle_scope,
        ))
        .child(toggle(
            "hist-merges",
            "Hide merges",
            history.log.query.hide_merges,
            "Leave merge commits out (m)",
            AppState::history_toggle_merges,
        ))
        .child(toggle(
            "hist-file",
            "This file",
            history.file_only(),
            "Only the commits of the file you were on (H)",
            AppState::history_toggle_file,
        ));
    let header = col()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(line)
        .child(filters);

    let list = if history.is_empty() {
        let said = match (history.is_loading(), history.log.query.filters_text()) {
            (true, _) => "Reading the commits…",
            (false, true) => "No commit matches the filter.",
            (false, false) => "There are no commits here.",
        };
        let note = text(said).font(theme.small(kit)).color(theme.muted);
        col().w_full().padding(12.0).child(note)
    } else {
        let estimate = theme.fonts.small.line_height * 2.0 + 14.0;
        let (row_theme, row_kit) = (theme.clone(), kit.clone());
        let own_heading = names.own;
        let before_heading = match &names.base {
            Some(base) => format!("Before it, on {base}"),
            None => "Before it".to_string(),
        };
        col()
            .key(COMMIT_LIST_KEY)
            .w_full()
            .px(8.0)
            .py(6.0)
            .growth(crate::views::rows_land_at_once())
            .virtual_rows(
                history.drawn_len(),
                estimate,
                move |st: &AppState, at| Cow::Owned(st.drawn_key(at)),
                move |st: &AppState, at| match st.history.drawn(at) {
                    HistoryRow::OwnHeading => group_heading(&own_heading, &row_theme, &row_kit),
                    HistoryRow::BeforeHeading => {
                        group_heading(&before_heading, &row_theme, &row_kit)
                    }
                    HistoryRow::Commit(index) => commit_row(st, at, index, &row_theme, &row_kit),
                },
            )
            .virtual_rows_version(s.list_version(history.version))
            .no_scroll_anchor()
            .on_visible_rows(|st: &mut AppState, in_view| {
                let drawn = (st.history.version, st.history.is_loading());
                st.commits_in_view(in_view);
                // A page was asked for, or is there already.
                drawn != (st.history.version, st.history.is_loading())
            })
    };

    let pane = col()
        .key(MAIN_PANE_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme.bg)
        .child(header)
        .child(
            kit.scroll_bar(
                col()
                    .key(COMMITS_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(Default::default())
                    .child(list),
            ),
        );
    pane_region(pane, FocusPane::Diff, "Commits", s, theme)
}

impl AppState {
    /// Does `act` with the branch, worktree or pull request whose commits are listed, whatever
    /// the cursor of the list on the left went to since.
    fn for_listed_ref(&mut self, act: fn(&mut Self)) {
        let of = self.history.of.clone();
        self.branch_row_pressed(of);
        act(self);
    }
}

fn group_heading(said: &str, theme: &GuiTheme, kit: &Kit) -> El {
    text(said.to_string())
        .w_full()
        .truncate()
        .px(4.0)
        .pt(8.0)
        .pb(4.0)
        .font(theme.section_heading(kit))
        .color(theme.muted)
}

/// What a row says of a commit, whichever list it is from.
struct Said<'a> {
    oid: &'a str,
    short_oid: &'a str,
    subject: &'a str,
    author: &'a str,
    at: i64,
    pull_request: Option<&'a glintdiff_core::references::Reference>,
    refs: &'a [glintdiff_core::history::RefDecoration],
    renamed: Option<String>,
}

impl<'a> Said<'a> {
    fn of_log(entry: &'a CommitLogEntry) -> Self {
        Self {
            oid: &entry.oid,
            short_oid: &entry.short_oid,
            subject: &entry.subject,
            author: &entry.author_name,
            at: entry.authored_at,
            pull_request: entry.pull_request.as_ref(),
            refs: &entry.refs,
            renamed: None,
        }
    }

    fn of_file(entry: &'a FileHistoryEntry) -> Self {
        let renamed = entry.old_path.as_ref();
        Self {
            oid: &entry.oid,
            short_oid: &entry.short_oid,
            subject: &entry.subject,
            author: &entry.author_name,
            at: entry.authored_at,
            pull_request: entry.pull_request.as_ref(),
            refs: &[],
            renamed: renamed.map(|old| format!("{old} → {}", entry.path)),
        }
    }
}

/// The line beside the commits and the dot of this one. `first` and `last` end the line.
fn rail(own: bool, first: bool, last: bool, theme: &GuiTheme) -> El {
    let color = if own { theme.accent } else { theme.muted };
    let part = |shown: bool| {
        let line = el().w(2.0).grow(1.0);
        if shown {
            line.fill(color.alpha(0.45))
        } else {
            line
        }
    };
    col()
        .w(RAIL_WIDTH)
        .h_full()
        .items_center()
        .child(part(!first))
        .child(el().size(DOT, DOT).radius(DOT / 2.0).fill(color))
        .child(part(!last))
        .a11y_hidden()
}

/// When a commit was written, with its time of day.
fn said_date(s: &AppState, seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|at| s.clock.date_time(at))
        .unwrap_or_default()
}

/// The commit of row `index`, drawn in place `at` of the list.
fn commit_row(s: &AppState, at: usize, index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let history = &s.history;
    if history.is_more_row(index) {
        return more_row(s, index, theme, kit);
    }
    let said = match &history.file {
        Some(file) => file.get(index).map(Said::of_file),
        None => history.entry(index).map(Said::of_log),
    };
    let Some(said) = said else {
        return el();
    };
    let is_commit = |at: usize| matches!(history.drawn(at), HistoryRow::Commit(_));
    let first = at == 0 || !is_commit(at - 1);
    let last = at + 1 >= history.drawn_len() || !is_commit(at + 1);
    let chosen = index == history.cursor;

    let small = |said: String, color| text(said).font(theme.small(kit)).color(color);
    let mut meta = row().w_full().min_w(0.0).gap(6.0).center_y().child(
        text(said.short_oid.to_string())
            .font(theme.mono_small(kit))
            .color(theme.muted),
    );
    meta = meta.child(
        small(said.author.to_string(), theme.muted)
            .truncate()
            .shrink()
            .min_w(0.0),
    );
    if let Some(renamed) = said.renamed {
        meta = meta.child(small(renamed, theme.muted).truncate().shrink().min_w(0.0));
    }
    if let Some(pr) = said.pull_request {
        meta = meta.child(
            crate::links_ui::link_label(pr.key.clone(), pr.url.as_deref(), theme)
                .key(format!("commit-pr-{}", said.oid))
                .font(theme.small(kit)),
        );
    }
    for reference in said.refs.iter().take(2) {
        meta = meta.child(
            row()
                .shrink()
                .min_w(0.0)
                .px(5.0)
                .radius(4.0)
                .border(1.0, theme.border_subtle)
                .child(
                    text(reference.name.clone())
                        .truncate()
                        .min_w(0.0)
                        .font(theme.mono_small(kit))
                        .color(theme.info),
                ),
        );
    }
    let (pressed, opened) = (said.oid.to_string(), said.oid.to_string());
    let words = col()
        .grow(1.0)
        .min_w(0.0)
        .py(5.0)
        .gap(2.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    crate::links_ui::linked_text(s, said.subject, theme)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.ink),
                )
                .child(small(said_date(s, said.at), theme.muted)),
        )
        .child(meta);
    let row = row()
        .w_full()
        .pr(8.0)
        .gap(6.0)
        .items_stretch()
        .radius(5.0)
        .role("button")
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.history_cursor_to_oid(&pressed);
            st.history_activate();
        })
        .on_double_press(move |st: &mut AppState| {
            st.open_commit_in_review_at(opened.clone(), None);
        })
        .child(rail(history.is_own(index), first, last, theme))
        .child(words);
    match chosen {
        true if s.focused_pane() == FocusPane::Diff => {
            row.fill(theme.selected_bg).border(1.0, theme.border_focus)
        }
        true => row.fill(theme.selected_bg),
        false => row,
    }
}

/// What stands for the commits that are not listed: more of them, or why there are no more.
fn more_row(s: &AppState, index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let said = match (s.history.can_load_at(index), s.history.is_loading()) {
        (_, true) => "Reading more commits…",
        (true, false) => "Read more commits",
        (false, false) => "There are more commits than are listed.",
    };
    let row = text(said)
        .w_full()
        .px(RAIL_WIDTH + 6.0)
        .py(6.0)
        .radius(5.0)
        .font(theme.small(kit))
        .color(theme.info)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            // A row of a list that has since changed is not this row any more.
            if st.history.is_more_row(index) {
                st.history.cursor = index;
                st.history_activate();
            }
        });
    if index == s.history.cursor && s.focused_pane() == FocusPane::Diff {
        row.fill(theme.selected_bg).border(1.0, theme.border_focus)
    } else {
        row
    }
}

/// The pane beside the list: the chosen commit, or that there is none.
fn commit_beside(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    if s.history.inspector.is_some() {
        return render_commit(s, FocusPane::Inspector, theme, kit);
    }
    let waits = s.history.opening.is_some() || s.history.is_loading();
    let said = match waits {
        true => "Reading the commit…",
        false => "Choose a commit to read it here.",
    };
    let pane = col()
        .key(COMMIT_PANE_KEY)
        .w(s.panes().panel.unwrap_or(COMMIT_WIDTH))
        .h_full()
        .padding(16.0)
        .fill(theme.panel)
        .child(text(said).wrap().font(theme.small(kit)).color(theme.muted));
    pane_region(pane, FocusPane::Inspector, "Commit", s, theme)
}

/// The open commit, in the pane beside the list or in the main one.
pub(crate) fn render_commit(s: &AppState, pane: FocusPane, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(commit) = &s.history.inspector else {
        return el();
    };
    let detail = &commit.detail;
    let in_history = s.tab() == WindowTab::History;
    let back = (pane == FocusPane::Diff).then(|| {
        let (label, help) = match in_history {
            true => ("‹ Commits", "Back to the commits (Esc)"),
            false => ("‹ The file", "Back to the file (Esc)"),
        };
        button(COMMIT_BACK_KEY, label, "", help, false, theme, kit).on_press(|st: &mut AppState| {
            match st.tab() {
                WindowTab::History => st.back_to_commits(),
                _ => st.close_commit_over_file(),
            }
        })
    });
    let (opened, browsed) = (detail.oid.clone(), detail.oid.clone());
    let author = format!(
        "{} · {}",
        detail.author_name,
        said_date(s, detail.authored_at)
    );
    let head = col()
        .key("commit-header")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(6.0)
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .children(back.map(|back| row().w_full().child(back)))
        .child(
            crate::links_ui::linked_text(s, &detail.subject, theme)
                .wrap()
                .w_full()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text(author)
                        .truncate()
                        .shrink()
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                )
                .child(
                    text(detail.short_oid.clone())
                        .font(theme.mono_small(kit))
                        .color(theme.muted),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .flex_wrap()
                .child(
                    button(
                        COMMIT_OPEN_KEY,
                        "View its changes",
                        "↵",
                        "Review this commit in Changes (Enter)",
                        true,
                        theme,
                        kit,
                    )
                    .on_press(move |st: &mut AppState| {
                        st.open_commit_in_review_at(opened.clone(), None);
                    }),
                )
                .child(
                    button(
                        COMMIT_BROWSE_KEY,
                        "Browse files here",
                        if in_history { "b" } else { "" },
                        "Read the repository as this commit has it, in Code",
                        false,
                        theme,
                        kit,
                    )
                    .on_press(move |st: &mut AppState| st.browse_commit(&browsed)),
                ),
        );

    let estimate = theme.fonts.small.line_height + 8.0;
    let into = s.frame.commit_scroll.clone();
    let has_keyboard = s.focused_pane() == pane;
    let cursor = commit.cursor;
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let list = col()
        .key(COMMIT_INSPECTOR_KEY)
        .w_full()
        .padding(8.0)
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            commit.len(),
            estimate,
            move |_: &AppState, index| Cow::Owned(format!("commit-line-{index}")),
            move |st: &AppState, index| {
                let on = has_keyboard && index == cursor;
                commit_line(st, index, on, &row_theme, &row_kit)
            },
        )
        .virtual_rows_version(s.list_version(commit.version))
        .on_visible_rows(|st: &mut AppState, in_view| {
            st.history.inspector_in_view = in_view;
            false
        });

    let mut el = col().h_full().fill(theme.panel);
    el = match pane {
        FocusPane::Inspector => el
            .key(COMMIT_PANE_KEY)
            .w(s.panes().panel.unwrap_or(COMMIT_WIDTH)),
        _ => el.key(MAIN_PANE_KEY).grow(1.0).min_w(0.0),
    };
    let el = el.child(head).child(
        kit.scroll_bar(
            col()
                .key(COMMIT_SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(Default::default())
                .on_scroll_offset(move |pos| into.set(pos))
                .child(list),
        ),
    );
    pane_region(el, pane, "Commit", s, theme)
}

fn commit_line(s: &AppState, index: usize, on: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(commit) = &s.history.inspector else {
        return el();
    };
    let Some(line) = commit.get(index) else {
        return el();
    };
    let linked = |said: &str| {
        crate::links_ui::linked_text(s, said, theme)
            .wrap()
            .grow(1.0)
            .min_w(0.0)
            .font(theme.small(kit))
            .color(theme.ink)
    };
    let base = match line {
        InspectorRow::Blank => row().w_full().h(theme.fonts.small.line_height * 0.6),
        InspectorRow::Heading(said) => row().w_full().px(4.0).pt(4.0).pb(4.0).child(
            text(said.clone())
                .font(theme.section_heading(kit))
                .color(theme.muted),
        ),
        InspectorRow::Text(said) => row().w_full().px(4.0).py(1.0).child(linked(said)),
        InspectorRow::Meta(said) => row()
            .w_full()
            .px(4.0)
            .py(2.0)
            .child(linked(said).color(theme.ink_secondary)),
        // The words of a trailer stand in one column, so a list of them reads as a table.
        InspectorRow::Trailer(name, said) => row()
            .w_full()
            .px(4.0)
            .py(2.0)
            .gap(8.0)
            .items_start()
            .child(
                text(name.clone())
                    .w(112.0)
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
            .child(linked(said)),
        InspectorRow::Note(said) => row().w_full().px(4.0).py(2.0).child(
            text(said.clone())
                .wrap()
                .grow(1.0)
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.warn),
        ),
        InspectorRow::File(at) => {
            let Some(file) = commit.detail.files.get(*at) else {
                return el();
            };
            file_line(file, &commit.detail.oid, theme, kit)
        }
        InspectorRow::Parent { oid, short } => {
            let parent = oid.clone();
            row()
                .key(format!("commit-parent-{short}"))
                .role("button")
                .label(format!("Parent {short}"))
                .w_full()
                .px(4.0)
                .py(3.0)
                .gap(6.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.open_commit(parent.clone()))
                .child(text("parent").font(theme.small(kit)).color(theme.muted))
                .child(
                    text(short.clone())
                        .font(theme.mono_small(kit))
                        .color(theme.info),
                )
        }
    };
    if on {
        base.radius(4.0)
            .fill(theme.selected_bg)
            .border(1.0, theme.border_focus)
    } else {
        base
    }
}

/// A file the commit changes: how, its name before its folder, and by how much.
fn file_line(
    file: &glintdiff_core::git::FileChangeStat,
    oid: &str,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let (folder, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
    let (path, rev) = (file.path.clone(), oid.to_string());
    let count = |said: String, color| text(said).font(theme.mono_small(kit)).color(color);
    row()
        .key(format!("commit-file-{}", file.path))
        .role("button")
        .label(format!("{} {}", file.kind.badge(), file.path))
        .w_full()
        .px(4.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.open_commit_in_review_at(rev.clone(), Some(path.clone()));
        })
        .child(count(file.kind.badge().to_string(), theme.info))
        .child(
            text(name.to_string())
                .truncate()
                .shrink()
                .min_w(0.0)
                .font(semibold(theme, kit))
                .color(theme.ink),
        )
        .child(
            text(folder.to_string())
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.muted),
        )
        .child(count(format!("+{}", file.additions), theme.good))
        .child(count(format!("-{}", file.deletions), theme.crit))
}
