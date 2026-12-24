//! What the reviewer can do to a pull request's review thread on GitHub from either app:
//! reply to it, resolve it, reopen it. Each is a write to GitHub, so each is asked for, shown
//! to the reviewer with what it will do ([`ThreadAction::confirm_sentence`]) and sent only when
//! they confirm, on the worker thread ([`crate::worker::WorkerReq::ThreadAction`]). Whether an
//! action can be done at all is decided here ([`ThreadAction::refusal`]), so both apps refuse
//! the same things with the same sentence.
//!
//! These are the reviewer's actions. They are not review tools: the assistant and MCP clients
//! never reply to, resolve or reopen a thread on GitHub.

use std::collections::HashMap;

use crate::providers::{PrReviewThread, SyncReport};

/// The most characters of a reply. GitHub takes 65536; a reply is short.
pub const MAX_REPLY_CHARS: usize = 10_000;

/// One write to a review thread on GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadAction {
    /// Adds a comment to the thread, as the signed-in user, with this Markdown body.
    Reply(String),
    /// Marks the thread resolved for everyone on the pull request.
    Resolve,
    /// Opens a resolved thread again.
    Reopen,
}

impl ThreadAction {
    /// The action's name on a button and in a dialog's title.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Reply(_) => "Reply",
            Self::Resolve => "Resolve",
            Self::Reopen => "Reopen",
        }
    }

    /// Why the action cannot be done to `thread`, or `None` when it can be asked for.
    pub fn refusal(&self, thread: &PrReviewThread) -> Option<&'static str> {
        // A thread read over REST (no login when it was synced) has the id of its first
        // comment, not GitHub's id of the thread, and the REST API cannot resolve one.
        let rest_id = thread.id.parse::<u64>().is_ok();
        if thread.id.trim().is_empty() {
            return Some("GitHub did not say which thread this is: sync again.");
        }
        match self {
            Self::Reply(body) if body.trim().is_empty() => Some("The reply is empty."),
            Self::Reply(body) if body.chars().count() > MAX_REPLY_CHARS => {
                Some("The reply is too long for a review thread.")
            }
            Self::Reply(_) => None,
            Self::Resolve if thread.is_resolved => Some("This thread is resolved already."),
            Self::Reopen if !thread.is_resolved => Some("This thread is open already."),
            // Over REST or the GitHub MCP server a thread carries a comment's id, and only
            // GraphQL resolves a thread.
            Self::Resolve | Self::Reopen if rest_id => Some(
                "GitHub resolves or reopens a thread only as its GraphQL API reads it: sync \
                 with a GitHub login (gh or GITHUB_TOKEN), not without one or through the \
                 GitHub MCP server.",
            ),
            Self::Resolve if !thread.viewer_can_resolve => {
                Some("GitHub does not let you resolve this thread.")
            }
            Self::Reopen if !thread.viewer_can_unresolve => {
                Some("GitHub does not let you reopen this thread.")
            }
            Self::Resolve | Self::Reopen => None,
        }
    }

    /// What the confirmation says the action will do. Nothing is sent before the reviewer
    /// confirms it.
    pub fn confirm_sentence(&self, thread: &PrReviewThread) -> String {
        let place = crate::review_threads::location_label(thread);
        match self {
            Self::Reply(_) => format!(
                "Post this reply to the thread on {place} on GitHub, as you? Everyone on the \
                 pull request sees it."
            ),
            Self::Resolve => format!(
                "Resolve the thread on {place} on GitHub? It is resolved for everyone on the \
                 pull request."
            ),
            Self::Reopen => format!(
                "Reopen the thread on {place} on GitHub? It is open again for everyone on the \
                 pull request."
            ),
        }
    }

    /// What the status line says while the action is on its way.
    pub fn sending_message(&self) -> &'static str {
        match self {
            Self::Reply(_) => "Sending the reply to GitHub…",
            Self::Resolve => "Resolving the thread on GitHub…",
            Self::Reopen => "Reopening the thread on GitHub…",
        }
    }

    /// What the status line says once GitHub took the action.
    pub fn done_message(&self) -> &'static str {
        match self {
            Self::Reply(_) => "Replied on GitHub.",
            Self::Resolve => "Resolved on GitHub.",
            Self::Reopen => "Reopened on GitHub.",
        }
    }

    /// What the status line says when GitHub did not take it. A reply's text is kept, so it
    /// can be sent again.
    pub fn failed_message(&self, error: &str) -> String {
        let what = match self {
            Self::Reply(_) => "The reply was not sent (it is kept)",
            Self::Resolve => "The thread was not resolved",
            Self::Reopen => "The thread was not reopened",
        };
        format!("{what}: {error}")
    }

    /// What the status line says when the answer never arrived, so whether GitHub took the
    /// action is not known. A reply's text is kept, so it can be sent again once the pull
    /// request shows whether it went through.
    pub fn unknown_message(&self, error: &str) -> String {
        let what = match self {
            Self::Reply(_) => "The reply's outcome is unknown (it is kept)",
            Self::Resolve | Self::Reopen => "The thread's state is unknown",
        };
        format!("{what}: {error}")
    }
}

