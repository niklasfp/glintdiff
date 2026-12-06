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
//! moving the main pane here. The same goes for a pull request thread of the `PR & Jira` tab.

use glintdiff_core::comment_fold;
use glintdiff_core::comment_location::{self, Anchor, AnchorState};
use glintdiff_core::store::{CommentState, ReviewComment};
use rune::{Cursor, El, Tx, col, row, text};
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

impl AppState {
    /// The index in `all_comments` of the comment the tab's cursor is on: the one it was put
    /// on while the list still has it, else the first.
    pub fn comment_cursor_index(&self) -> Option<usize> {
        if self.all_comments.is_empty() {
            return None;
        }
        let kept = self
            .comment_cursor
            .and_then(|id| self.all_comments.iter().position(|c| c.id == id));
        Some(kept.unwrap_or(0))
    }

    /// The comment the tab's cursor is on.
    pub fn cursor_comment(&self) -> Option<&ReviewComment> {
        self.all_comments.get(self.comment_cursor_index()?)
    }

    /// A key of the Comments tab while the side panel has the keyboard. Returns whether the
    /// tab took it: `l` / `→` are left alone.
    pub(crate) fn move_in_comments(&mut self, step: Move, tx: &mut Tx) -> bool {
        let Some(at) = self.comment_cursor_index() else {
            return !matches!(step, Move::Right);
        };
        let last = self.all_comments.len() - 1;
        let to = match step {
            Move::Activate => {
                let id = self.all_comments[at].id;
                self.jump_to_comment(id, Some(tx));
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
        let id = self.all_comments[to].id;
        self.comment_cursor = Some(id);
        tx.scroll_into_view_in(SIDE_PANEL_SCROLL_KEY, comment_card_key(id));
        true
    }

    /// Goes to comment `id` of the review: the diff of its file with the cursor on its line
    /// and its card in view, through the jump the AST Symbols tab makes (`Ctrl-o` goes back).
    /// A comment whose file is not among the changes moves nothing: the status line says so.
    pub fn jump_to_comment(&mut self, id: i64, tx: Option<&mut Tx>) {
        let Some(comment) = self.all_comments.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        self.comment_cursor = Some(id);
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
        if let Some(c) = self.cursor_comment()
            && c.state != CommentState::Resolved
        {
            let id = c.id;
            self.resolve_comment(id);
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
        match self.cursor_comment().map(|c| c.id) {
            Some(id) => self.toggle_comment_fold(id),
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
                .map_while(|r| match r {
                    crate::rows::DiffRow::LineComment { comment, .. } => Some(*comment),
                    _ => None,
                })
                .collect::<Vec<usize>>()
        };
        let mut at = cards_after(row);
        if let Some(hunk) = rows.hunk_at(row)
            && rows.first_line_of_hunk(hunk) == Some(row)
            && let Some(header) = rows.hunk_header_row(hunk)
        {
            at.extend(cards_after(header));
        }
        let under: Vec<&ReviewComment> = at
            .iter()
            .filter_map(|&index| focused.comments.get(index))
            .collect();
        if under.is_empty() {
            self.status_message = Some(FOLD_KEY_HINT.to_string());
            return;
        }
        let fold = !under.iter().all(|c| comment_fold::is_folded(c));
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
                Err(e) => self.status_message = Some(format!("Could not store the fold: {e}")),
            }
        }
    }

    /// `U` in the Comments tab: edits the comment under the cursor.
    pub fn edit_cursor_comment(&mut self) {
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
        if let Some(c) = self.cursor_comment()
            && c.state != CommentState::Open
        {
            let id = c.id;
            self.reopen_comment(id);
        }
    }

    /// Goes to the pull request thread `id` of the `PR & Jira` tab: its line in the diff, when
    /// its file is among the review's changes and the file has that line. A thread on a file
    /// as a whole opens the file. Otherwise the status line says why nothing moved: a remote
    /// thread's place is never guessed.
    pub fn jump_to_pr_thread(&mut self, id: &str, tx: Option<&mut Tx>) {
        let Some(thread) = self
            .external
            .pull_request
            .as_ref()
            .and_then(|pr| pr.threads.iter().find(|t| t.id == id))
            .cloned()
        else {
            return;
        };
        if !self.entries.iter().any(|e| e.stat.path == thread.path) {
            self.status_message = Some(comment_location::not_in_changes_message(&thread.path));
            return;
        }
        // An outdated thread goes to the line it was written on.
        match thread.line.or(thread.original_line) {
            Some(line) => self.navigate_to_line_in_diff(thread.path, line, thread.side, tx),
            None => {
                self.select_file(&thread.path);
                self.status_message =
                    Some(comment_location::thread_without_line_message(&thread.path));
            }
        }
    }
}

/// Characters that fit on a card's location line in a side panel `width` points wide, in a
/// font of `size` points: a monospace character is about 0.58 em wide. The path gets what the
/// place beside it leaves; whatever this misjudges is cut by the text itself.
fn path_chars(width: f32, size: f32) -> usize {
    let room = (width - 48.0).max(0.0);
    ((room / (size * 0.58).max(1.0)) as usize).max(12)
}

/// The Comments tab: the cards, each under the line that says where its comment is.
pub fn render_comments_tab(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut list = col().key("comments-list").w_full().gap(6.0);
    if s.all_comments.is_empty() {
        return list.child(
            text("No review comments yet. Press c to add one.")
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }
    let syn = crate::syntax::syntax_theme(theme, kit);
    let cursor = s.comment_cursor_index();
    let panel_has_keys = s.focused_pane() == glintdiff_core::focus::FocusPane::Inspector;
    let mono = theme.mono_small(kit);
    let budget = path_chars(s.inspector_width, mono.size);
    // Once per frame, not once per card: a review can change many files.
    let changed: std::collections::HashSet<&str> =
        s.entries.iter().map(|e| e.stat.path.as_str()).collect();
    let in_changes = |p: &str| changed.contains(p);
    for (index, c) in s.all_comments.iter().enumerate() {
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
                        .font(mono)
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
        let selected = cursor == Some(index);
        let ring = match (selected, panel_has_keys) {
            (true, true) => theme.border_focus,
            (true, false) => theme.accent.alpha(0.5),
            (false, _) => theme.border_subtle,
        };
        let card = col()
            .key(comment_card_key(id))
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
            .on_background_press_tx(move |st: &mut AppState, tx: &mut Tx| {
                // An id is one of the repository the card was drawn for.
                if st.acts_on_drawn_repository() {
                    st.jump_to_comment(id, Some(tx));
                }
            })
            .child(location)
            .child(crate::views::render_inline_comment_card(
                s,
                c,
                theme,
                kit,
                &syn,
                crate::views::CardPlace::CommentsTab,
            ));
        list = list.child(card);
    }
    list
}

/// What `z` says when there is no comment to fold.
pub const FOLD_KEY_HINT: &str = "z folds a comment card: move the cursor to a line with comments, or to a comment in the Comments tab.";
