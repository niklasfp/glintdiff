//! A comment the assistant suggests, where it would be: in the diff, at its line, and in the
//! assistant's panel. Both show the one draft, so an answer in either place is an answer in
//! both. It has a look of its own, a dashed outline, and is no comment of the review until the
//! reviewer adds it.

use glintdiff_core::assistant::panel::{
    ADD_SUGGESTION_LABEL, DISMISS_SUGGESTION_LABEL, EDIT_SUGGESTION_LABEL, SUGGESTED_BY,
    SuggestionAnswer,
};
use glintdiff_core::comment_labels::display_name;
use glintdiff_core::comment_location;
use glintdiff_core::store::{CommentEdit, CommentProposal};
use glintdiff_core::workspace_view::{MainViewMode, WorkspaceView};
use rune::{Cursor, El, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use crate::description_ui::render_comment_body;
use crate::markdown_ui::outline_icon;
use crate::theme::GuiTheme;
use crate::views::{blocking_chip, tag_color, tag_icon};
use crate::{AppState, COMPOSER_INPUT_KEY, EditTarget, LabelPick};

/// The key of the card of suggestion `id` in the diff.
pub fn diff_card_key(id: i64) -> String {
    format!("diff-suggestion-card-{id}")
}

impl AppState {
    /// The drafts that wait for an answer. Both conversations hold the same ones.
    pub(crate) fn suggestions(&self) -> &[CommentProposal] {
        &self.assistant.proposals
    }

    fn suggestion(&self, id: i64) -> Option<&CommentProposal> {
        self.suggestions().iter().find(|draft| draft.id == id)
    }

    /// The drafts the diff can show. One on a line of a version that is not shown is not among
    /// them, as a comment there is not: the line of that number is another one here.
    pub(crate) fn suggestions_in_diff(&self) -> Vec<CommentProposal> {
        let drafts = self.suggestions().iter();
        let drafts = drafts.filter(|_| self.focused_rev.is_none());
        drafts.filter(|d| self.shows_line_of(d)).cloned().collect()
    }

    /// Whether the line `draft` is on is one of the versions that are shown. So is a draft on
    /// no line.
    fn shows_line_of(&self, draft: &CommentProposal) -> bool {
        draft.start_line.is_none()
            || self.workspace.as_ref().is_none_or(|ws| {
                let head = ws.context.head_oid.as_deref();
                ws.context.part.comment_refusal(draft.side, head).is_none()
            })
    }

    /// Takes the drafts of the review as they are stored now, for the panel and the diff.
    pub(crate) fn set_suggestions(&mut self, drafts: Vec<CommentProposal>) {
        let changed = self.assistant.proposals != drafts;
        self.code_assistant.set_proposals(drafts.clone());
        self.assistant.set_proposals(drafts);
        if changed {
            self.main_rows_changed();
        }
    }

    /// The reviewer answered the draft `id`: it is gone from both places at once, and the
    /// conversations keep a line that says what became of it.
    fn suggestion_was_answered(&mut self, id: i64, answer: SuggestionAnswer) {
        for chat in [&mut self.assistant, &mut self.code_assistant] {
            chat.suggestion_answered(id, answer);
        }
        let mut left = self.suggestions().to_vec();
        left.retain(|draft| draft.id != id);
        self.set_suggestions(left);
        // What had the keyboard went with the card. Rune would hand it to a neighbour.
        self.keyboard_to(self.focused_pane());
    }

    /// Whether the draft `id` cannot become a comment now; the status bar says why.
    fn refuses_suggestion(&mut self, id: i64) -> bool {
        if self.browsing_is_read_only() || !self.acts_on_drawn_repository() {
            return true;
        }
        let draft = self.suggestion(id);
        let path = draft.and_then(|draft| draft.path.clone());
        let side = draft.and_then(|draft| draft.start_line.map(|_| draft.side));
        // No draft on a line of a version that is neither end of the review becomes a comment.
        if self.part_refuses_comment(path.as_deref(), side) {
            return true;
        }
        // Nor does one whose file the review no longer changes.
        match self.new_comment_refusal(path.as_deref()) {
            Some(refusal) => {
                self.status_message = Some(refusal);
                true
            }
            None => false,
        }
    }

    /// The file in the pane shows a comment that was just stored.
    fn show_stored_comment(&mut self) {
        self.refresh_entries();
        if let Some(path) = self.selected_path.clone()
            && self.main_view_mode == MainViewMode::Diff
        {
            self.select_file(&path);
        }
    }

    /// **Add to review**: the draft becomes a comment of the reviewer's as it is.
    pub fn accept_proposal(&mut self, id: i64) {
        if self.refuses_suggestion(id) {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let outcome = match ws.store.accept_comment_proposal(id) {
            Ok(_) => {
                self.suggestion_was_answered(id, SuggestionAnswer::Added);
                Ok("Added the suggestion to your comments.".to_string())
            }
            Err(e) => Err(format!("Could not add the suggestion: {e}")),
        };
        self.say_outcome(outcome);
        self.show_stored_comment();
    }

    /// **Dismiss**: the draft becomes no comment.
    pub fn dismiss_proposal(&mut self, id: i64) {
        if self.browsing_is_read_only() || !self.acts_on_drawn_repository() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let outcome = match ws.store.dismiss_comment_proposal(id) {
            Ok(()) => {
                self.suggestion_was_answered(id, SuggestionAnswer::Dismissed);
                Ok("Dismissed the suggestion.".to_string())
            }
            Err(e) => Err(format!("Could not dismiss the suggestion: {e}")),
        };
        self.say_outcome(outcome);
        self.refresh_entries();
    }

    /// **Edit first**: the draft in the comment composer. It stays a draft until it is saved
    /// there.
    pub fn open_suggestion_editor(&mut self, id: i64) {
        if self.refuses_suggestion(id) {
            return;
        }
        if self.is_reloading() {
            // The answer of a switch to another review drops the composer with its text.
            self.status_message = Some(
                "The review is being reloaded. Edit the suggestion when it is done.".to_string(),
            );
            return;
        }
        let Some(draft) = self.suggestion(id).cloned() else {
            return;
        };
        self.composer_label =
            LabelPick::for_edit(&draft.label, draft.blocking, &self.comment_labels);
        self.composer_line = draft.start_line;
        self.composer_side = draft.side;
        self.composer_hunk_hash = draft.hunk_hash;
        self.composer_snippet = draft.snippet;
        self.composer_body = TextEdit::new(draft.body);
        self.composer_editing = Some(EditTarget {
            id,
            path: draft.path,
            suggestion: true,
        });
        self.palette_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        self.composer_open = true;
        self.pending_focus = Some(COMPOSER_INPUT_KEY);
    }

    /// Saves the composer's text and label as the comment the draft `id` becomes. When it
    /// cannot be stored the composer stays open with the text.
    pub(crate) fn submit_edited_suggestion(&mut self, id: i64, edit: &CommentEdit) {
        if self.refuses_suggestion(id) {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        if let Err(e) = ws.store.accept_edited_proposal(id, edit) {
            self.say_failed(format!("Could not add the suggestion: {e}"));
            return;
        }
        self.composer_open = false;
        self.composer_editing = None;
        self.composer_body = TextEdit::default();
        self.suggestion_was_answered(id, SuggestionAnswer::Added);
        self.status_message = Some("Added the edited suggestion to your comments.".to_string());
        self.show_stored_comment();
    }

    /// Goes to the place the draft `id` is about.
    fn go_to_suggestion(&mut self, id: i64, tx: &mut Tx) {
        let Some(draft) = self.suggestion(id) else {
            return;
        };
        let (side, line) = (draft.side, draft.start_line);
        let Some(path) = draft.path.clone() else {
            self.status_message = Some("The suggestion is about the review as a whole.".into());
            return;
        };
        if let Some(line) = line.filter(|_| !self.shows_line_of(draft)) {
            self.status_message = Some(comment_location::line_not_shown_message(&path, line));
            return;
        }
        let hunk = draft.hunk_hash.as_deref().and_then(|hash| {
            let focused = self.focused.as_ref().filter(|f| f.stat.path == path)?;
            comment_location::hunk_line(&focused.diff, hash)
        });
        // Its card is in the diff, and its line is one of the review: Code can show the file as
        // another commit has it.
        let from_code = self.view() == WorkspaceView::Repo;
        if from_code {
            if let Some(here) = self.current_jump_location() {
                self.jump_history.push(here);
            }
            self.enter_view(WorkspaceView::Review);
        }
        match line.map(|line| (side, line)).or(hunk) {
            Some((side, line)) => {
                self.navigate_to_diff_target(path, line, side, !from_code, false, Some(tx))
            }
            // The file as a whole: its card is at the top of the diff.
            None => self.select_file(&path),
        }
    }
}

/// The card in the assistant's panel, with the place it is about, which leads there.
pub(crate) fn render_in_panel(
    s: &AppState,
    draft: &CommentProposal,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let id = draft.id;
    let place = place(draft);
    let link = row()
        .key(format!("assistant-proposal-place-{id}"))
        .role("link")
        .label(format!("Go to {place}"))
        .max_w_full()
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState, tx: &mut Tx| st.go_to_suggestion(id, tx))
        .child(
            text(place.clone())
                .min_w(0.0)
                .truncate()
                .help(crate::tooltips::wrappable(&place))
                .font(theme.mono_small(kit))
                .color(theme.accent),
        );
    card(s, draft, "assistant-proposal", theme, kit)
        .key(format!("assistant-proposal-card-{id}"))
        .child(link)
        .child(body(s, draft, theme, kit))
        .child(answers(id, "assistant-proposal", theme, kit))
}

/// The card in the diff, under the line it is about.
pub(crate) fn render_in_diff(
    s: &AppState,
    draft: &CommentProposal,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    card(s, draft, "diff-suggestion", theme, kit)
        .key(diff_card_key(draft.id))
        .child(body(s, draft, theme, kit))
        .child(answers(draft.id, "diff-suggestion", theme, kit))
}

/// The outline and the heading: the label and, at the right, who suggests it.
fn card(
    s: &AppState,
    draft: &CommentProposal,
    keys: &'static str,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let id = draft.id;
    let color = tag_color(&draft.label, theme);
    let (heading, small) = (theme.ui_semibold(kit), theme.small(kit));
    col()
        .role("group")
        .label(format!("{SUGGESTED_BY}: {}", place(draft)))
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .radius(6.0)
        .fill(theme.accent_secondary.alpha(0.07))
        .border(1.0, theme.accent_secondary)
        .border_dash(4.0, 3.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                // In a narrow panel who suggests it goes on the next line.
                .flex_wrap()
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(tag_icon(
                            s.comment_labels.icon(&draft.label),
                            color,
                            heading.size,
                        ))
                        .child(
                            text(display_name(&draft.label))
                                .key(format!("{keys}-tag-{id}"))
                                .font(heading)
                                .color(color),
                        ),
                )
                .children(
                    draft
                        .blocking
                        .then(|| blocking_chip(format!("{keys}-blocking-{id}"), theme, kit)),
                )
                .child(el().grow(1.0))
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .max_w_full()
                        .child(
                            icon(&SPARK, small.size)
                                .color(theme.accent_secondary)
                                .a11y_hidden(),
                        )
                        .child(
                            text(SUGGESTED_BY)
                                .min_w(0.0)
                                .shrink()
                                .wrap()
                                .font(small)
                                .color(theme.accent_secondary),
                        ),
                ),
        )
}

