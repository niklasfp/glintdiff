//! A pull request's review threads from GitHub, where the reviewer's own comments are: their
//! cards in the diff and in the Comments tab, the tab's filter (`H`, or its chips), and the
//! jump to a thread.
//!
//! What a thread is shown with, and where, is decided in `glintdiff-core::review_threads`: its
//! place in the diff (never guessed), the copies of comments GlintDiff published (shown once,
//! as the reviewer's card, with the replies under the thread), and whether a card starts
//! folded. Nothing here writes to GitHub or to the store: the buttons of a card that do are
//! `thread_actions_ui.rs`.

use glintdiff_core::providers::PrReviewThread;
use glintdiff_core::review_threads::{
    self, CommentFilter, CommentItem, CommentKey, CommentList, PlacedThread, ShownThread,
    ThreadPlace,
};
use rune::{Cursor, El, Tx, col, row, text};
use rune_kit::Kit;
use rune_kit::syntax::SyntaxTheme;

use crate::AppState;
use crate::description_ui::render_comment_body;
use crate::links_ui::link_label;
use crate::theme::GuiTheme;
use crate::views::CardPlace;

/// The key of the card of GitHub thread `id` in the Comments tab.
pub fn thread_card_key(id: &str) -> String {
    format!("comment-card-gh-{id}")
}

impl AppState {
    /// The review threads of the review's pull request; none without one.
    pub fn pr_threads(&self) -> &[PrReviewThread] {
        self.external
            .pull_request
            .as_ref()
            .map_or(&[], |pr| pr.threads.as_slice())
    }

    /// The threads of the file in the pane, each with its place in the file's diff. Read from
    /// what `focused` and the context hold, so the rows built from it change only with them.
    pub fn threads_in_pane(&self) -> Vec<PlacedThread> {
        let (Some(focused), threads) = (&self.focused, self.pr_threads()) else {
            return Vec::new();
        };
        // A thread is on a line of the review, not of what one commit changed.
        if threads.is_empty() || self.focused_rev.is_some() {
            return Vec::new();
        }
        review_threads::placed_in_file(
            threads,
            &focused.comments,
            &self.comment_labels,
            &focused.stat.path,
            &focused.diff,
        )
    }

    /// The Comments tab's list under its filter, worked out once: its entries, how many
    /// GitHub threads there are and the filter that applies.
    pub fn comment_list(&self) -> CommentList<'_> {
        review_threads::comment_list(
            &self.all_comments,
            self.pr_threads(),
            &self.comment_labels,
            self.comment_filter,
        )
    }

    /// The entries of the Comments tab under its filter.
    pub fn comment_entries(&self) -> Vec<CommentItem<'_>> {
        self.comment_list().items
    }

    /// How many GitHub threads the Comments tab can list.
    pub fn github_thread_count(&self) -> usize {
        review_threads::shown_threads(self.pr_threads(), &self.all_comments, &self.comment_labels)
            .len()
    }

    /// `H`: the Comments tab lists the next set of comments (all, the reviewer's, GitHub's).
    /// Without GitHub threads there is nothing to pick between, and `H` does nothing.
    pub fn cycle_comment_filter(&mut self) {
        if self.github_thread_count() == 0 {
            return;
        }
        self.set_comment_filter(self.comment_filter.next());
    }

    /// Lists `filter`'s comments in the Comments tab, and says so.
    pub fn set_comment_filter(&mut self, filter: CommentFilter) {
        self.comment_filter = filter;
        self.status_message = Some(format!("Comments: {}", filter.label()));
    }

    /// The app shows another review: the folds made by hand and the filter picked belonged
    /// to the one left behind.
    pub(crate) fn threads_review_changed(&mut self) {
        self.thread_folds.clear();
        self.comment_filter = CommentFilter::All;
        // The reply being written and the kept replies were to the threads left behind.
        self.thread_actions.review_changed();
        self.thread_dialog = None;
        self.thread_reply = rune::TextEdit::default();
    }

    /// The thread of the review's pull request with the host's id `id`.
    pub fn pr_thread(&self, id: &str) -> Option<&PrReviewThread> {
        self.pr_threads().iter().find(|t| t.id == id)
    }

    /// Folds the card of thread `id`, or opens it. Kept in memory for this review only.
    pub fn toggle_thread_fold(&mut self, id: &str) {
        if let Some(thread) = self.pr_thread(id).cloned() {
            self.thread_folds.toggle(&thread);
        }
    }

    /// Goes to GitHub thread `id`: the diff of its file, with the cursor on its line and its
    /// card in view, through the jump every other place makes. A thread whose file is not
    /// among the changes moves nothing, and one without a line in the diff shows its card at
    /// the top of the file with the reason; the status line says which.
    pub fn jump_to_thread(&mut self, id: &str, tx: Option<&mut Tx>) {
        let Some(path) = self.pr_thread(id).map(|t| t.path.clone()) else {
            return;
        };
        self.comment_cursor = Some(CommentKey::GitHub(id.to_string()));
        if !self.entries.iter().any(|e| e.stat.path == path) {
            self.status_message = Some(glintdiff_core::comment_location::not_in_changes_message(
                &path,
            ));
            return;
        }
        self.navigate_to_thread(path, id.to_string(), tx);
    }
}

/// A small chip on a card's heading.
fn chip(key: String, label: &str, color: rune::Color, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .px(5.0)
        .py(1.0)
        .radius(4.0)
        .fill(color.alpha(0.15))
        .child(text(label).key(key).font(theme.small(kit)).color(color))
}

