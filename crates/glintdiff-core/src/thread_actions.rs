//! What the reviewer can do to a pull request's review thread on GitHub from either app:
//! reply to it, resolve it, reopen it. Each is a write to GitHub, so each is asked for, shown
//! to the reviewer with what it will do ([`ThreadAction::confirm_sentence`]) and sent only when
//! they confirm, on the worker thread ([`crate::worker::WorkerReq::ThreadAction`]). Whether an
//! action can be done at all is decided here ([`ThreadAction::refusal`]), so both apps refuse
//! the same things with the same sentence.
//!
//! These are the reviewer's actions. They are not review tools: the assistant and MCP clients
//! never reply to, resolve or reopen a thread on GitHub.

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
        match self {
            Self::Reply(body) if body.trim().is_empty() => Some("The reply is empty."),
            Self::Reply(body) if body.chars().count() > MAX_REPLY_CHARS => {
                Some("The reply is too long for a review thread.")
            }
            Self::Reply(_) => None,
            Self::Resolve if thread.is_resolved => Some("This thread is resolved already."),
            Self::Reopen if !thread.is_resolved => Some("This thread is open already."),
            Self::Resolve | Self::Reopen if rest_id => Some(
                "GitHub can resolve or reopen this thread only after a sync with a GitHub \
                 login (gh or GITHUB_TOKEN).",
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
}

/// How a thread action the reviewer confirmed ended, as the worker answers it.
#[derive(Debug)]
pub enum ThreadOutcome {
    /// GitHub took it, and the pull request was read again: the threads show what it did.
    Done(Box<SyncReport>),
    /// GitHub took it, but reading the pull request again failed: the threads show what they
    /// were until the next sync.
    DoneNotRead(String),
    /// GitHub did not take it.
    Failed(String),
}

impl ThreadOutcome {
    /// Whether GitHub took the action.
    pub fn done(&self) -> bool {
        !matches!(self, Self::Failed(_))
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
        assert!(unread.message(&ThreadAction::Resolve).starts_with("Resolved on GitHub."));
    }
}
