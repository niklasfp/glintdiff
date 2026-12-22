//! Which part of a pull request or a comparison is shown, for both frontends.
//!
//! The modes of the checked-out branch are targets of their own ([`DiffTarget`]). A
//! [`DiffTarget::Range`] is one review whose changes can be shown whole or in part
//! ([`RangePart`]): what is new since the reviewer's last review of it, or one of its commits.
//! The part never changes which review it is, so its session, marks and comments are those of
//! the whole ([`DiffTarget::same_review`]).
//!
//! **Since the last review** compares two heads: the one last reviewed and the one there is
//! now. A head counts as reviewed when a review was published from it, or when every file was
//! marked reviewed at it ([`ReviewedHead`], [`since_which_head`]). Heads are only remembered by
//! their id. After a force push the old commit is in no branch any more, and Git removes it
//! some time later: the whole is then shown, and [`ResolvedPart::note`] says why.
//!
//! What a part shows is not the change that is reviewed and published, so two things are
//! decided here for both frontends: what a mark in a part means ([`ResolvedPart::mark_refusal`])
//! and which lines a comment can be on ([`ResolvedPart::comment_refusal`]).

use serde::{Deserialize, Serialize};

use crate::git::{DiffTarget, RepoContext};
use crate::store::DiffSide;

/// Characters of a commit id in a sentence.
const SHORT_ID: usize = 8;

/// Which changes of a [`DiffTarget::Range`] are asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "part", rename_all = "snake_case")]
pub enum RangePart {
    /// `merge-base(base, head) -> head`: all of them.
    #[default]
    All,
    /// The head last reviewed `-> head`.
    SinceReview,
    /// `parent(rev) -> rev`, for a commit of the range.
    Commit { rev: String },
}

impl RangePart {
    pub fn is_all(&self) -> bool {
        *self == Self::All
    }
}

/// What a [`RangePart`] came to when the review was resolved. It is worked out again with
/// every reload, against the head there is then.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "part", rename_all = "snake_case")]
pub enum ResolvedPart {
    /// All changes, as asked for. Also every target that is not a range.
    #[default]
    All,
    /// The changes since `head`, the full id of the head last reviewed. It is the current head
    /// when a review of that was published: nothing is new then.
    Since { head: String },
    /// All changes: `head` was reviewed, and that commit is not in the repository any more.
    SinceGone { head: String },
    /// All changes: no earlier head was reviewed.
    SinceNothing,
    /// The change of one commit against its first parent.
    Commit {
        oid: String,
        parent: Option<String>,
        summary: String,
    },
    /// All changes: `rev` is no commit of the range any more.
    CommitGone { rev: String },
}

/// A head at which the reviewer reviewed files of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewedHead {
    pub oid: String,
    /// When the first file was marked at it or its review was published, in milliseconds.
    pub started_at: i64,
    /// When every file was marked at it, or its review was published.
    pub finished_at: Option<i64>,
    /// Whether a review was published from it.
    pub published: bool,
}

/// The head "since your last review" starts at, out of `heads`, when the review is at
/// `current`; `None` when there is none.
///
/// A published review of the current head means that nothing is new. Otherwise it is the
/// earlier head whose review was finished last. When none was finished it is the first head
/// that was worked on, never a later one: a file left out there may have changed before the
/// later one, and nobody would be told. Marks made at the current head are the review that
/// is going on, so they never make it empty.
pub fn since_which_head<'a>(heads: &'a [ReviewedHead], current: &str) -> Option<&'a ReviewedHead> {
    if let Some(done) = heads.iter().find(|h| h.oid == current && h.published) {
        return Some(done);
    }
    let earlier = || heads.iter().filter(|h| h.oid != current);
    earlier()
        .filter(|h| h.finished_at.is_some())
        .max_by_key(|h| h.finished_at)
        .or_else(|| earlier().min_by_key(|h| h.started_at))
}

impl ResolvedPart {
    /// Whether all changes are shown, asked for or not.
    pub fn shows_all(&self) -> bool {
        !matches!(self, Self::Since { .. } | Self::Commit { .. })
    }

    /// Why all changes are shown although a part was asked for.
    pub fn fell_back(&self) -> bool {
        matches!(
            self,
            Self::SinceGone { .. } | Self::SinceNothing | Self::CommitGone { .. }
        )
    }

    /// The line above the changes that says what is shown when that is not simply all of them,
    /// where `shown` is how many files there are; `None` for all changes.
    pub fn note(&self, shown: usize) -> Option<String> {
        Some(match self {
            Self::All => return None,
            Self::Since { head } if shown == 0 => format!(
                "Nothing has changed since your last review, at {}.",
                short(head)
            ),
            Self::Since { head } => format!(
                "Only what changed since your last review, at {}.",
                short(head)
            ),
            Self::SinceGone { head } => format!(
                "The commit you last reviewed, {}, is gone, as it is after a force push. All \
                 changes are shown.",
                short(head)
            ),
            Self::SinceNothing => {
                "You have not reviewed an earlier version here. All changes are shown.".to_string()
            }
            Self::Commit { oid, summary, .. } => format!("Only commit {}: {summary}", short(oid)),
            Self::CommitGone { rev } => format!(
                "Commit {} is not part of this any more. All changes are shown.",
                short(rev)
            ),
        })
    }

