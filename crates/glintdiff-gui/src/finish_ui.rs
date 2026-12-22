//! Finish review and Hand off: what the panel beside the diff shows when a piece of work is
//! done with.
//!
//! Finish review sends a review to the host of the pull request. It is a form, not a dialog:
//! the diff beside it stays in use, and what was typed stays when the form is put away. It
//! lists the comments that go out, by the rule the request is built with
//! (`glintdiff_core::providers::publish_sends`), and nothing is sent but by its button, which
//! refuses when the comments stored by then are not the ones it lists.
//!
//! Hand off takes its place for work without a pull request: the open comments as a prompt
//! for a coding agent, or as a file.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use glintdiff_core::comment_fold;
use glintdiff_core::comment_location;
use glintdiff_core::export::{ExportFormat, ExportOptions, render_export};
use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::FileChangeStat;
use glintdiff_core::providers::{
    PublishDefaults, ReviewVerdict, build_publish_request_from_comments, publish_sends,
};
use glintdiff_core::store::{CommentState, DerivedStatus, ReviewComment};
use rune::{
    Color, Cursor, El, FileDialogOptions, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row,
    text,
};
use rune_kit::{Kit, TextArea};

use crate::changes_ui::panel_heading;
use crate::focus_ui::{SIDE_PANEL_KEY, SIDE_PANEL_SCROLL_KEY, pane_region};
use crate::frame_ui::WindowTab;
use crate::theme::GuiTheme;
use crate::views::rows_land_at_once;
use crate::{AppState, InspectorTab, PUBLISH_INPUT_KEY};

/// The choice of the verdict, and its options by [`ReviewVerdict::label`].
pub const VERDICTS_KEY: &str = "finish-verdicts";
/// The list of comments of either form.
pub const FORM_COMMENTS_KEY: &str = "form-comments";
/// The one button that sends the review.
pub const SEND_KEY: &str = "finish-send";
pub const COPY_PROMPT_KEY: &str = "hand-off-copy";
pub const EXPORT_MARKDOWN_KEY: &str = "hand-off-markdown";
pub const EXPORT_JSON_KEY: &str = "hand-off-json";

/// How many lines the summary has at least, and at most before it scrolls.
const SUMMARY_LINES: (usize, usize) = (3, 10);

/// What the panel on the right shows in place of its tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideForm {
    Finish,
    HandOff,
}

/// What Finish review keeps besides the summary.
#[derive(Default)]
pub struct FinishUi {
    /// The verdict the reviewer picked. Until then it follows the comments.
    pub(crate) picked: Option<ReviewVerdict>,
    /// The comment the list's cursor is on.
    pub(crate) cursor: Option<i64>,
    /// The summary of the review that is on its way, back in the form should it not get there.
    sent: Option<TextEdit>,
}

const VERDICTS: [ReviewVerdict; 3] = [
    ReviewVerdict::Comment,
    ReviewVerdict::Approve,
    ReviewVerdict::RequestChanges,
];

fn verdict_key(verdict: ReviewVerdict) -> &'static str {
    match verdict {
        ReviewVerdict::Comment => "verdict-comment",
        ReviewVerdict::Approve => "verdict-approve",
        ReviewVerdict::RequestChanges => "verdict-request-changes",
    }
}

fn counted(n: usize, one: &str, many: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    }
}

impl AppState {
    // ----- Opening ------------------------------------------------------------------------

    /// `P`: what finishes the work that is open. Finish review for a pull request, Hand off
    /// for work that is only on this machine.
    pub fn open_primary_action(&mut self, tx: &mut Tx) {
        if self.primary_form() == SideForm::Finish {
            self.open_publish_modal();
            if self.publish_open {
                tx.focus_when_shown(PUBLISH_INPUT_KEY, false);
                self.pending_focus = None;
            }
        } else {
            self.open_hand_off();
        }
    }

    pub(crate) fn primary_form(&self) -> SideForm {
        if self.external.pull_request.is_some() {
            SideForm::Finish
        } else {
            SideForm::HandOff
        }
    }