fn body(s: &AppState, draft: &CommentProposal, theme: &GuiTheme, kit: &Kit) -> El {
    let syntax = crate::syntax::syntax_theme(theme, kit);
    render_comment_body(
        s,
        &draft.body,
        "suggestion-body",
        theme.ui(kit),
        theme,
        kit,
        &syntax,
    )
}

fn answers(id: i64, keys: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    let button = |name: &'static str, label: &'static str, strong: bool| {
        row()
            .key(format!("{keys}-{name}-{id}"))
            .role("button")
            .label(label)
            .px(10.0)
            .py(4.0)
            .radius(5.0)
            .fill(if strong { theme.accent } else { theme.bg })
            .border(1.0, if strong { theme.accent } else { theme.border })
            .cursor(Cursor::Pointer)
            .child(text(label).font(theme.small(kit)).color(if strong {
                theme.on_accent
            } else {
                theme.ink
            }))
    };
    row()
        .w_full()
        .pt(2.0)
        .gap(8.0)
        .flex_wrap()
        .child(
            button("accept", ADD_SUGGESTION_LABEL, true)
                .on_press(move |st: &mut AppState| st.accept_proposal(id)),
        )
        .child(
            button("edit", EDIT_SUGGESTION_LABEL, false)
                .on_press(move |st: &mut AppState| st.open_suggestion_editor(id)),
        )
        .child(
            button("dismiss", DISMISS_SUGGESTION_LABEL, false)
                .on_press(move |st: &mut AppState| st.dismiss_proposal(id)),
        )
}

/// Where the draft is: its file, line or lines, and the side when that is the old one.
fn place(draft: &CommentProposal) -> String {
    match (draft.path.as_deref(), draft.start_line) {
        (None, _) => "The whole review".to_string(),
        (Some(path), None) => path.to_string(),
        (Some(path), Some(start)) => {
            let end = draft.end_line.filter(|&end| end > start).unwrap_or(start);
            comment_location::lines_label(path, draft.side, start, end)
        }
    }
}

/// Whether the draft shows in the diff of `path`.
pub(crate) fn is_on(draft: &CommentProposal, path: &str) -> bool {
    draft.path.as_deref() == Some(path)
}

/// A four-pointed star.
static SPARK: rune::Icon = outline_icon!(
    "glintdiff-suggestion",
    r#"<path d="M8 1.75L9.6 6.4L14.25 8L9.6 9.6L8 14.25L6.4 9.6L1.75 8L6.4 6.4Z"/>"#
);