/// How a thread action the reviewer confirmed ended, as the worker answers it.
#[derive(Clone, Debug)]
pub enum ThreadOutcome {
    /// GitHub took it, and the pull request was read again: the threads show what it did.
    Done(Box<SyncReport>),
    /// GitHub took it, but reading the pull request again failed: the threads show what they
    /// were until the next sync.
    DoneNotRead(String),
    /// GitHub did not take it.
    Failed(String),
    /// The answer never arrived: it is not known whether GitHub took it, and a reply is kept.
    FailedUnknown(String),
}

impl ThreadOutcome {
    /// The outcome of an action GitHub took, from the sync that read the pull request again.
    /// A sync can end well and still not have read the threads (GitHub's part failed and is
    /// a warning, or the threads were not read this time): then what the threads show is
    /// not what the action made of them, and the outcome says so.
    pub fn after_sync(sync: Result<SyncReport, String>) -> Self {
        let report = match sync {
            Ok(report) => report,
            Err(error) => return Self::DoneNotRead(error),
        };
        if let Some(warning) = report.warnings.iter().find(|w| w.starts_with("GitHub")) {
            return Self::DoneNotRead(warning.clone());
        }
        match &report.context.pull_request {
            None => Self::DoneNotRead("the pull request was not found".to_string()),
            Some(pr) if pr.discussion.unread.threads => {
                Self::DoneNotRead("its review threads could not be read".to_string())
            }
            Some(_) => Self::Done(Box::new(report)),
        }
    }

    /// Whether GitHub took the action.
    pub fn done(&self) -> bool {
        !matches!(self, Self::Failed(_) | Self::FailedUnknown(_))
    }

    /// What the status line says about `action` once it ended this way.
    pub fn message(&self, action: &ThreadAction) -> String {
        match self {
            Self::Done(_) => action.done_message().to_string(),
            Self::DoneNotRead(error) => format!(
                "{} The pull request was not read again ({error}): sync to see it.",
                action.done_message()
            ),
            Self::Failed(error) => action.failed_message(error),
            Self::FailedUnknown(error) => action.unknown_message(error),
        }
    }
}

/// A thread action the reviewer asked for and has to confirm: what, on which thread. Kept by
/// a frontend while its confirmation is open, and while the action is on its way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingThreadAction {
    pub thread_id: String,
    pub action: ThreadAction,
}

impl PendingThreadAction {
    /// The action on `thread`, unless it cannot be done: then the sentence that says why.
    pub fn ask(thread: &PrReviewThread, action: ThreadAction) -> Result<Self, &'static str> {
        match action.refusal(thread) {
            Some(why) => Err(why),
            None => Ok(Self {
                thread_id: thread.id.clone(),
                action,
            }),
        }
    }
}

/// Said when a thread action is asked for while another is on its way.
pub const RUNNING_MESSAGE: &str = "A change to a GitHub thread is on its way: wait for it.";

/// The line of the question about unsaved text for a reply that is written or kept.
pub const REPLY_DRAFT: &str = "The reply to a GitHub thread you are writing";

/// The same for a reply whose thread the pull request does not have any more.
pub const REPLY_DRAFT_OF_GONE_THREAD: &str =
    "The reply you kept for a GitHub thread that is not in the pull request any more";