    /// The label of the button for it.
    pub(crate) fn primary_action_label(&self) -> &'static str {
        match self.primary_form() {
            SideForm::Finish => "Finish review",
            SideForm::HandOff => "Hand off",
        }
    }

    /// The host of the pull request, as its provider names it.
    fn host_name(&self) -> String {
        let pr = self.external.pull_request.as_ref();
        pr.map_or_else(String::new, |pr| pr.host_name())
    }

    /// Opens Finish review beside the diff, as it was left. The name is older than the form.
    pub fn open_publish_modal(&mut self) {
        if self.browsing_is_read_only() {
            return;
        }
        if self.is_publishing() {
            // One review at a time: the one on its way is answered first.
            self.status_message = Some("A review is already being published.".to_string());
            return;
        }
        if self.is_reloading() {
            // The form would be for the review that is on its way out.
            self.status_message =
                Some("The review is being reloaded. Finish it when that is done.".to_string());
            return;
        }
        if self.external.pull_request.is_none() {
            self.status_message = Some(
                "No pull request is known for this branch. Press S to look for one, or hand \
                 the comments off."
                    .to_string(),
            );
            return;
        }
        self.show_form(SideForm::Finish);
        self.pending_focus = Some(PUBLISH_INPUT_KEY);
    }

    /// Opens Hand off beside the diff.
    pub fn open_hand_off(&mut self) {
        if self.workspace.is_none() {
            return;
        }
        if self.is_reloading() {
            self.status_message =
                Some("The review is being reloaded. Hand off when that is done.".to_string());
            return;
        }
        self.show_form(SideForm::HandOff);
        self.pending_focus = Some(COPY_PROMPT_KEY);
    }

    fn show_form(&mut self, form: SideForm) {
        self.palette_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        if self.tab() != WindowTab::Changes || self.covers_review() {
            self.show_tab(WindowTab::Changes, None);
        }
        self.publish_open = form == SideForm::Finish;
        self.changes.hand_off = form == SideForm::HandOff;
        self.give_panel_its_place();
        self.focus = FocusPane::Inspector;
    }

    // ----- What goes out ------------------------------------------------------------------

    /// What the comments to send say about the verdict.
    pub fn publish_defaults(&self) -> PublishDefaults {
        PublishDefaults::for_comments(&self.all_comments)
    }

    /// The verdict of the form: the one that was picked, else the one the comments ask for.
    pub fn publish_verdict(&self) -> ReviewVerdict {
        self.changes
            .finish
            .picked
            .unwrap_or_else(|| self.publish_defaults().verdict)
    }

    /// The comments `form` lists, as indexes into `all_comments`.
    pub fn form_comments(&self, form: SideForm) -> Vec<usize> {
        let listed = |c: &ReviewComment| match form {
            SideForm::Finish => publish_sends(c),
            SideForm::HandOff => c.state == CommentState::Open,
        };
        (0..self.all_comments.len())
            .filter(|&at| listed(&self.all_comments[at]))
            .collect()
    }

    /// Files of the list that are not reviewed, and how many it has.
    fn files_left(&self) -> (usize, usize) {
        let left = self
            .entries
            .iter()
            .filter(|e| e.status != DerivedStatus::Reviewed)
            .count();
        (left, self.entries.len())
    }

    /// The button of Finish review, drawn for `verdict`: sends the review. One at a time, and
    /// only what the form shows.
    pub fn send_review(&mut self, verdict: ReviewVerdict) {
        let Some(pr) = self.external.pull_request.clone() else {
            self.publish_open = false;
            return;
        };
        if self.is_publishing() {
            self.status_message = Some("A review is already being published.".to_string());
            return;
        }
        if self.is_reloading() {
            // What was confirmed is the review on screen, not the one being resolved.
            self.status_message =
                Some("The review is being reloaded. Send it when that is done.".to_string());
            return;
        }
        if verdict != self.publish_verdict() {
            self.status_message =
                Some("The verdict has changed. Look at it once more, then send.".to_string());
            return;
        }
        let Some(ws) = self.workspace.as_ref().filter(|_| self.has_worker()) else {
            self.publish_open = false;
            return;
        };
        let request = |comments: &[ReviewComment]| {
            build_publish_request_from_comments(
                pr.number,
                verdict,
                &self.publish_summary.text,
                comments,
                &self.comment_labels,
            )
        };
        let listed = request(&self.all_comments);
        // The list is a moment old: a comment can have been saved, resolved or edited since,
        // here or by another program. What is sent is what was read, or nothing.
        let stored = match ws.store.list_comments(ws.session.id, None) {
            Ok(comments) => request(&comments),
            Err(e) => {
                self.status_message = Some(format!("Nothing was sent: {e}"));
                return;
            }
        };
        if stored != listed {
            self.status_message = Some(
                "Nothing was sent: the comments have changed. Look at the list once more, \
                 then send."
                    .to_string(),
            );
            self.refresh_entries();
            return;
        }
        if verdict != ReviewVerdict::Approve
            && listed.comments.is_empty()
            && listed.summary_body.is_empty()
        {
            self.status_message = Some(
                "There is nothing to send yet: write a comment or a summary first.".to_string(),
            );
            return;
        }
        self.publish_open = false;
        self.settle_focus();
        self.changes.finish.sent = Some(std::mem::take(&mut self.publish_summary));
        self.changes.finish.picked = None;
        self.start_publishing(listed);
    }

    /// The host has the review: its text is not needed any more.
    pub(crate) fn review_sent(&mut self) {
        self.changes.finish.sent = None;
    }

    /// The review did not get there: its text is back in the form, unless another one was
    /// begun. Returns whether it is.
    pub(crate) fn review_not_sent(&mut self) -> bool {
        match self.changes.finish.sent.take() {
            Some(text) if self.publish_summary.text.trim().is_empty() => {
                let kept = !text.text.trim().is_empty();
                self.publish_summary = text;
                kept
            }
            _ => false,
        }
    }

    // ----- Hand off -----------------------------------------------------------------------

    /// The open comments as `format`.
    pub fn hand_off_text(&self, format: ExportFormat) -> Option<String> {
        let ws = self.workspace.as_ref()?;
        let files: Vec<(&FileChangeStat, DerivedStatus)> =
            self.entries.iter().map(|e| (&e.stat, e.status)).collect();
        let comments: Vec<ReviewComment> = self
            .form_comments(SideForm::HandOff)
            .into_iter()
            .map(|at| self.all_comments[at].clone())
            .collect();
        let options = ExportOptions {
            format,
            // An agent is told what to do, not how far the review has come.
            include_file_summary: format != ExportFormat::AiPrompt,
            labels: self.comment_labels.clone(),
            ..ExportOptions::default()
        };
        render_export(&ws.context, &files, &comments, &self.external, &options).ok()
    }

    /// The open comments on the clipboard, as a prompt for a coding agent.
    pub fn copy_hand_off_prompt(&mut self, tx: &mut Tx) {
        let count = self.form_comments(SideForm::HandOff).len();
        if count == 0 {
            self.status_message = Some("There are no open comments to hand off.".to_string());
            return;
        }
        if let Some(prompt) = self.hand_off_text(ExportFormat::AiPrompt) {
            tx.copy(prompt);
            self.status_message = Some(format!(
                "Copied {} as a prompt.",
                counted(count, "comment", "comments")
            ));
        }
    }

    fn export_hand_off(&mut self, format: ExportFormat, tx: &mut Tx) {
        let Some(words) = self.hand_off_text(format) else {
            return;
        };
        let name = match format {
            ExportFormat::Json => "review.json",
            _ => "review.md",
        };
        let options = FileDialogOptions {
            title: "Export the open comments".to_string(),
            file_name: Some(name.to_string()),
            ..FileDialogOptions::default()
        };
        tx.save_file(options, move |s: &mut AppState, answer, _| {
            if let Some(path) = answer.ok().and_then(|paths| paths.into_iter().next()) {
                s.save_export(&path, &words);
            }
        });
    }

    /// Writes an export where the reviewer chose, which is never in the repository: nothing
    /// here changes a file there.
    pub(crate) fn save_export(&mut self, path: &Path, words: &str) {
        self.status_message = Some(if self.is_in_repository(path) {
            "Not saved: GlintDiff changes nothing in the repository. Choose a folder outside it."
                .to_string()
        } else {
            match std::fs::write(path, words) {
                Ok(()) => format!("Saved {}.", path.display()),
                Err(e) => format!("Not saved: {e}"),
            }
        });
    }

    fn is_in_repository(&self, path: &Path) -> bool {
        let Some(ws) = &self.workspace else {
            return false;
        };
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        // The file itself can be a link into the repository, or not be there yet. A link to a
        // file that is not there could lead anywhere.
        if path.is_symlink() && !path.exists() {
            return true;
        }
        let at: PathBuf = match (path.canonicalize(), path.parent()) {
            (Ok(file), _) => file,
            (Err(_), Some(folder)) => real(folder),
            (Err(_), None) => path.to_path_buf(),
        };
        at.starts_with(real(&ws.context.workdir))
            || at.starts_with(real(&ws.context.git_common_dir))
    }
}