/// The chevron that folds the card of thread `id` in the diff.
fn fold_button(id: &str, folded: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let (arrow, help) = if folded {
        ("▸", "Open the thread (z)")
    } else {
        ("▾", "Fold the thread (z)")
    };
    let owned = id.to_string();
    row()
        .key(format!("thread-fold-btn-{id}"))
        .role("button")
        .label(help)
        .help(help)
        .px(4.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            if st.acts_on_drawn_repository() {
                st.toggle_thread_fold(&owned);
            }
        })
        .child(text(arrow).font(theme.ui_semibold(kit)).color(theme.muted))
}

/// The card of a GitHub thread: in the diff (where it folds, and says why it is not on a
/// line when it has none there) or in the Comments tab (whole). `place` is where the diff put
/// it.
pub(crate) fn render_thread_card(
    s: &AppState,
    shown: ShownThread<'_>,
    place: Option<ThreadPlace>,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
    card_place: CardPlace,
) -> El {
    let thread = shown.thread;
    let id = thread.id.as_str();
    let comments = shown.comments();
    let folded = card_place == CardPlace::Diff && s.thread_folds.is_folded(thread);
    let author = comments.first().map(|c| c.author.as_str()).unwrap_or("");
    let url = thread
        .comments
        .first()
        .and_then(|c| c.url.as_deref())
        .or_else(|| comments.first().and_then(|c| c.url.as_deref()))
        .filter(|u| glintdiff_core::references::is_http_url(u));

    let heading = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .children((card_place == CardPlace::Diff).then(|| fold_button(id, folded, theme, kit)))
        .child(chip(
            format!("thread-github-{id}"),
            "GitHub",
            theme.github_border,
            theme,
            kit,
        ))
        .children((!author.is_empty()).then(|| {
            text(format!("@{author}"))
                .key(format!("thread-author-{id}"))
                .font(theme.ui_semibold(kit))
                .color(theme.ink_secondary)
        }))
        .children(thread.is_resolved.then(|| {
            chip(
                format!("thread-resolved-{id}"),
                "Resolved",
                theme.good,
                theme,
                kit,
            )
        }))
        .children(thread.is_outdated.then(|| {
            chip(
                format!("thread-outdated-{id}"),
                "Outdated",
                theme.warn,
                theme,
                kit,
            )
        }))
        .child(el_grow())
        .child(crate::thread_actions_ui::thread_action_buttons(
            s, thread, theme, kit,
        ))
        .children(url.map(|url| {
            link_label("Open on GitHub", Some(url), theme)
                .key(format!("thread-open-{id}"))
                .help("Open the thread on the pull request's page")
                .font(theme.small(kit))
        }));

    let mut card = col()
        .key(format!("thread-card-{id}"))
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(4.0)
        .fill(theme.comment_bg)
        // The outline tells a thread from GitHub from the reviewer's own comments.
        .border(1.0, theme.github_border)
        .child(heading);

    if let Some(ThreadPlace::Unplaced(why)) = place {
        card = card.child(
            text(why.sentence())
                .key(format!("thread-unplaced-{id}"))
                .wrap()
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }
    if shown.copy_of.is_some() {
        card = card.child(
            text("Replies to your published comment")
                .key(format!("thread-replies-to-{id}"))
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }
    if folded {
        return card.child(
            text(shown.folded_line())
                .key(format!("thread-folded-{id}"))
                .truncate()
                .min_w(0.0)
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }
    for (index, comment) in comments.iter().enumerate() {
        card = card.child(
            col()
                .key(format!("thread-comment-{id}-{index}"))
                .w_full()
                .min_w(0.0)
                .pl(if index == 0 { 0.0 } else { 12.0 })
                .gap(2.0)
                .child(
                    row()
                        .gap(6.0)
                        .children((index > 0).then(|| {
                            text(format!("↳ @{}", comment.author))
                                .font(theme.small(kit))
                                .color(theme.muted)
                        }))
                        .child(
                            text(s.clock.short(comment.created_at))
                                .key(format!("thread-time-{id}-{index}"))
                                .help(s.clock.full(comment.created_at))
                                .font(theme.small(kit))
                                .color(theme.muted),
                        ),
                )
                .child(render_comment_body(
                    s,
                    &comment.body,
                    "thread-comment-body",
                    if index == 0 {
                        theme.ui(kit)
                    } else {
                        theme.small(kit)
                    },
                    theme,
                    kit,
                    syn,
                )),
        );
    }
    card
}

fn el_grow() -> El {
    rune::el().grow(1.0)
}

/// The chips that pick which comments the Comments tab lists, with how many there are. Shown
/// only when the review has threads from GitHub.
pub(crate) fn render_filter_chips(
    s: &AppState,
    list: &CommentList<'_>,
    theme: &GuiTheme,
    kit: &Kit,
) -> Option<El> {
    let github = list.github_threads;
    if github == 0 {
        return None;
    }
    let mut chips = row()
        .key("comment-filter")
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap();
    for filter in CommentFilter::ALL {
        let active = list.filter == filter;
        chips = chips.child(
            row()
                .key(format!("comment-filter-{}", filter.label().to_lowercase()))
                .role("button")
                .label(format!("Show {} comments", filter.label()))
                .help("Which comments to list (H)")
                .px(8.0)
                .py(2.0)
                .radius(10.0)
                .fill(if active { theme.selected_bg } else { theme.bar })
                .border(
                    1.0,
                    if active {
                        theme.accent
                    } else {
                        theme.border_subtle
                    },
                )
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.set_comment_filter(filter))
                .child(
                    text(filter.label())
                        .font(theme.small(kit))
                        .color(if active { theme.accent } else { theme.muted }),
                ),
        );
    }
    let count = review_threads::count_label(s.all_comments.len(), github).unwrap_or_default();
    Some(
        chips.child(el_grow()).child(
            text(count)
                .key("comment-count")
                .font(theme.small(kit))
                .color(theme.muted),
        ),
    )
}