/// A reply that waits for its thread's composer to open again: put aside, or not taken by GitHub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptReply<'a> {
    pub thread_id: &'a str,
    /// `None` when the pull request does not have the thread any more.
    pub thread: Option<&'a PrReviewThread>,
    pub text: &'a str,
}

impl KeptReply<'_> {
    /// Its line in the question about unsaved text.
    pub fn draft(&self) -> &'static str {
        match self.thread {
            Some(_) => REPLY_DRAFT,
            None => REPLY_DRAFT_OF_GONE_THREAD,
        }
    }
}

/// The thread actions of one frontend: the one on its way, and the replies GitHub did not
/// take, kept per thread for the next time its reply composer opens. One per frontend, in
/// memory only; neither frontend keeps this state itself.
#[derive(Clone, Debug, Default)]
pub struct ThreadActions {
    running: Option<PendingThreadAction>,
    /// The review was left while the action was on its way: its answer is of another review.
    running_elsewhere: bool,
    kept_replies: HashMap<String, String>,
}

/// What a frontend does with the answer to a thread action.
#[derive(Debug)]
pub struct Finished {
    /// What the status line says.
    pub message: String,
    /// Whether that is that something went wrong.
    pub failed: bool,
    /// The review's context read again after the action, to show as a sync's. `None` when
    /// the action failed, the pull request could not be read, or the app shows another
    /// review now.
    pub report: Option<Box<SyncReport>>,
}

/// What follows a published comment resolved or reopened here: [`ThreadActions::follow_published`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishedFollow {
    /// The same on GitHub, to confirm.
    Ask(PendingThreadAction),
    /// Why it is not done on GitHub, for the status line.
    Say(String),
    /// The thread on GitHub is in that state already.
    Nothing,
}