// ----- Keys -------------------------------------------------------------------------------

/// The keys of the open form that come before those of what has the keyboard in it: `Esc` puts
/// it away, `Tab` goes from one part to the next and past the last to the next pane.
fn form_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(form) = s.side_form() else {
        return false;
    };
    match e.key {
        Key::Escape if s.publish_summary.preedit().is_none() => {
            s.close_side_form();
            s.settle_focus();
            s.pending_focus = Some(s.pane_element_key(s.focused_pane()));
            true
        }
        Key::Tab if s.publish_summary.preedit().is_none() => {
            let back = e.mods.shift;
            let has_comments = !s.form_comments(form).is_empty();
            let mut parts: Vec<&'static str> = match form {
                SideForm::Finish => vec![PUBLISH_INPUT_KEY, VERDICTS_KEY],
                SideForm::HandOff => Vec::new(),
            };
            if has_comments {
                parts.push(FORM_COMMENTS_KEY);
            }
            match form {
                SideForm::Finish => parts.push(SEND_KEY),
                SideForm::HandOff => {
                    parts.extend([COPY_PROMPT_KEY, EXPORT_MARKDOWN_KEY, EXPORT_JSON_KEY]);
                }
            }
            let at = parts.iter().position(|key| tx.focus_within(key));
            let to = match (at, back) {
                (None, false) => Some(0),
                (None, true) => parts.len().checked_sub(1),
                (Some(at), false) => Some(at + 1).filter(|to| *to < parts.len()),
                (Some(at), true) => at.checked_sub(1),
            };
            match to {
                Some(to) => tx.focus(parts[to], true),
                None => return crate::handle_key(s, e, tx),
            }
            true
        }
        _ => false,
    }
}