    /// Why nothing can be marked reviewed in this part; `None` when it can.
    ///
    /// A mark says that the file's whole change was read. What is new since the last review
    /// is the rest of a change that was read before, so a mark made there is one of the whole
    /// file. One commit of several is not the whole change of a file.
    pub fn mark_refusal(&self) -> Option<&'static str> {
        matches!(self, Self::Commit { .. }).then_some(
            "One commit is not the whole change of a file. Show all changes to mark it reviewed.",
        )
    }

    /// Why a new comment cannot be on a line of `side`; `None` when it can. `head` is the full
    /// id of the review's head.
    ///
    /// A comment is anchored to a line of the head or of the base, and is published there. A
    /// part's lines count only where they are the lines of one of the two: the new side is the
    /// head's in what is new since the last review and in the newest commit. The old side is
    /// some version in between.
    pub fn comment_refusal(&self, side: DiffSide, head: Option<&str>) -> Option<&'static str> {
        match self {
            Self::Commit { oid, .. } if Some(oid.as_str()) != head => Some(
                "These are the lines of an older commit. Show all changes to comment on a line.",
            ),
            Self::Since { .. } | Self::Commit { .. } if side == DiffSide::Old => Some(
                "This line is not in what the change started from. Show all changes to comment on \
                 a deleted line.",
            ),
            _ => None,
        }
    }
}

/// The start of a commit id. A rev from the command line need not be ASCII.
fn short(id: &str) -> String {
    id.chars().take(SHORT_ID).collect()
}

/// A part of the review that can be shown, for the list both frontends offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub label: String,
    /// What tells it apart further: a commit's short id. Empty otherwise.
    pub detail: String,
    pub target: DiffTarget,
}

/// The parts of the review `target` shows that can be shown instead, in the order they are
/// listed: for the checked-out branch its modes, for a range [`RangePart`], then the commits,
/// newest first and at most `max_commits`.
pub fn scopes(target: &DiffTarget, context: &RepoContext, max_commits: usize) -> Vec<Scope> {
    let scope = |label: &str, target: DiffTarget| Scope {
        label: label.to_string(),
        detail: String::new(),
        target,
    };
    let range = !target.is_checked_out();
    let part = |part: RangePart| target.with_part(part);
    let mut out = if range {
        vec![
            scope(ALL_CHANGES, part(RangePart::All)),
            scope(SINCE_REVIEW, part(RangePart::SinceReview)),
        ]
    } else {
        vec![
            scope(ALL_CHANGES, DiffTarget::BranchAndWorkingTree),
            scope(SINCE_REVIEW, DiffTarget::SinceLastReview),
            scope("Uncommitted", DiffTarget::UncommittedOnly),
            scope("Committed", DiffTarget::CommittedOnly),
        ]
    };
    out.extend(context.commits.iter().take(max_commits).map(|c| Scope {
        label: c.summary.clone(),
        detail: c.short_oid.clone(),
        target: if range {
            part(RangePart::Commit { rev: c.oid.clone() })
        } else {
            DiffTarget::SingleCommit { rev: c.oid.clone() }
        },
    }));
    out
}

const ALL_CHANGES: &str = "All changes";
const SINCE_REVIEW: &str = "Since your last review";

/// The name of the scope `target` shows: `All changes`, `Since your last review`, or the
/// subject of a commit. What was asked for, also when all changes are shown in its place.
pub fn scope_name(target: &DiffTarget, context: &RepoContext) -> String {
    let commit = |rev: &str| {
        context
            .commits
            .iter()
            .find(|c| c.oid.starts_with(rev))
            .map_or_else(|| format!("Commit {}", short(rev)), |c| c.summary.clone())
    };
    match target {
        DiffTarget::BranchAndWorkingTree => ALL_CHANGES.to_string(),
        DiffTarget::SinceLastReview => SINCE_REVIEW.to_string(),
        DiffTarget::UncommittedOnly => "Uncommitted".to_string(),
        DiffTarget::CommittedOnly => "Committed".to_string(),
        DiffTarget::SingleCommit { rev } => commit(rev),
        DiffTarget::Range { part, .. } => match part {
            RangePart::All => ALL_CHANGES.to_string(),
            RangePart::SinceReview => SINCE_REVIEW.to_string(),
            RangePart::Commit { rev } => commit(rev),
        },
    }
}

/// The line above the changes when not everything is shown, or everything in place of a part
/// that was asked for ([`ResolvedPart::note`]); `None` for all changes. `shown` is how many
/// files there are.
pub fn scope_note(target: &DiffTarget, context: &RepoContext, shown: usize) -> Option<String> {
    match target {
        DiffTarget::BranchAndWorkingTree => None,
        DiffTarget::Range { .. } => context.part.note(shown),
        DiffTarget::SinceLastReview if shown == 0 => {
            Some("Nothing has changed since you reviewed it.".to_string())
        }
        DiffTarget::SinceLastReview => {
            Some("Only what changed since you reviewed it, and files you have not.".to_string())
        }
        DiffTarget::UncommittedOnly => Some("Only what is not committed yet.".to_string()),
        DiffTarget::CommittedOnly => {
            Some("Only what is committed, without the working tree.".to_string())
        }
        DiffTarget::SingleCommit { rev } => {
            let subject = context.commits.iter().find(|c| c.oid.starts_with(rev));
            Some(match subject {
                Some(commit) => format!("Only commit {}: {}", short(rev), commit.summary),
                None => format!("Only commit {}.", short(rev)),
            })
        }
    }
}