impl ThreadActions {
    /// `action` on `thread`, to confirm; refused while another is on its way, and when
    /// [`ThreadAction::refusal`] refuses it.
    pub fn ask(
        &self,
        thread: &PrReviewThread,
        action: ThreadAction,
    ) -> Result<PendingThreadAction, &'static str> {
        if self.running.is_some() {
            return Err(RUNNING_MESSAGE);
        }
        PendingThreadAction::ask(thread, action)
    }

    /// A comment published to GitHub was resolved or reopened here (`action` is `Resolve` or
    /// `Reopen`): the same on its thread there, to confirm, or the sentence that says why not.
    /// `thread` is the thread that holds its copy, none before a sync has read it. A thread
    /// already in that state needs nothing.
    pub fn follow_published(
        &self,
        thread: Option<&PrReviewThread>,
        action: ThreadAction,
    ) -> PublishedFollow {
        let here = match action {
            ThreadAction::Resolve => "Resolved here",
            ThreadAction::Reopen => "Reopened here",
            ThreadAction::Reply(_) => return PublishedFollow::Nothing,
        };
        let Some(thread) = thread else {
            let again = match action {
                ThreadAction::Resolve => "resolve it again to resolve",
                _ => "reopen it again to reopen",
            };
            return PublishedFollow::Say(format!(
                "{here}. Its thread on GitHub has not been read yet: sync (S), then {again} it there too."
            ));
        };
        if thread.is_resolved == matches!(action, ThreadAction::Resolve) {
            return PublishedFollow::Nothing;
        }
        match self.ask(thread, action) {
            Ok(pending) => PublishedFollow::Ask(pending),
            Err(why) => PublishedFollow::Say(format!("{here}, not on GitHub: {why}")),
        }
    }

    /// The confirmed `pending` is sent. A reply kept for its thread is in it now.
    pub fn start(&mut self, pending: PendingThreadAction) {
        if matches!(pending.action, ThreadAction::Reply(_)) {
            self.kept_replies.remove(&pending.thread_id);
        }
        self.running = Some(pending);
        self.running_elsewhere = false;
    }

    /// The action on its way, if any.
    pub fn running(&self) -> Option<&PendingThreadAction> {
        self.running.as_ref()
    }

    /// Whether a reply of the review on screen is on its way. Until GitHub has taken it, leaving
    /// the review loses its text: a refusal keeps it only for a thread that is still shown.
    pub fn reply_on_its_way(&self) -> bool {
        !self.running_elsewhere
            && self
                .running
                .as_ref()
                .is_some_and(|running| matches!(running.action, ThreadAction::Reply(_)))
    }

    /// The reply to `thread_id` GitHub did not take, or that was put aside unsent.
    pub fn kept_reply(&self, thread_id: &str) -> Option<&str> {
        self.kept_replies.get(thread_id).map(String::as_str)
    }

    /// The replies that are kept, the ones to a thread of `shown` first and in its order: the
    /// threads of the pull request as it was last read. The rest are of threads it does not have
    /// any more.
    pub fn kept_replies<'a>(&'a self, shown: &'a [PrReviewThread]) -> Vec<KeptReply<'a>> {
        let mut kept: Vec<KeptReply<'a>> = shown
            .iter()
            .filter_map(|thread| {
                Some(KeptReply {
                    thread_id: &thread.id,
                    thread: Some(thread),
                    text: self.kept_reply(&thread.id)?,
                })
            })
            .collect();
        let mut gone: Vec<KeptReply<'a>> = self
            .kept_replies
            .iter()
            .filter(|(id, _)| !shown.iter().any(|thread| &thread.id == *id))
            .map(|(id, text)| KeptReply {
                thread_id: id,
                thread: None,
                text,
            })
            .collect();
        gone.sort_by_key(|reply| reply.thread_id);
        kept.extend(gone);
        kept
    }

    /// What leaving the review would lose of the kept replies, each kind once
    /// ([`KeptReply::draft`]), for a question about unsaved text that shows no text.
    pub fn kept_reply_drafts(&self, shown: &[PrReviewThread]) -> Vec<&'static str> {
        let mut drafts: Vec<_> = self
            .kept_replies(shown)
            .iter()
            .map(KeptReply::draft)
            .collect();
        drafts.dedup();
        drafts
    }

    /// Keeps the text of a reply composer closed without sending, for the next time.
    pub fn keep_reply(&mut self, thread_id: &str, body: &str) {
        if body.trim().is_empty() {
            self.kept_replies.remove(thread_id);
        } else {
            self.kept_replies
                .insert(thread_id.to_string(), body.to_string());
        }
    }

    /// The worker answered the action on `thread_id`.
    pub fn finish(
        &mut self,
        thread_id: &str,
        action: ThreadAction,
        outcome: ThreadOutcome,
    ) -> Finished {
        let elsewhere = std::mem::take(&mut self.running_elsewhere);
        self.running = None;
        let message = outcome.message(&action);
        let failed = !matches!(outcome, ThreadOutcome::Done(_));
        if let (ThreadAction::Reply(body), false, false) = (&action, outcome.done(), elsewhere) {
            self.keep_reply(thread_id, body);
        }
        let report = match outcome {
            ThreadOutcome::Done(report) if !elsewhere => Some(report),
            _ => None,
        };
        Finished {
            message,
            failed,
            report,
        }
    }

    /// The worker stopped: the action on its way will not be answered. A reply in it is kept
    /// for its thread, since whether GitHub took it is not known.
    pub fn stopped(&mut self) {
        if let Some(PendingThreadAction {
            thread_id,
            action: ThreadAction::Reply(body),
        }) = self.running.take()
        {
            self.keep_reply(&thread_id, &body);
        }
        self.running_elsewhere = false;
    }

    /// The app shows another review: the kept replies were to its threads, and the answer
    /// of an action on its way changes nothing shown.
    pub fn review_changed(&mut self) {
        self.kept_replies.clear();
        self.running_elsewhere = self.running.is_some();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DiffSide;

    fn thread(id: &str, resolved: bool) -> PrReviewThread {
        PrReviewThread {
            id: id.into(),
            path: "src/a.rs".into(),
            line: Some(3),
            side: DiffSide::New,
            is_resolved: resolved,
            viewer_can_resolve: !resolved,
            viewer_can_unresolve: resolved,
            ..Default::default()
        }
    }

    #[test]
    fn a_published_comment_resolved_here_is_offered_to_github() {
        let actions = ThreadActions::default();
        let open = thread("PRRT_1", false);
        let resolved = thread("PRRT_2", true);
        assert_eq!(
            actions.follow_published(Some(&open), ThreadAction::Resolve),
            PublishedFollow::Ask(PendingThreadAction {
                thread_id: "PRRT_1".into(),
                action: ThreadAction::Resolve,
            })
        );
        assert!(matches!(
            actions.follow_published(Some(&resolved), ThreadAction::Reopen),
            PublishedFollow::Ask(_)
        ));
        // Already so on GitHub: nothing to ask.
        assert_eq!(
            actions.follow_published(Some(&resolved), ThreadAction::Resolve),
            PublishedFollow::Nothing
        );
        // Not read yet, or not to be resolved there: said.
        let PublishedFollow::Say(said) = actions.follow_published(None, ThreadAction::Resolve)
        else {
            panic!()
        };
        assert!(said.starts_with("Resolved here."), "{said}");
        assert!(said.contains("sync (S)"), "{said}");
        let rest = thread("123", false);
        let PublishedFollow::Say(said) =
            actions.follow_published(Some(&rest), ThreadAction::Resolve)
        else {
            panic!()
        };
        assert!(said.starts_with("Resolved here, not on GitHub: "), "{said}");
        // One at a time.
        let mut busy = ThreadActions::default();
        busy.start(PendingThreadAction {
            thread_id: "PRRT_9".into(),
            action: ThreadAction::Resolve,
        });
        assert_eq!(
            busy.follow_published(Some(&open), ThreadAction::Resolve),
            PublishedFollow::Say(format!("Resolved here, not on GitHub: {RUNNING_MESSAGE}"))
        );
    }

    #[test]
    fn what_cannot_be_done_is_refused_with_why() {
        let open = thread("PRRT_1", false);
        let resolved = thread("PRRT_2", true);
        assert_eq!(ThreadAction::Resolve.refusal(&open), None);
        assert_eq!(ThreadAction::Reopen.refusal(&resolved), None);
        assert!(ThreadAction::Resolve.refusal(&resolved).is_some());
        assert!(ThreadAction::Reopen.refusal(&open).is_some());

        let mut not_mine = open.clone();
        not_mine.viewer_can_resolve = false;
        assert_eq!(
            ThreadAction::Resolve.refusal(&not_mine),
            Some("GitHub does not let you resolve this thread.")
        );
        // Read without a login: the id is a comment's, and only a reply can be sent.
        let rest = thread("4242", false);
        assert!(
            ThreadAction::Resolve
                .refusal(&rest)
                .unwrap()
                .contains("sync with a GitHub login")
        );
        let mut nameless = open.clone();
        nameless.id = String::new();
        assert!(
            ThreadAction::Reply("Fixed.".into())
                .refusal(&nameless)
                .is_some()
        );
        assert_eq!(ThreadAction::Reply("Fixed.".into()).refusal(&rest), None);

        assert_eq!(
            ThreadAction::Reply("  \n".into()).refusal(&open),
            Some("The reply is empty.")
        );
        let long = "x".repeat(MAX_REPLY_CHARS + 1);
        assert!(ThreadAction::Reply(long).refusal(&open).is_some());
    }

    #[test]
    fn the_confirmation_says_where_and_for_whom() {
        let open = thread("PRRT_1", false);
        let said = ThreadAction::Resolve.confirm_sentence(&open);
        assert!(said.contains("src/a.rs:3"), "{said}");
        assert!(said.contains("everyone on the pull request"), "{said}");
        assert!(
            ThreadAction::Reply("Done.".into())
                .failed_message("offline")
                .contains("kept")
        );
        assert_eq!(
            PendingThreadAction::ask(&open, ThreadAction::Resolve),
            Ok(PendingThreadAction {
                thread_id: "PRRT_1".into(),
                action: ThreadAction::Resolve,
            })
        );
        assert!(PendingThreadAction::ask(&open, ThreadAction::Reopen).is_err());
    }

    #[test]
    fn one_action_at_a_time_and_a_reply_github_did_not_take_is_kept() {
        let open = thread("PRRT_1", false);
        let mut actions = ThreadActions::default();
        let reply = ThreadAction::Reply("Fixed in abc123.".into());
        let pending = actions.ask(&open, reply.clone()).unwrap();
        actions.start(pending);
        assert_eq!(
            actions.ask(&open, ThreadAction::Resolve),
            Err(RUNNING_MESSAGE)
        );
        let done = actions.finish(
            "PRRT_1",
            reply.clone(),
            ThreadOutcome::Failed("offline".into()),
        );
        assert!(done.report.is_none());
        assert_eq!(actions.kept_reply("PRRT_1"), Some("Fixed in abc123."));
        assert!(actions.running().is_none());

        // Sent again and taken: the kept text is gone.
        actions.start(actions.ask(&open, reply.clone()).unwrap());
        assert_eq!(actions.kept_reply("PRRT_1"), None);
        let done = actions.finish("PRRT_1", reply.clone(), ThreadOutcome::Done(Box::default()));
        assert!(done.report.is_some());
        assert_eq!(done.message, "Replied on GitHub.");
    }

    #[test]
    fn a_kept_reply_is_unsaved_text_also_after_its_thread_has_gone() {
        let threads = [thread("PRRT_1", false), thread("PRRT_2", false)];
        let mut actions = ThreadActions::default();
        assert!(actions.kept_reply_drafts(&threads).is_empty());
        actions.keep_reply("PRRT_1", "Fixed.");
        assert_eq!(actions.kept_reply_drafts(&threads), [REPLY_DRAFT]);
        assert_eq!(
            actions.kept_reply_drafts(&threads[1..]),
            [REPLY_DRAFT_OF_GONE_THREAD]
        );
        actions.keep_reply("PRRT_2", "Done.");
        assert_eq!(
            actions.kept_reply_drafts(&threads[1..]),
            [REPLY_DRAFT, REPLY_DRAFT_OF_GONE_THREAD]
        );
        let kept = |shown: &[PrReviewThread]| -> Vec<(String, bool, String)> {
            let replies = actions.kept_replies(shown);
            let told = |r: &KeptReply| (r.thread_id.into(), r.thread.is_some(), r.text.into());
            replies.iter().map(told).collect()
        };
        assert_eq!(
            kept(&threads[1..]),
            [
                ("PRRT_2".into(), true, "Done.".into()),
                ("PRRT_1".into(), false, "Fixed.".into())
            ]
        );
        assert_eq!(actions.kept_reply_drafts(&threads), [REPLY_DRAFT]);
        actions.review_changed();
        assert!(actions.kept_reply_drafts(&[]).is_empty());
    }

    #[test]
    fn only_a_reply_of_the_review_on_screen_is_text_on_its_way() {
        let open = thread("PRRT_1", false);
        let reply = ThreadAction::Reply("Done.".into());
        let mut actions = ThreadActions::default();
        assert!(!actions.reply_on_its_way());
        actions.start(actions.ask(&open, ThreadAction::Resolve).unwrap());
        assert!(!actions.reply_on_its_way(), "nothing was typed for it");
        actions.finish(
            "PRRT_1",
            ThreadAction::Resolve,
            ThreadOutcome::Failed("offline".into()),
        );
        actions.start(actions.ask(&open, reply.clone()).unwrap());
        assert!(actions.reply_on_its_way());
        actions.review_changed();
        assert!(!actions.reply_on_its_way(), "its review was left");
        actions.finish("PRRT_1", reply, ThreadOutcome::Failed("offline".into()));
        assert!(!actions.reply_on_its_way());
    }

    #[test]
    fn an_answer_after_the_review_was_left_changes_nothing_shown() {
        let open = thread("PRRT_1", false);
        let mut actions = ThreadActions::default();
        actions.keep_reply("PRRT_1", "draft");
        actions.start(actions.ask(&open, ThreadAction::Resolve).unwrap());
        actions.review_changed();
        assert_eq!(actions.kept_reply("PRRT_1"), None);
        let done = actions.finish(
            "PRRT_1",
            ThreadAction::Resolve,
            ThreadOutcome::Done(Box::default()),
        );
        assert!(
            done.report.is_none(),
            "the other review's threads are not shown"
        );
        assert_eq!(done.message, "Resolved on GitHub.");
        // A reply put aside empty is not kept.
        actions.keep_reply("PRRT_1", "  ");
        assert_eq!(actions.kept_reply("PRRT_1"), None);
    }

    #[test]
    fn a_sync_that_did_not_read_the_threads_is_not_a_done_that_shows_them() {
        use crate::providers::{ExternalReviewContext, PullRequestInfo};

        let read = |unread: bool| {
            let mut pr = PullRequestInfo::default();
            pr.discussion.unread.threads = unread;
            SyncReport {
                context: ExternalReviewContext {
                    pull_request: Some(pr),
                    ..Default::default()
                },
                ..SyncReport::default()
            }
        };
        assert!(matches!(
            ThreadOutcome::after_sync(Ok(read(false))),
            ThreadOutcome::Done(_)
        ));
        assert!(matches!(
            ThreadOutcome::after_sync(Ok(read(true))),
            ThreadOutcome::DoneNotRead(_)
        ));
        let mut failed = read(false);
        failed.warnings.push("GitHub sync: 502 Bad Gateway".into());
        let ThreadOutcome::DoneNotRead(why) = ThreadOutcome::after_sync(Ok(failed)) else {
            panic!("GitHub's part of the sync failed");
        };
        assert!(why.contains("502"), "{why}");
        let mut jira = read(false);
        jira.warnings.push("Atlassian provider: offline".into());
        assert!(matches!(
            ThreadOutcome::after_sync(Ok(jira)),
            ThreadOutcome::Done(_)
        ));
        assert!(matches!(
            ThreadOutcome::after_sync(Ok(SyncReport::default())),
            ThreadOutcome::DoneNotRead(_)
        ));
        assert!(matches!(
            ThreadOutcome::after_sync(Err("locked".into())),
            ThreadOutcome::DoneNotRead(_)
        ));

        // Taken but not read again: a reply is not kept, it is on GitHub.
        let open = thread("PRRT_1", false);
        let mut actions = ThreadActions::default();
        let reply = ThreadAction::Reply("Done.".into());
        actions.start(actions.ask(&open, reply.clone()).unwrap());
        let done = actions.finish("PRRT_1", reply, ThreadOutcome::after_sync(Ok(read(true))));
        assert!(done.report.is_none());
        assert!(
            done.message.starts_with("Replied on GitHub."),
            "{}",
            done.message
        );
        assert_eq!(actions.kept_reply("PRRT_1"), None);
    }

    #[test]
    fn an_outcome_says_whether_github_took_it() {
        let reply = ThreadAction::Reply("Done.".into());
        let failed = ThreadOutcome::Failed("offline".into());
        assert!(!failed.done());
        assert_eq!(
            failed.message(&reply),
            "The reply was not sent (it is kept): offline"
        );
        let unread = ThreadOutcome::DoneNotRead("timeout".into());
        assert!(unread.done());
        assert!(
            unread
                .message(&ThreadAction::Resolve)
                .starts_with("Resolved on GitHub.")
        );
    }

    #[test]
    fn a_lost_write_is_not_said_to_have_not_been_sent() {
        let reply = ThreadAction::Reply("Done.".into());
        let lost = ThreadOutcome::FailedUnknown(
            "GitHub could not be reached: the request timed out for POST https://api.github.com. \
             It is not known whether GitHub took the request: look at the pull request before \
             sending it again."
                .into(),
        );
        assert!(!lost.done());
        let message = lost.message(&reply);
        assert!(!message.contains("not sent"), "{message}");
        assert!(message.contains("outcome is unknown"), "{message}");
        assert!(message.contains("it is kept"), "{message}");

        let resolve = lost.message(&ThreadAction::Resolve);
        assert!(
            resolve.starts_with("The thread's state is unknown"),
            "{resolve}"
        );
        assert!(!resolve.contains("not resolved"), "{resolve}");

        // Its reply is kept for the next time, as after a definite failure.
        let open = thread("PRRT_1", false);
        let mut actions = ThreadActions::default();
        actions.start(actions.ask(&open, reply.clone()).unwrap());
        actions.finish("PRRT_1", reply, ThreadOutcome::FailedUnknown("lost".into()));
        assert_eq!(actions.kept_reply("PRRT_1"), Some("Done."));
    }
}