fn verdicts_key(s: &mut AppState, e: &KeyEvent, _: &mut Tx) -> bool {
    let at = VERDICTS
        .iter()
        .position(|v| *v == s.publish_verdict())
        .unwrap_or(0);
    let to = match &e.key {
        Key::Down | Key::Right => (at + 1) % VERDICTS.len(),
        Key::Up | Key::Left => (at + VERDICTS.len() - 1) % VERDICTS.len(),
        Key::Text(t) if t == " " => at,
        _ => return false,
    };
    s.changes.finish.picked = Some(VERDICTS[to]);
    true
}

fn comments_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(form) = s.side_form() else {
        return false;
    };
    let listed = s.form_comments(form);
    let Some(last) = listed.len().checked_sub(1) else {
        return false;
    };
    let at = s.form_cursor(&listed);
    let to = match &e.key {
        Key::Down => (at + 1).min(last),
        Key::Up => at.saturating_sub(1),
        Key::Home => 0,
        Key::End => last,
        Key::Text(t) if t == "j" => (at + 1).min(last),
        Key::Text(t) if t == "k" => at.saturating_sub(1),
        Key::Enter => {
            let id = s.all_comments[listed[at]].id;
            s.jump_to_comment(id, Some(tx));
            return true;
        }
        _ => return false,
    };
    let id = s.all_comments[listed[to]].id;
    s.changes.finish.cursor = Some(id);
    tx.instant();
    tx.scroll_into_view_in(SIDE_PANEL_SCROLL_KEY, comment_row_key(id));
    true
}

impl AppState {
    /// Where in `listed` the cursor of the form's list is.
    fn form_cursor(&self, listed: &[usize]) -> usize {
        self.changes
            .finish
            .cursor
            .and_then(|id| listed.iter().position(|&at| self.all_comments[at].id == id))
            .unwrap_or(0)
    }
}

/// The key of a comment's row in a form.
pub fn comment_row_key(id: i64) -> String {
    format!("form-comment-{id}")
}

// ----- Drawing ----------------------------------------------------------------------------

/// The panel with the open form, in place of the side panel's tabs.
pub(crate) fn render(form: SideForm, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let (title, label) = match form {
        SideForm::Finish => ("Finish review", "Finish review"),
        SideForm::HandOff => ("Hand off your comments", "Hand off"),
    };
    let listed = s.form_comments(form);
    let body = match form {
        SideForm::Finish => finish_body(s, &listed, theme, kit),
        SideForm::HandOff => hand_off_body(&listed, theme, kit),
    };
    let body = body.children(comment_list(s, listed, theme, kit));
    let pane = col()
        .key(SIDE_PANEL_KEY)
        .w(s.panel_width())
        .h_full()
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 0.0, 1.0], theme.border)
        .on_key_preview(form_key)
        .child(panel_heading(title, AppState::close_side_form, theme, kit))
        .child(
            kit.scroll_bar(
                col()
                    .key(SIDE_PANEL_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(body),
            ),
        )
        .child(match form {
            SideForm::Finish => finish_footer(s, theme, kit),
            SideForm::HandOff => hand_off_footer(theme, kit),
        });
    pane_region(pane, FocusPane::Inspector, label, s, theme)
}

