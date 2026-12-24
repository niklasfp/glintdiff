//! The Comments tab of the side panel and the jump from a comment to its code.
//!
//! Each card says where its comment is (the file, shortened from the left in a narrow panel,
//! and the line, range, side or kind of anchor, from `glintdiff-core::comment_location`) and
//! marks a comment whose file is not among the review's changes any more. The tab has a
//! cursor, a comment identity (`AppState::comment_cursor`), that `j` / `k` move, `Enter`
//! jumps from and `R` / `o` resolve and reopen. A press on a card's background jumps; its
//! Resolve and Reopen buttons, the links of its body and a selection of its text keep their
//! own meaning.
//!
//! The jump itself is the one the AST Symbols tab, the command palette and the assistant's
//! citations make (`AppState::navigate_to_comment` in `worker.rs`): there is no second way of
//! moving the main pane here. The same goes for a pull request thread of the Overview.

use std::borrow::Cow;
use std::rc::Rc;

use glintdiff_core::comment_fold;
use glintdiff_core::comment_location::{self, Anchor, AnchorState};
use glintdiff_core::providers::PrReviewThread;
use glintdiff_core::review_threads::{self, CommentFilter, CommentItem, CommentKey, ShownThread};
use glintdiff_core::store::{CommentState, ReviewComment};
use glintdiff_core::thread_actions::ThreadAction;
use glintdiff_core::workspace_view::InspectorTab;
use rune::{Cursor, El, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::focus_ui::{Move, SIDE_PANEL_SCROLL_KEY};
use crate::theme::GuiTheme;

/// How many cards a page of the tab is for `Ctrl-d` / `Ctrl-u` and the page keys.
const COMMENT_PAGE_CARDS: usize = 6;

/// The key of the card of comment `id` in the Comments tab.
pub fn comment_card_key(id: i64) -> String {
    format!("comment-card-{id}")
}

/// The key of the card of an entry of the Comments tab.
pub fn entry_card_key(key: &CommentKey) -> String {
    match key {
        CommentKey::Local(id) => comment_card_key(*id),
        CommentKey::GitHub(id) => crate::github_ui::thread_card_key(id),
    }
}

impl AppState {
    /// The index in [`AppState::comment_entries`] of the entry the tab's cursor is on: the
    /// one it was put on while the list still has it, else the first.
    pub fn comment_cursor_index(&self) -> Option<usize> {
        self.cursor_index_in(&self.comment_entries())
    }

    /// The index of the cursor's entry among `entries`, the tab's list as it was worked out.
    fn cursor_index_in(&self, entries: &[CommentItem<'_>]) -> Option<usize> {
        if entries.is_empty() {
            return None;
        }
        let kept = self.comment_cursor.as_ref().and_then(|key| {
            entries
                .iter()
                .position(|e| e.key(&self.all_comments).as_ref() == Some(key))
        });
        Some(kept.unwrap_or(0))
    }

    /// What the tab's cursor is on.
    pub fn cursor_entry(&self) -> Option<CommentKey> {
        let at = self.comment_cursor_index()?;
        self.comment_entries().get(at)?.key(&self.all_comments)
    }

    /// The reviewer's comment the tab's cursor is on; none on a GitHub thread.
    pub fn cursor_comment(&self) -> Option<&ReviewComment> {
        match self.cursor_entry()? {
            CommentKey::Local(id) => self.all_comments.iter().find(|c| c.id == id),
            CommentKey::GitHub(_) => None,
        }
    }

    /// Says that a GitHub thread's comments are edited on GitHub, when the cursor is on one.
    /// Returns whether it was.
    fn cursor_on_github(&mut self) -> bool {
        let on = matches!(self.cursor_entry(), Some(CommentKey::GitHub(_)));
        if on {
            self.status_message = Some(review_threads::ON_GITHUB_MESSAGE.to_string());
        }
        on
    }

    /// A key of the Comments tab while the side panel has the keyboard. Returns whether the
    /// tab took it: `l` / `→` are left alone.
    pub(crate) fn move_in_comments(&mut self, step: Move, tx: &mut Tx) -> bool {
        let Some(at) = self.comment_cursor_index() else {
            return !matches!(step, Move::Right);
        };
        let keys: Vec<CommentKey> = self
            .comment_entries()
            .iter()
            .filter_map(|e| e.key(&self.all_comments))
            .collect();
        let Some(last) = keys.len().checked_sub(1) else {
            return true;
        };
        let to = match step {
            Move::Activate => {
                match keys[at.min(last)].clone() {
                    CommentKey::Local(id) => self.jump_to_comment(id, Some(tx)),
                    CommentKey::GitHub(id) => self.jump_to_thread(&id, Some(tx)),
                }
                return true;
            }
            Move::Right | Move::Left => return false,
            Move::Top => 0,
            Move::Bottom => last,
            step => {
                let delta = step.rows(COMMENT_PAGE_CARDS).unwrap_or(0);
                at.saturating_add_signed(delta).min(last)
            }
        };
        let key = keys[to].clone();
        // The first entry brings the filter chips above it along.
        let shown = if to == 0 && self.github_thread_count() > 0 {
            "comment-filter".to_string()
        } else {
            entry_card_key(&key)
        };
        tx.scroll_into_view_in(SIDE_PANEL_SCROLL_KEY, shown);
        self.comment_cursor = Some(key);
        true
    }

    /// Shows the comments of the file in the pane in the side panel, from the first of them on,
    /// and leaves the pane as it is: a picture has no lines to show them under.
    pub(crate) fn show_comments_of_file(&mut self, tx: &mut Tx) {
        let Some(id) = self.focused.as_ref().and_then(|f| f.comments.first()) else {
            return;
        };
        let key = CommentKey::Local(id.id);
        self.show_panel(InspectorTab::Comments);
        let is_listed = |s: &Self| {
            let mut entries = s.comment_entries().into_iter();
            entries.any(|e| e.key(&s.all_comments).as_ref() == Some(&key))
        };
        if !is_listed(self) {
            self.comment_filter = CommentFilter::All;
        }
        tx.scroll_into_view_in(SIDE_PANEL_SCROLL_KEY, entry_card_key(&key));
        self.comment_cursor = Some(key);
    }

    /// Goes to comment `id` of the review: the diff of its file with the cursor on its line
    /// and its card in view, through the jump the AST Symbols tab makes (`Ctrl-o` goes back).
    /// A comment whose file is not among the changes moves nothing: the status line says so.
    pub fn jump_to_comment(&mut self, id: i64, tx: Option<&mut Tx>) {
        let Some(comment) = self.all_comments.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        self.comment_cursor = Some(CommentKey::Local(id));
        let Some(path) = Anchor::of(&comment).path().map(str::to_string) else {
            self.status_message = Some(comment_location::BRANCH_COMMENT_MESSAGE.to_string());
            return;
        };
        let in_changes = |p: &str| self.entries.iter().any(|e| e.stat.path == p);
        if comment_location::anchor_state(&comment, in_changes) == AnchorState::NotInChanges {
            self.status_message = Some(comment_location::not_in_changes_message(&path));
            return;
        }
        self.navigate_to_comment(path, id, tx);
    }

    /// `R` in the Comments tab: resolves the comment under the cursor (the reviewer's action).
    pub fn resolve_cursor_comment(&mut self) {
        if let Some(id) = self.cursor_thread() {
            self.ask_thread_action(&id, ThreadAction::Resolve);
            return;
        }
        if let Some(c) = self.cursor_comment() {
            let id = c.id;
            if c.state != CommentState::Resolved {
                self.resolve_comment(id);
            } else {
                // Resolved here before its thread on GitHub was read: resolved there now.
                self.follow_published_comment(id, ThreadAction::Resolve);
            }
        }
    }

    /// The chevron of a card in the diff: folds the card of comment `cid` to its heading, or
    /// opens it, whatever the comment's state.
    pub fn toggle_comment_fold(&mut self, cid: i64) {
        if !self.acts_on_drawn_repository() {
            return;
        }
        let Some(collapsed) = self
            .all_comments
            .iter()
            .chain(self.focused.iter().flat_map(|f| f.comments.iter()))
            .find(|c| c.id == cid)
            .map(comment_fold::toggled)
        else {
            return;
        };
        self.set_comment_fold(cid, collapsed);
    }

    /// `z` in the Comments tab: folds or opens the card of the comment under the cursor in
    /// the diff.
    pub fn fold_cursor_comment(&mut self) {
        match self.cursor_entry() {
            Some(CommentKey::Local(id)) => self.toggle_comment_fold(id),
            Some(CommentKey::GitHub(id)) => self.toggle_thread_fold(&id),
            None => self.status_message = Some(FOLD_KEY_HINT.to_string()),
        }
    }

    /// `z` in the main pane: folds the cards drawn under the cursor line, or opens them when
    /// every one of them is folded. They are the cards the rows put there: those of both
    /// sides of the line, and on a hunk's first line also those of the hunk, under its header.
    pub(crate) fn fold_comments_at_cursor(&mut self) {
        if self.main_view_mode != crate::MainViewMode::Diff {
            self.status_message = Some(FOLD_KEY_HINT.to_string());
            return;
        }
        let Some(focused) = &self.focused else {
            return;
        };
        let Some(row) = self.cursor_row() else {
            self.status_message = Some(FOLD_KEY_HINT.to_string());
            return;
        };
        let rows = self.diff_rows();
        let cards_after = |row: usize| {
            rows.rows()
                .iter()
                .skip(row + 1)
                .take_while(|r| r.is_card())
                .copied()
                .collect::<Vec<crate::rows::DiffRow>>()
        };
        let mut cards = cards_after(row);
        if let Some(hunk) = rows.hunk_at(row)
            && rows.first_line_of_hunk(hunk) == Some(row)
            && let Some(header) = rows.hunk_header_row(hunk)
        {
            cards.extend(cards_after(header));
        }
        let at: Vec<usize> = cards
            .iter()
            .filter_map(|r| match r {
                crate::rows::DiffRow::LineComment { comment, .. } => Some(*comment),
                _ => None,
            })
            .collect();
        let threads: Vec<PrReviewThread> = cards
            .iter()
            .filter_map(|r| rows.thread_of_row(*r))
            .filter_map(|placed| self.pr_threads().get(placed.index).cloned())
            .collect();
        let under: Vec<&ReviewComment> = at
            .iter()
            .filter_map(|&index| focused.comments.get(index))
            .collect();
        if under.is_empty() && threads.is_empty() {
            self.status_message = Some(FOLD_KEY_HINT.to_string());
            return;
        }
        let fold = !(under.iter().all(|c| comment_fold::is_folded(c))
            && threads.iter().all(|t| self.thread_folds.is_folded(t)));
        for thread in &threads {
            if self.thread_folds.is_folded(thread) != fold {
                self.thread_folds.toggle(thread);
            }
        }
        let changes: Vec<(i64, Option<bool>)> = under
            .iter()
            .map(|c| {
                (
                    c.id,
                    (fold != comment_fold::folded_by_default(c.state)).then_some(fold),
                )
            })
            .collect();
        for (id, collapsed) in changes {
            self.set_comment_fold(id, collapsed);
        }
    }

    /// Shows the card of comment `cid` as `collapsed` says (`None`: as its state has it) and
    /// stores that. The rows of the diff read it when they are built: no row comes or goes.
    fn set_comment_fold(&mut self, cid: i64, collapsed: Option<bool>) {
        if self.browsing_is_read_only() {
            return;
        }
        let comments = self
            .all_comments
            .iter_mut()
            .chain(self.focused.iter_mut().flat_map(|f| f.comments.iter_mut()));
        for c in comments.filter(|c| c.id == cid) {
            c.fold.collapsed = collapsed;
        }
        if let Some(ws) = &self.workspace {
            match ws.store.set_comment_collapsed(cid, collapsed) {
                // A comment that is not stored (gone meanwhile, or one of a scene) folds on
                // screen only.
                Ok(()) | Err(glintdiff_core::error::CoreError::NotFound(_)) => {}
                Err(e) => self.say_failed(format!("Could not store the fold: {e}")),
            }
        }
    }

    /// `U` in the Comments tab: edits the comment under the cursor.
    pub fn edit_cursor_comment(&mut self) {
        if self.cursor_on_github() {
            return;
        }
        match self.cursor_comment().map(|c| c.id) {
            Some(id) => self.open_comment_editor(id),
            None => {
                self.status_message =
                    Some("U edits the comment under the cursor of the Comments tab.".to_string());
            }
        }
    }

    /// `o` in the Comments tab: reopens the comment under the cursor.
    pub fn reopen_cursor_comment(&mut self) {
        if let Some(id) = self.cursor_thread() {
            self.ask_thread_action(&id, ThreadAction::Reopen);
            return;
        }
        if let Some(c) = self.cursor_comment() {
            let id = c.id;
            if c.state != CommentState::Open {
                self.reopen_comment(id);
            } else {
                self.follow_published_comment(id, ThreadAction::Reopen);
            }
        }
    }

    /// Goes to the pull request thread `id` of the Overview, as the Comments tab does
    /// ([`AppState::jump_to_thread`]).
    pub fn jump_to_pr_thread(&mut self, id: &str, tx: Option<&mut Tx>) {
        self.jump_to_thread(id, tx);
    }
}

/// Characters that fit on a card's location line in a side panel `width` points wide, in a
/// font of `size` points: a monospace character is about 0.58 em wide. The path gets what the
/// place beside it leaves; whatever this misjudges is cut by the text itself.
pub(crate) fn path_chars(width: f32, size: f32) -> usize {
    let room = (width - 48.0).max(0.0);
    ((room / (size * 0.58).max(1.0)) as usize).max(12)
}

/// One card of the tab as its row finds it again: by index, never by reference, because a row
/// is built from the state when it comes into view.
#[derive(Clone, Copy)]
enum CardRow {
    /// A comment of the reviewer's, in `AppState::all_comments`.
    Local(usize),
    /// A thread of the pull request, in `AppState::pr_threads`, with the comment it copies.
    GitHub { at: usize, copy_of: Option<i64> },
}

/// How tall a card is taken to be until it has been laid out.
const CARD_ESTIMATE: f32 = 120.0;

/// The Comments tab: the filter chips when the review has threads from GitHub, then the
/// cards, each under the line that says where its comment or thread is. Only the cards in
/// view are built.
pub fn render_comments_tab(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut tab = col().w_full().gap(6.0);
    // Worked out once for the frame: the chips, the cards and the cursor all read it.
    let comments = s.comment_list();
    if let Some(chips) = crate::github_ui::render_filter_chips(s, &comments, theme, kit) {
        tab = tab.child(chips);
    }
    let entries = &comments.items;
    if entries.is_empty() {
        // Without GitHub threads the filter is All, and this says the review has no comments.
        return tab.child(
            text(comments.filter.empty_sentence())
                .key("comments-empty")
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }
    let cursor = s.cursor_index_in(entries);
    let thread_at: std::collections::HashMap<&str, usize> = s
        .pr_threads()
        .iter()
        .enumerate()
        .map(|(at, thread)| (thread.id.as_str(), at))
        .collect();
    let cards: Vec<CardRow> = entries
        .iter()
        .filter_map(|entry| match entry {
            CommentItem::Local(at) => Some(CardRow::Local(*at)),
            CommentItem::GitHub(shown) => {
                thread_at
                    .get(shown.thread.id.as_str())
                    .map(|&at| CardRow::GitHub {
                        at,
                        copy_of: shown.copy_of,
                    })
            }
        })
        .collect();
    let count = cards.len();
    let cards = Rc::new(cards);
    let keys = cards.clone();
    let style = CardStyle {
        budget: path_chars(s.panel_width(), theme.mono_small(kit).size),
        syn: crate::syntax::syntax_theme(theme, kit),
        theme: theme.clone(),
        kit: kit.clone(),
    };
    tab.child(
        col()
            .key("comments-list")
            .w_full()
            .growth(crate::views::rows_land_at_once())
            .virtual_rows(
                count,
                CARD_ESTIMATE,
                move |st: &AppState, index| {
                    let key = keys.get(index).and_then(|card| match *card {
                        CardRow::Local(at) => {
                            st.all_comments.get(at).map(|c| comment_card_key(c.id))
                        }
                        CardRow::GitHub { at, .. } => st
                            .pr_threads()
                            .get(at)
                            .map(|t| crate::github_ui::thread_card_key(&t.id)),
                    });
                    Cow::Owned(key.unwrap_or_default())
                },
                move |st: &AppState, index| {
                    let selected = cursor == Some(index);
                    let card = match cards.get(index) {
                        Some(CardRow::Local(at)) => st
                            .all_comments
                            .get(*at)
                            .map(|c| comment_card(st, c, selected, &style)),
                        Some(CardRow::GitHub { at, copy_of }) => {
                            st.pr_threads().get(*at).map(|thread| {
                                let shown = ShownThread {
                                    thread,
                                    copy_of: *copy_of,
                                };
                                thread_card(st, shown, selected, &style)
                            })
                        }
                        None => None,
                    };
                    match card {
                        Some(card) => col().w_full().pb(6.0).child(card),
                        None => el(),
                    }
                },
            ),
    )
}

/// What every card of the tab is drawn with, the same for all of a frame.
struct CardStyle {
    budget: usize,
    syn: rune_kit::syntax::SyntaxTheme,
    theme: GuiTheme,
    kit: Kit,
}

/// The frame of a card: its ring and fill say whether the cursor is on it.
fn card_frame(s: &AppState, selected: bool, theme: &GuiTheme) -> El {
    let panel_has_keys = s.focused_pane() == glintdiff_core::focus::FocusPane::Inspector;
    let ring = match (selected, panel_has_keys) {
        (true, true) => theme.border_focus,
        (true, false) => theme.accent.alpha(0.5),
        (false, _) => theme.border_subtle,
    };
    col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .padding(4.0)
        .radius(6.0)
        .border(if selected { 2.0 } else { 1.0 }, ring)
        .fill(if selected {
            theme.selected_bg
        } else {
            theme.panel
        })
        .cursor(Cursor::Pointer)
}

fn comment_card(s: &AppState, c: &ReviewComment, selected: bool, style: &CardStyle) -> El {
    let (theme, kit) = (&style.theme, &style.kit);
    let id = c.id;
    let in_changes = |p: &str| s.entries.iter().any(|e| e.stat.path == p);
    card_frame(s, selected, theme)
        .key(format!("comment-frame-{id}"))
        .on_background_press(move |st: &mut AppState, tx: &mut Tx| {
            // An id is one of the repository the card was drawn for.
            if st.acts_on_drawn_repository() {
                st.jump_to_comment(id, Some(tx));
            }
        })
        .child(comment_location_row(
            c,
            style.budget,
            &in_changes,
            theme,
            kit,
        ))
        .child(crate::views::render_inline_comment_card(
            s,
            c,
            theme,
            kit,
            &style.syn,
            crate::views::CardPlace::CommentsTab,
        ))
}

fn thread_card(s: &AppState, shown: ShownThread<'_>, selected: bool, style: &CardStyle) -> El {
    let (theme, kit) = (&style.theme, &style.kit);
    let thread = shown.thread;
    let id = thread.id.clone();
    let outdated = !s.entries.iter().any(|e| e.stat.path == thread.path);
    let label = review_threads::location_label_within(thread, style.budget);
    let mut location = row()
        .key(format!("thread-location-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            col().min_w(0.0).shrink().clip_rounded(0.0).child(
                text(label)
                    .truncate()
                    .font(theme.mono_small(kit))
                    .color(if outdated { theme.muted } else { theme.accent }),
            ),
        );
    if outdated {
        location = location.child(
            text("not in this diff")
                .key(format!("thread-not-in-diff-{id}"))
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }
    card_frame(s, selected, theme)
        .key(format!("thread-frame-{id}"))
        .on_background_press(move |st: &mut AppState, tx: &mut Tx| {
            if st.acts_on_drawn_repository() {
                st.jump_to_thread(&id, Some(tx));
            }
        })
        .child(location)
        .child(crate::github_ui::render_thread_card(
            s,
            shown,
            None,
            theme,
            kit,
            &style.syn,
            crate::views::CardPlace::CommentsTab,
        ))
}

/// The line over a comment's card in the tab: its file, shortened from the left to what the
/// panel has room for, and its place, marked when its file is not among the changes.
fn comment_location_row(
    c: &ReviewComment,
    budget: usize,
    in_changes: &dyn Fn(&str) -> bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let id = c.id;
    let anchor = Anchor::of(c);
    let outdated = comment_location::anchor_state(c, in_changes) == AnchorState::NotInChanges;
    // The place and the mark keep their room; the path gives way, from the left.
    // The place is in the proportional font, narrower than the path's.
    let beside = (anchor.place().chars().count() + if outdated { 17 } else { 0 }) * 4 / 5 + 2;
    let file_name = anchor
        .path()
        .map_or(0, |p| p.rsplit('/').next().unwrap_or(p).chars().count() + 2);
    let room = budget.saturating_sub(beside).max(file_name);
    let mut location = row()
        .key(format!("comment-location-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y();
    if let Some(path) = anchor.path() {
        location = location.child(
            col().min_w(0.0).shrink().clip_rounded(0.0).child(
                text(comment_location::shorten_path(path, room).into_owned())
                    .truncate()
                    .font(theme.mono_small(kit))
                    .color(if outdated { theme.muted } else { theme.accent }),
            ),
        );
    }
    location = location.child(
        text(anchor.place())
            .font(theme.small(kit))
            .color(theme.muted),
    );
    if outdated {
        location = location.child(
            text("not in this diff")
                .key(format!("comment-outdated-{id}"))
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }
    location
}

/// What `z` says when there is no comment to fold.
pub const FOLD_KEY_HINT: &str = "z folds a comment card: move the cursor to a line with comments, or to a comment in the Comments tab.";
