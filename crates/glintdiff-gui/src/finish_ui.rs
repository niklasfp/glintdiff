//! Finish review and Hand off: what the panel beside the diff shows when a piece of work is
//! done with.
//!
//! Finish review sends a review to the host of the pull request. It is a form, not a dialog:
//! the diff beside it stays in use, and what was typed stays when the form is put away. It
//! lists the comments that go out, by the rule the request is built with
//! (`glintdiff_core::providers::publish_sends`), and nothing is sent but by its button, which
//! refuses when the comments stored by then are not the ones it lists. A review goes to the
//! pull request its form was started for ([`WrittenFor`]) or nowhere: when the review on
//! screen is of another one by then, the button is off until the reviewer has said, with a
//! button of its own, that the words are for that one.
//!
//! Hand off takes its place for work without a pull request: the open comments as a prompt
//! for a coding agent, or as a file.

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;

use glintdiff_core::comment_fold;
use glintdiff_core::comment_location;
use glintdiff_core::export::{ExportFormat, ExportOptions, ExportProgress, render_export};
use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::FileChangeStat;
use glintdiff_core::providers::{
    PublishDefaults, PublishReviewRequest, PullRequestInfo, REVIEW_NOT_SENT, REVIEW_ON_ITS_WAY,
    RepositoryAddress, ReviewVerdict, belongs_to_another, build_publish_request_from_comments,
    changed_since_shown, outside_sentence, publish_sends,
};
use glintdiff_core::pull_request::without_pull_request;
use glintdiff_core::store::{CommentState, DerivedStatus, ReviewComment};
use glintdiff_core::worker::WorkerReq;
use rune::{
    Color, Cursor, El, FileDialogOptions, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row,
    text,
};
use rune_kit::{Kit, TextArea};

use crate::changes_ui::panel_heading;
use crate::focus_ui::{SIDE_PANEL_KEY, SIDE_PANEL_SCROLL_KEY, pane_region};
use crate::frame_ui::WindowTab;
use crate::theme::GuiTheme;
use crate::unsaved_ui::Unsaved;
use crate::views::rows_land_at_once;
use crate::{AppState, InspectorTab, PUBLISH_INPUT_KEY};

/// The choice of the verdict, and its options by [`ReviewVerdict::label`].
pub const VERDICTS_KEY: &str = "finish-verdicts";
/// The list of comments of either form.
pub const FORM_COMMENTS_KEY: &str = "form-comments";
/// The one button that sends the review.
pub const SEND_KEY: &str = "finish-send";
/// Takes another pull request for what was typed for the form's own. It sends nothing.
pub const USE_FOR_KEY: &str = "finish-use-for";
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
    /// The pull request the form was started for. It stays while there are words or a picked
    /// verdict, whatever hides the form or is read meanwhile, and only the reviewer changes it
    /// ([`AppState::use_for`]).
    written_for: Option<WrittenFor>,
    /// The comment the list's cursor is on.
    pub(crate) cursor: Option<i64>,
    /// The words of the review that is on its way.
    on_its_way: Option<UnsentReview>,
    /// The words of reviews that did not get there, until their form is opened again.
    not_sent: Vec<UnsentReview>,
    /// Said once more when the switch is done that a review failed during.
    failure: Option<String>,
}

/// The pull request a review is written for. A number alone does not say which one that is.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WrittenFor {
    number: u64,
    /// `None` when the address of the pull request does not say it.
    repository: Option<RepositoryAddress>,
    host_name: String,
}

impl WrittenFor {
    fn of(pr: &PullRequestInfo) -> Self {
        Self {
            number: pr.number,
            repository: RepositoryAddress::of(pr),
            host_name: pr.host_name(),
        }
    }

    fn is(&self, pr: Option<&PullRequestInfo>) -> bool {
        belongs_to_another(self.number, self.repository.as_ref(), pr).is_none()
    }

    fn name(&self) -> String {
        match &self.repository {
            Some(repository) => format!("PR #{} of {}", self.number, repository.short_name()),
            None => format!("PR #{} of an unknown repository", self.number),
        }
    }
}

/// What was typed and picked for a review that the host has not taken. It belongs to that
/// review and never shows in the form of another.
struct UnsentReview {
    /// The session of the review.
    session: i64,
    written_for: WrittenFor,
    summary: TextEdit,
    picked: Option<ReviewVerdict>,
}

impl FinishUi {
    /// What stays when another review shows: words of a review are kept until it is back. Which
    /// pull request the form was started for stays too, so that words that are still in it are
    /// not taken for the other review's.
    pub(crate) fn for_another_review(self) -> Self {
        Self {
            on_its_way: self.on_its_way,
            not_sent: self.not_sent,
            failure: self.failure,
            written_for: self.written_for,
            ..Self::default()
        }
    }