fn heading(words: impl Into<String>, theme: &GuiTheme, kit: &Kit) -> El {
    text(words.into())
        .wrap()
        .font(theme.ui_semibold(kit))
        .color(theme.ink)
}

fn note(words: impl Into<String>, color: Color, theme: &GuiTheme, kit: &Kit) -> El {
    text(words.into())
        .wrap()
        .font(theme.small(kit))
        .color(color)
}

fn finish_body(s: &AppState, listed: &[usize], theme: &GuiTheme, kit: &Kit) -> El {
    let defaults = s.publish_defaults();
    let host = s.host_name();
    let input = TextArea::new(&s.publish_summary)
        .label("Review summary")
        .placeholder("What the review comes to, if you want to say it")
        .width(None)
        .auto_grow(SUMMARY_LINES.0, SUMMARY_LINES.1)
        // Enter is a line break, and no key sends.
        .return_inserts_newline(true)
        .indent_with_tab(false)
        .on_edit(|st: &mut AppState| &mut st.publish_summary)
        .build(kit);
    let inline = build_publish_request_from_comments(
        0,
        s.publish_verdict(),
        "",
        &s.all_comments,
        &s.comment_labels,
    )
    .comments
    .len();
    let mut goes = col().key("finish-goes").w_full().gap(3.0).child(heading(
        match listed.len() {
            0 => "No comments go with it".to_string(),
            n => format!("Goes with it: {}", counted(n, "comment", "comments")),
        },
        theme,
        kit,
    ));
    if inline < listed.len() {
        goes = goes.child(note(
            format!(
                "{} on no line of the diff: written into the summary.",
                listed.len() - inline
            ),
            theme.muted,
            theme,
            kit,
        ));
    }
    if defaults.already_published > 0 {
        goes = goes.child(note(
            format!(
                "{} on {host} already and not sent again.",
                counted(
                    defaults.already_published,
                    "open comment is",
                    "open comments are"
                )
            ),
            theme.muted,
            theme,
            kit,
        ));
    }
    col()
        .key("finish-body")
        .w_full()
        .padding(12.0)
        .gap(12.0)
        .child(col().key(PUBLISH_INPUT_KEY).w_full().child(input))
        .child(verdicts(s, &defaults, theme, kit))
        .children(what_is_left(s, theme, kit))
        .child(goes)
}

fn verdicts(s: &AppState, defaults: &PublishDefaults, theme: &GuiTheme, kit: &Kit) -> El {
    let chosen = s.publish_verdict();
    let (left, _) = s.files_left();
    let blocking = |n: usize| {
        if n == 1 {
            "1 of your comments blocks.".to_string()
        } else {
            format!("{n} of your comments block.")
        }
    };
    let mut group = col()
        .key(VERDICTS_KEY)
        .role("radiogroup")
        .label("Verdict")
        .focusable(true)
        .keyboard_focus_only()
        .radius(6.0)
        .w_full()
        .gap(4.0)
        .on_key(verdicts_key);
    for verdict in VERDICTS {
        let on = verdict == chosen;
        let (name, says, warns) = match verdict {
            ReviewVerdict::Comment => (
                "Comment",
                "Leaves the comments without a verdict.".to_string(),
                false,
            ),
            ReviewVerdict::Approve if defaults.blocking > 0 => {
                ("Approve", blocking(defaults.blocking), true)
            }
            ReviewVerdict::Approve if left > 0 => (
                "Approve",
                format!("{} not reviewed.", counted(left, "file is", "files are")),
                true,
            ),
            ReviewVerdict::Approve => ("Approve", "It can go in as it is.".to_string(), false),
            ReviewVerdict::RequestChanges if defaults.blocking > 0 => {
                ("Request changes", blocking(defaults.blocking), false)
            }
            ReviewVerdict::RequestChanges => (
                "Request changes",
                "Something has to change before it goes in.".to_string(),
                false,
            ),
        };
        let color = verdict_color(verdict, theme);
        group = group.child(
            row()
                .key(verdict_key(verdict))
                .role("radio")
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return()
                .label(format!("{name}. {says}"))
                .checked(on)
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(9.0)
                .center_y()
                .radius(6.0)
                .fill(if on { color.alpha(0.14) } else { theme.bg })
                .border(1.0, if on { color } else { theme.border })
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.changes.finish.picked = Some(verdict))
                .child(
                    row()
                        .w(12.0)
                        .h(12.0)
                        .radius(6.0)
                        .center()
                        .border(1.5, if on { color } else { theme.muted })
                        .children(on.then(|| el().w(6.0).h(6.0).radius(3.0).fill(color))),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text(name).font(theme.ui_semibold(kit)).color(theme.ink))
                        .child(note(
                            says,
                            if warns { theme.warn } else { theme.muted },
                            theme,
                            kit,
                        )),
                ),
        );
    }
    group
}

