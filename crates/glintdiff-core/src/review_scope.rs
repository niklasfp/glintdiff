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
//! What a part shows is not the change that is reviewed and published, so these are decided in
//! one place for both frontends:
//!
//! - **What a mark means.** It covers what was on screen and nothing else
//!   ([`crate::range_marks`]): it is one of the file, or only of what is shown
//!   ([`MarkOutcome::ShownOnly`]). One commit takes no marks ([`ResolvedPart::mark_refusal`]).
//! - **When a review is done.** A head is finished when every file of the whole range is
//!   reviewed, so progress is counted over the whole in every part, and what is left outside
//!   the part is named ([`Elsewhere`], [`scope_note`]).
//! - **Which lines a comment can be on** ([`ResolvedPart::comment_refusal`]).

use serde::{Deserialize, Serialize};

use crate::ReviewProgressSummary;
use crate::git::{DiffTarget, FileChangeKind, FileChangeStat, RepoContext};
use crate::store::{AnchorKind, DiffSide, ReviewComment};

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
    ///
    /// `merge_base` is what that head was compared with then, when it is known: the base can
    /// have taken over part of the branch since.
    Since {
        head: String,
        merge_base: Option<String>,
    },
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

/// What a mark came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkOutcome {
    /// The mark is one of the file.
    Complete,
    /// Only what is shown is marked: there is more of the file that was never reviewed.
    ShownOnly,
}

impl MarkOutcome {
    /// What the status line says after the file at `path` was marked reviewed; `None` when the
    /// file is.
    pub fn sentence(self, path: &str) -> Option<String> {
        let name = path.rsplit('/').next().unwrap_or(path);
        (self == Self::ShownOnly).then(|| {
            format!(
                "Marked what is shown. {name} is not reviewed as a whole: show all changes to \
                 review the rest."
            )
        })
    }
}

/// How many of the files left outside a part are named.
const NAMED_ELSEWHERE: usize = 3;
/// The longest path in a sentence.
const PATH_IN_SENTENCE: usize = 48;

/// The files of a range that have changes left to review outside the part that is shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Elsewhere {
    pub count: usize,
    /// The first of them.
    pub names: Vec<String>,
}

impl Elsewhere {
    pub(crate) fn add(&mut self, path: &str) {
        self.count += 1;
        if self.names.len() < NAMED_ELSEWHERE {
            self.names.push(path.to_string());
        }
    }

    /// `Not reviewed outside of this: a.rs, b.rs and 3 more.`; `None` when there are none.
    pub fn sentence(&self) -> Option<String> {
        let names: Vec<String> = self
            .names
            .iter()
            .map(|path| crate::comment_location::shorten_path(path, PATH_IN_SENTENCE).into_owned())
            .collect();
        let more = self.count - self.names.len();
        let list = match (names.as_slice(), more) {
            ([], _) => return None,
            ([one], 0) => one.clone(),
            ([first @ .., last], 0) => format!("{} and {last}", first.join(", ")),
            (all, more) => format!("{} and {more} more", all.join(", ")),
        };
        Some(format!("Not reviewed outside of this: {list}."))
    }
}

/// A head at which the reviewer reviewed files of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewedHead {
    pub oid: String,
    /// The commit it was compared with; `None` when that was not recorded.
    pub merge_base: Option<String>,
    /// When the first file was marked at it or its review was published, in milliseconds.
    pub started_at: i64,
    /// When every file of the range was reviewed at it, or its review was published.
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
    fn note(&self, shown: usize) -> Option<String> {
        Some(match self {
            Self::All => return None,
            Self::Since { head, .. } if shown == 0 => format!(
                "Nothing has changed since your last review, at {}.",
                short(head)
            ),
            Self::Since { head, .. } => format!(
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
    /// One commit of several is not the whole change of a file, and what it changed may have
    /// changed again since.
    pub fn mark_refusal(&self) -> Option<&'static str> {
        matches!(self, Self::Commit { .. }).then_some(
            "One commit is not the whole change of a file. Show all changes to mark it reviewed.",
        )
    }

    /// Why a new comment cannot be on a line of `side` of the file `row` lists; `None` when it
    /// can. `head` is the full id of the review's head.
    ///
    /// A comment is anchored to a line of the head or of the base, and is published there. A
    /// part's lines count only where they are the lines of one of the two: the new side is the
    /// head's in what is new since the last review and in the newest commit. The old side is
    /// some version in between.
    ///
    /// A file that is not among all changes any more is shown by a part that takes its change
    /// back. A pull request has no line of it, and a host refuses the whole review for one.
    pub fn new_line_comment_refusal(
        &self,
        side: DiffSide,
        head: Option<&str>,
        row: Option<&FileChangeStat>,
    ) -> Option<&'static str> {
        // First, because showing all changes would not help here.
        if let Some(row) = row.filter(|row| !self.shows_all() && row.whole.is_none()) {
            if row.kind == FileChangeKind::Deleted {
                // It never was in the base, or it is there under the name it has now.
                return Some(
                    "All changes together do not list a file of this name, so no line of it \
                     takes a comment. Write it in the summary of the review.",
                );
            }
            return Some(
                "All changes together leave this file as it was, so no line of it takes a \
                 comment. Write it in the summary of the review.",
            );
        }
        self.comment_refusal(side, head)
    }

    /// Whether `comment` is on a line of a version of the file that is not shown: the line of
    /// that number is another one here. Such a comment is not drawn and not jumped to.
    pub fn has_no_line_of(&self, comment: &ReviewComment, head: Option<&str>) -> bool {
        matches!(comment.anchor_kind, AnchorKind::Line | AnchorKind::Range)
            && self.comment_refusal(comment.side, head).is_some()
    }

    /// Why a comment cannot be shown on a line of `side`, by the version of the file there.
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

/// A part of the review that can be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub label: String,
    /// What tells it apart further: a commit's short id. Empty otherwise.
    pub detail: String,
    pub target: DiffTarget,
}

/// The parts of the review `target` shows that can be shown instead, in the order the desktop
/// app lists them. The terminal app has the modes on their keys and "since your last review",
/// and no list of commits: for the checked-out branch its modes, for a range [`RangePart`], then the commits,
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
/// that was asked for ([`ResolvedPart::note`]), with what is left to review outside of it;
/// `None` for all changes. `summary` is that of the list.
pub fn scope_note(
    target: &DiffTarget,
    context: &RepoContext,
    summary: &ReviewProgressSummary,
) -> Option<String> {
    let shown = summary.shown_files;
    match target {
        DiffTarget::BranchAndWorkingTree => None,
        DiffTarget::Range { .. } => {
            let note = context.part.note(shown)?;
            Some(match summary.elsewhere.sentence() {
                // A commit's subject has no full stop of its own.
                Some(left) if note.ends_with('.') => format!("{note} {left}"),
                Some(left) => format!("{note}. {left}"),
                None => note,
            })
        }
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