    /// The summaries that would be lost with the window, each with its pull request.
    pub(crate) fn unsaved(&self) -> impl Iterator<Item = Unsaved> {
        let on_its_way = self.on_its_way.iter().map(|r| (REVIEW_ON_ITS_WAY, r));
        let not_sent = self.not_sent.iter().map(|r| (REVIEW_NOT_SENT, r));
        on_its_way
            .chain(not_sent)
            .filter(|(_, review)| !review.summary.text.trim().is_empty())
            .map(|(what, review)| {
                let place = Some(review.written_for.name());
                Unsaved::text(what, place, &review.summary.text)
            })
    }

    /// The review that was on its way will not be answered for.
    pub(crate) fn not_answered(&mut self) {
        self.not_sent.extend(self.on_its_way.take());
    }

    pub(crate) fn discard_unsent(&mut self) {
        self.on_its_way = None;
        self.not_sent.clear();
    }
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
        // A commit that is read does not refuse it, as it does a mark or a comment: the form is
        // of the whole review, and opens beside its changes.
        if self.refuses_older_files() {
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
            let none = self
                .workspace
                .as_ref()
                .and_then(|ws| without_pull_request(&ws.context, &ws.target));
            self.status_message = none.or_else(|| {
                Some(
                    "No pull request is known for this branch. Press S to look for one, or hand \
                     the comments off."
                        .to_string(),
                )
            });
            return;
        }
        self.take_unsent_back();
        self.show_form(SideForm::Finish);
        self.pending_focus = Some(PUBLISH_INPUT_KEY);
    }

    /// Opens Hand off beside the diff.
    pub fn open_hand_off(&mut self) {
        if self.workspace.is_none() || self.refuses_review_of_files() {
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
        if form == SideForm::HandOff {
            self.publish_open = false;
        } else if !self.publish_open {
            self.start_finish_form();
        }
        self.changes.hand_off = form == SideForm::HandOff;
        self.give_panel_its_place();
        self.focus = FocusPane::Inspector;
    }

    /// Shows Finish review. With nothing typed or picked it is for the pull request there is;
    /// else it is for the one it was started for.
    fn start_finish_form(&mut self) {
        self.publish_open = true;
        let begun =
            !self.publish_summary.text.trim().is_empty() || self.changes.finish.picked.is_some();
        if !begun {
            let pr = self.external.pull_request.as_ref();
            self.changes.finish.written_for = pr.map(WrittenFor::of);
        }
    }

    /// Why the form cannot be sent: it was started for another pull request than the one of the
    /// review on screen. `None` when it is the same.
    fn finish_is_of_another(&self) -> Option<String> {
        let own = self.changes.finish.written_for.as_ref();
        let now = self.external.pull_request.as_ref();
        if own.is_some_and(|own| own.is(now)) {
            return None;
        }
        let own = own.map_or_else(
            || "It is not known which pull request this review was written for.".to_string(),
            |own| format!("This review was written for {}.", own.name()),
        );
        Some(match now {
            Some(now) => format!(
                "{own} What is open here is {} now.",
                WrittenFor::of(now).name()
            ),
            None => format!("{own} No pull request is known here now."),
        })
    }

    /// The pull request the summary in the form is written for.
    pub(crate) fn summary_is_for(&self) -> Option<String> {
        let own = self.changes.finish.written_for.as_ref();
        own.map(WrittenFor::name)
    }

    /// The pull request the reviewer can take in place of the form's own.
    fn other_pull_request(&self) -> Option<WrittenFor> {
        self.finish_is_of_another()?;
        self.external.pull_request.as_ref().map(WrittenFor::of)
    }

    /// The reviewer's word that what was typed is for `other`, the pull request the button they
    /// pressed names. Sends nothing.
    fn use_for(&mut self, other: &WrittenFor) {
        let now = self.external.pull_request.as_ref().map(WrittenFor::of);
        if now.as_ref() != Some(other) {
            self.status_message =
                Some("The pull request has changed again. Look once more.".to_string());
            return;
        }
        self.status_message = Some(format!(
            "The review is for {} now. Nothing was sent.",
            other.name()
        ));
        self.changes.finish.written_for = now;
        // The button is gone, and the keyboard goes to the words it was about.
        self.pending_focus = Some(PUBLISH_INPUT_KEY);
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

    /// The review the form shows, without the summary: its verdict and its comments.
    pub fn review_to_send(&self) -> PublishReviewRequest {
        self.request_of(&self.all_comments, "")
    }

    fn request_of(&self, comments: &[ReviewComment], summary: &str) -> PublishReviewRequest {
        let own = self.changes.finish.written_for.as_ref();
        let mut request = build_publish_request_from_comments(
            own.map_or(0, |own| own.number),
            self.publish_verdict(),
            summary,
            comments,
            &self.comment_labels,
            &self.summary.commented_outside,
        );
        // Never of the pull request there is by now: that is not the one it was written for.
        request.repository = own.and_then(|own| own.repository.clone());
        request
    }

    /// The button of Finish review, drawn with `drawn`: sends the review. One at a time, and
    /// only what the form showed when the button was pressed. Which pull request that goes to
    /// is never decided here: the form's own, or nothing is sent.
    pub fn send_review(&mut self, drawn: &PublishReviewRequest) {
        let verdict = drawn.verdict;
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
        let session = ws.session.id;
        if let Some(why) = self.finish_is_of_another() {
            self.say_failed(format!("Nothing was sent. {why}"));
            return;
        }
        let Some(written_for) = self.changes.finish.written_for.clone() else {
            return;
        };
        // A list that came in between the frame and the press has not been read.
        if let Some(why) = changed_since_shown(drawn, &self.review_to_send()) {
            self.say_failed(why);
            return;
        }
        // The list is a moment old: a comment can have been saved, resolved or edited since, by
        // another program. The worker reads them once more before it sends this.
        let listed = self.request_of(&self.all_comments, &self.publish_summary.text);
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
        self.changes.finish.on_its_way = Some(UnsentReview {
            session,
            written_for,
            summary: std::mem::take(&mut self.publish_summary),
            picked: self.changes.finish.picked.take(),
        });
        self.start_publishing(listed);
    }

    /// The host has the review: its text is not needed any more.
    pub(crate) fn review_sent(&mut self) {
        self.changes.finish.on_its_way = None;
    }

    /// The review did not get there because of `why`. What was typed for it is kept for its
    /// form, and the status bar says where.
    pub(crate) fn review_not_sent(&mut self, why: &str) {
        let mut said = why.to_string();
        if let Some(review) = &self.changes.finish.on_its_way {
            let here = self.session_id() == Some(review.session);
            if !here {
                said = format!("Pull request #{}: {said}", review.written_for.number);
            }
            if !review.summary.text.trim().is_empty() {
                said.push_str(if here && !self.is_switching_review() {
                    " · Your summary is kept (P)."
                } else {
                    " · Your summary is kept with its pull request."
                });
            }
        }
        self.changes.finish.not_answered();
        if self.is_switching_review() {
            self.changes.finish.failure = Some(said.clone());
        }
        self.say_failed(said);
    }

    /// The worker did not send the review: the comments, or the pull request, are not the ones
    /// of the form any more. They are loaded again, and the form the reviewer is still at
    /// shows them with the words that were typed. It is for the pull request it was for: one
    /// that was read instead is the reviewer's to take.
    pub(crate) fn review_refused(&mut self, why: &str) {
        let session = self.changes.finish.on_its_way.as_ref().map(|r| r.session);
        self.review_not_sent(why);
        if session.is_none() || session != self.session_id() || self.is_switching_review() {
            return;
        }
        self.refresh_entries();
        let stored = self.workspace.as_ref();
        if let Some(Ok(stored)) =
            stored.map(|ws| ws.load_cached_external_context(&self.app_config.issue_links))
        {
            self.set_external(stored);
        }
        if self.tab() == WindowTab::Changes && !self.covers_review() && !self.changes.hand_off {
            self.take_unsent_back();
            self.publish_open = true;
        }
    }

    /// Says once more what failed while the review that is shown now was on its way: the
    /// switch had the last word in the status bar.
    pub(crate) fn say_review_not_sent(&mut self) {
        if let Some(failure) = self.changes.finish.failure.take() {
            self.say_failed(failure);
        }
    }

    fn session_id(&self) -> Option<i64> {
        self.workspace.as_ref().map(|ws| ws.session.id)
    }

    /// What was typed and picked for a review of this session that was not sent is back in
    /// the form, with the pull request it was for, unless another one was begun.
    fn take_unsent_back(&mut self) {
        let finish = &mut self.changes.finish;
        let session = self.workspace.as_ref().map(|ws| ws.session.id);
        let of_this = |review: &UnsentReview| Some(review.session) == session;
        if self.publish_summary.text.trim().is_empty()
            && let Some(at) = finish.not_sent.iter().rposition(of_this)
        {
            let review = finish.not_sent.remove(at);
            self.publish_summary = review.summary;
            finish.picked = review.picked;
            finish.written_for = Some(review.written_for);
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
            progress: Some(ExportProgress::of(
                &ws.target,
                &ws.context,
                &self.summary,
                &self.entries,
            )),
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
                s.save_export(path, words.clone());
            }
        });
    }

    /// Writes an export where the reviewer chose, on the worker: whether that is in the
    /// repository, where nothing is written, takes looking at its worktrees.
    pub(crate) fn save_export(&mut self, path: PathBuf, words: String) {
        self.send_worker(WorkerReq::SaveExport { path, words });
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
            let takes_another = form == SideForm::Finish && s.other_pull_request().is_some();
            if takes_another {
                parts.insert(0, USE_FOR_KEY);
            }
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
    // The list and the button are of the same review.
    let drawn = Rc::new(s.review_to_send());
    let body = match form {
        SideForm::Finish => finish_body(s, &listed, &drawn, theme, kit),
        SideForm::HandOff => hand_off_body(&listed, theme, kit),
    };
    let body = body.children(comment_list(s, listed, theme, kit));
    let pane = col()
        .key(SIDE_PANEL_KEY)
        .w(s.panel_width())
        .h_full()
        .fill(theme.panel)
        .on_key_preview(form_key)
        .child(panel_heading(title, AppState::close_side_form, theme, kit))
        .children(match form {
            SideForm::Finish => another_pull_request(s, theme, kit),
            SideForm::HandOff => None,
        })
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
            SideForm::Finish => finish_footer(s, drawn, theme, kit),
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

/// What the form says once the review on screen is of another pull request than the one it
/// was started for, with the one button that takes that one. It does not scroll with the form,
/// so that the reason is in view while the button that sends is off, and it is at the other
/// end of the form from that button.
fn another_pull_request(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let why = s.finish_is_of_another()?;
    let take = s.other_pull_request().map(|other| {
        let label = format!("Use for {}", other.name());
        quiet_button(USE_FOR_KEY, label, theme, kit)
            .shrink()
            .on_press(move |st: &mut AppState| st.use_for(&other))
    });
    Some(
        col()
            .key("finish-another-card")
            .role("alert")
            .w_full()
            .px(12.0)
            .py(9.0)
            .gap(7.0)
            .fill(theme.warn.alpha(0.1))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
            .child(note(why, theme.ink, theme, kit).key("finish-another"))
            .children(take.map(|button| row().w_full().child(button))),
    )
}

fn finish_body(
    s: &AppState,
    listed: &[usize],
    drawn: &PublishReviewRequest,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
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
    let inline = drawn.comments.len();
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
    if let Some(outside) = outside_sentence(&s.all_comments, &s.summary.commented_outside) {
        goes = goes.child(note(outside, theme.warn, theme, kit).key("finish-outside"));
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
    let left = s.summary.files_left();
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
    let (left, all) = (s.summary.files_left(), s.summary.total_files);
    let elsewhere = s.summary.elsewhere.sentence();
    let suggestions = s.assistant.proposals.len();
    if left == 0 && suggestions == 0 {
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
                    } else if st.summary.elsewhere.count > 0 {
                        // Nothing of what is left is shown.
                        st.show_all_changes();
                    }
                    st.focus_pane(FocusPane::Diff, tx);
                },
            )),
        ));
    }
    if let Some(elsewhere) = elsewhere {
        lines = lines.child(line(elsewhere, None));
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

fn quiet_button(key: &'static str, label: impl Into<String>, theme: &GuiTheme, kit: &Kit) -> El {
    let label = label.into();
    row()
        .key(key)
        .role("button")
        .label(label.clone())
        .min_w(0.0)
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
        .child(
            text(label)
                .font(theme.small(kit))
                .color(theme.ink)
                .wrap()
                .shrink()
                .min_w(0.0),
        )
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

fn finish_footer(s: &AppState, drawn: Rc<PublishReviewRequest>, theme: &GuiTheme, kit: &Kit) -> El {
    let verdict = drawn.verdict;
    let label = match verdict {
        ReviewVerdict::Comment => "Send review",
        ReviewVerdict::Approve => "Approve",
        ReviewVerdict::RequestChanges => "Request changes",
    };
    let target = s.changes.finish.written_for.as_ref();
    let goes = target.map_or_else(String::new, |target| {
        format!("Goes to {} on {}, as you.", target.name(), target.host_name)
    });
    let color = verdict_color(verdict, theme);
    let mut send = main_button(SEND_KEY, label, color, theme, kit)
        .on_press(move |st: &mut AppState| st.send_review(&drawn));
    if s.finish_is_of_another().is_some() {
        // It keeps its place and the keyboard, and takes a press only to say why it is off.
        send = send
            .opacity(0.4)
            .aria_disabled(true)
            .aria_disabled_pressable(true)
            .description("Off: the review was written for another pull request.");
    }
    footer()
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
        .child(
            note(goes, theme.muted, theme, kit)
                .key("finish-host")
                .wrap_anywhere()
                .grow(1.0)
                .min_w(80.0),
        )
        .child(send)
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
                    .truncate_head()
                    .font(theme.mono_small(kit))
                    .color(theme.accent),
            )
            .child(words),
    )
}