fn verdict_color(verdict: ReviewVerdict, theme: &GuiTheme) -> Color {
    match verdict {
        ReviewVerdict::Approve => theme.good,
        ReviewVerdict::RequestChanges => theme.crit,
        ReviewVerdict::Comment => theme.accent,
    }
}

/// What the review has not looked at yet: files, and suggestions of the assistant.
fn what_is_left(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let (left, all) = s.files_left();
    let suggestions = s.assistant.proposals.len();
    let part = s
        .workspace
        .as_ref()
        .is_some_and(|ws| !ws.context.part.shows_all());
    if left == 0 && suggestions == 0 && !part {
        return None;
    }
    let line = |words: String, button: Option<El>| {
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                note(words, theme.ink_secondary, theme, kit)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .children(button)
    };
    let mut lines =
        col()
            .key("finish-left")
            .w_full()
            .gap(6.0)
            .child(heading("Not looked at yet", theme, kit));
    if left > 0 {
        lines = lines.child(line(
            format!("{left} of {all} files not reviewed"),
            Some(quiet_button("finish-go-on", "Go on", theme, kit).on_press(
                |st: &mut AppState, tx: &mut Tx| {
                    if st.next_file().is_some_and(|next| next.to_review) {
                        st.open_next_file(tx);
                    }
                    st.focus_pane(FocusPane::Diff, tx);
                },
            )),
        ));
    }
    if part {
        // The list, and so the count above, is of a part of the review.
        lines = lines.child(line(
            "Only a part of the changes is shown: files outside it are not counted.".to_string(),
            None,
        ));
    }
    if suggestions > 0 {
        lines = lines.child(line(
            format!(
                "{} of the assistant not looked at. Nothing of it is sent.",
                counted(suggestions, "suggestion", "suggestions")
            ),
            Some(
                quiet_button("finish-suggestions", "Look", theme, kit)
                    .on_press(|st: &mut AppState| st.show_inspector_tab(InspectorTab::Assistant)),
            ),
        ));
    }
    Some(lines)
}

fn quiet_button(key: &'static str, label: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .px(9.0)
        .py(4.0)
        .radius(5.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .hover_border(theme.accent)
        .cursor(Cursor::Pointer)
        .child(text(label).font(theme.small(kit)).color(theme.ink))
}

fn main_button(
    key: &'static str,
    label: &'static str,
    color: Color,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .px(12.0)
        .py(6.0)
        .radius(6.0)
        .fill(color)
        .cursor(Cursor::Pointer)
        .child(
            text(label)
                .font(theme.ui_semibold(kit))
                .color(theme.on_accent),
        )
}

fn footer() -> El {
    row()
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
}

fn finish_footer(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let verdict = s.publish_verdict();
    let label = match verdict {
        ReviewVerdict::Comment => "Send review",
        ReviewVerdict::Approve => "Approve",
        ReviewVerdict::RequestChanges => "Request changes",
    };
    footer()
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
        .child(
            note(
                format!("Goes to {} as you.", s.host_name()),
                theme.muted,
                theme,
                kit,
            )
            .key("finish-host")
            .grow(1.0)
            .min_w(80.0),
        )
        .child(
            main_button(SEND_KEY, label, verdict_color(verdict, theme), theme, kit)
                .on_press(move |st: &mut AppState| st.send_review(verdict)),
        )
}

fn hand_off_body(listed: &[usize], theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .key("hand-off-body")
        .w_full()
        .padding(12.0)
        .gap(12.0)
        .child(note(
            "Paste them into a coding agent as a prompt. An agent that is connected to \
             GlintDiff over MCP reads them itself, answers them and marks them addressed. Only \
             you resolve them.",
            theme.ink_secondary,
            theme,
            kit,
        ))
        .child(heading(
            match listed.len() {
                0 => "No open comments".to_string(),
                n => counted(n, "open comment", "open comments"),
            },
            theme,
            kit,
        ))
}

fn hand_off_footer(theme: &GuiTheme, kit: &Kit) -> El {
    footer()
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
        .child(
            main_button(COPY_PROMPT_KEY, "Copy as prompt", theme.accent, theme, kit)
                .on_press(|st: &mut AppState, tx: &mut Tx| st.copy_hand_off_prompt(tx)),
        )
        .child(
            quiet_button(EXPORT_MARKDOWN_KEY, "Export Markdown…", theme, kit).on_press(
                |st: &mut AppState, tx: &mut Tx| st.export_hand_off(ExportFormat::Markdown, tx),
            ),
        )
        .child(
            quiet_button(EXPORT_JSON_KEY, "Export JSON…", theme, kit).on_press(
                |st: &mut AppState, tx: &mut Tx| st.export_hand_off(ExportFormat::Json, tx),
            ),
        )
}

/// The comments of the form. A press on one shows it in the diff.
fn comment_list(s: &AppState, listed: Vec<usize>, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if listed.is_empty() {
        return None;
    }
    let cursor = s.form_cursor(&listed);
    let room = ((s.panel_width() - 60.0) / (theme.fonts.small.size * 0.58)).max(12.0) as usize;
    let count = listed.len();
    let listed = Rc::new(listed);
    let height = 2.0 * theme.fonts.small.line_height + 18.0;
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let keys = listed.clone();
    Some(
        col()
            .key(FORM_COMMENTS_KEY)
            .role("listbox")
            .label("Comments")
            .focusable(true)
            .keyboard_focus_only()
            .radius(6.0)
            .w_full()
            .growth(rows_land_at_once())
            .on_key(comments_key)
            .virtual_rows(
                count,
                height,
                move |st: &AppState, index| {
                    let comment = keys.get(index).and_then(|at| st.all_comments.get(*at));
                    Cow::Owned(comment.map_or_else(String::new, |c| comment_row_key(c.id)))
                },
                move |st: &AppState, index| {
                    let comment = listed.get(index).and_then(|at| st.all_comments.get(*at));
                    match comment {
                        Some(comment) => {
                            comment_row(st, comment, index == cursor, room, &row_theme, &row_kit)
                        }
                        None => el(),
                    }
                },
            )
            .no_scroll_anchor(),
    )
}

fn comment_row(
    s: &AppState,
    comment: &ReviewComment,
    under_cursor: bool,
    room: usize,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let id = comment.id;
    let place = comment_location::location_label_within(comment, room);
    let label = s.comment_labels.prefix(&comment.label, comment.blocking);
    let says = comment_fold::first_line(&comment.body);
    let mut words = row().w_full().min_w(0.0).gap(5.0);
    if !label.is_empty() {
        words = words.child(text(label.clone()).font(theme.small(kit)).color(
            if comment.blocking {
                theme.crit
            } else {
                theme.ink_secondary
            },
        ));
    }
    words = words.child(
        text(says.to_string())
            .grow(1.0)
            .min_w(0.0)
            .truncate()
            .font(theme.small(kit))
            .color(theme.ink),
    );
    col().w_full().pb(4.0).child(
        col()
            .key(format!("form-comment-card-{id}"))
            .role("option")
            .label(format!("{place}. {label} {says}"))
            .a11y_selected(under_cursor)
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(5.0)
            .gap(2.0)
            .radius(6.0)
            .fill(theme.bg)
            .border(
                1.0,
                if under_cursor {
                    theme.accent.alpha(0.6)
                } else {
                    theme.border_subtle
                },
            )
            .hover_border(theme.accent)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState, tx: &mut Tx| {
                if st.acts_on_drawn_repository() {
                    st.changes.finish.cursor = Some(id);
                    st.jump_to_comment(id, Some(tx));
                }
            })
            .child(
                text(place)
                    .truncate()
                    .font(theme.mono_small(kit))
                    .color(theme.accent),
            )
            .child(words),
    )
}
