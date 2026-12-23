//! Where a review comment is, for the lists that show comments (the Comments tab of both
//! frontends) and for the jump from a comment, a pull request thread or a citation to its
//! code. Both frontends take the label of a comment's place, what a jump to it goes to, and
//! the sentence said when its place is not in the diff from here; neither reads an anchor
//! itself.
//!
//! A comment is anchored to its file as a whole, to a line or a range of lines on one side,
//! to a hunk (by the hash of the hunk's changed lines), or to the branch. Which of those still
//! exist is known in two steps: whether the file is among the review's changes is known from
//! the change list, and whether the line or the hunk is in the file only from its diff, once
//! that is loaded ([`line_in_diff`]).

use std::borrow::Cow;

use crate::diff::{DiffLineKind, FileDiff};
use crate::store::{AnchorKind, DiffSide, ReviewComment};

/// What a comment is anchored to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor<'a> {
    /// The branch as a whole: no file, no line.
    Branch,
    /// A file as a whole.
    File { path: &'a str },
    /// Lines `start..=end` of one side of a file.
    Lines {
        path: &'a str,
        side: DiffSide,
        start: u32,
        end: u32,
    },
    /// A hunk of a file, named by the hash of its changed lines (`None` when the comment was
    /// stored without one, which no frontend does).
    Hunk {
        path: &'a str,
        hash: Option<&'a str>,
    },
}

impl<'a> Anchor<'a> {
    /// The anchor of `c`. A line or range comment stored without a line is a comment on its
    /// file, and a comment stored without a path is one on the branch.
    pub fn of(c: &'a ReviewComment) -> Self {
        let Some(path) = c.path.as_deref() else {
            return Self::Branch;
        };
        match c.anchor_kind {
            AnchorKind::Branch => Self::Branch,
            AnchorKind::File => Self::File { path },
            AnchorKind::Hunk => Self::Hunk {
                path,
                hash: c.hunk_hash.as_deref(),
            },
            AnchorKind::Line | AnchorKind::Range => match c.start_line {
                Some(start) => Self::Lines {
                    path,
                    side: c.side,
                    start,
                    end: c.end_line.filter(|&end| end > start).unwrap_or(start),
                },
                None => Self::File { path },
            },
        }
    }

    /// The file the comment is on, if it is on one.
    pub fn path(&self) -> Option<&'a str> {
        match *self {
            Self::Branch => None,
            Self::File { path } | Self::Lines { path, .. } | Self::Hunk { path, .. } => Some(path),
        }
    }

    /// Where in its file the comment is, without the path: `line 12`, `lines 12–14`,
    /// `line 12 (old)` for a line of the old side, `hunk`, `file comment`, `branch comment`.
    pub fn place(&self) -> String {
        match *self {
            Self::Branch => "branch comment".to_string(),
            Self::File { .. } => "file comment".to_string(),
            Self::Hunk { .. } => "hunk".to_string(),
            Self::Lines {
                side, start, end, ..
            } => {
                let lines = if end > start {
                    format!("lines {start}–{end}")
                } else {
                    format!("line {start}")
                };
                match side {
                    DiffSide::New => lines,
                    DiffSide::Old => format!("{lines} (old)"),
                }
            }
        }
    }
}

/// Where a comment is, as one line of text: `src/lib.rs:12`, `src/lib.rs:12–14 (old)`,
/// `src/lib.rs · hunk`, `src/lib.rs · file comment`, or `branch comment`.
pub fn location_label(c: &ReviewComment) -> String {
    let anchor = Anchor::of(c);
    match anchor {
        Anchor::Branch => anchor.place(),
        Anchor::Lines {
            path,
            side,
            start,
            end,
        } => lines_label(path, side, start, end),
        Anchor::File { path } | Anchor::Hunk { path, .. } => {
            format!("{path} · {}", anchor.place())
        }
    }
}

/// Lines `start..=end` of one side of a file, as every label names them: `src/lib.rs:12`,
/// `src/lib.rs:12–14 (old)`.
pub fn lines_label(path: &str, side: DiffSide, start: u32, end: u32) -> String {
    let lines = if end > start {
        format!("{path}:{start}–{end}")
    } else {
        format!("{path}:{start}")
    };
    match side {
        DiffSide::New => lines,
        DiffSide::Old => format!("{lines} (old)"),
    }
}

/// [`location_label`] in at most `max` characters where it can be: the path is shortened
/// ([`shorten_path`]) and what follows it is kept whole. The file name is never shortened, so
/// a label in a list too narrow for it is longer than `max`.
pub fn location_label_within(c: &ReviewComment, max: usize) -> String {
    let full = location_label(c);
    let Some(path) = Anchor::of(c).path() else {
        return full;
    };
    // The label of a comment on a file starts with its path.
    let tail = &full[path.len()..];
    let file_name = path.rsplit('/').next().unwrap_or(path).chars().count();
    let room = max.saturating_sub(tail.chars().count()).max(file_name + 2);
    format!("{}{tail}", shorten_path(path, room))
}

/// `path` shortened to at most `max` characters for a narrow list, keeping its file name and
/// as many of the folders closest to it as fit: `…/src/views.rs`. A file name longer than
/// `max` keeps its end.
pub fn shorten_path(path: &str, max: usize) -> Cow<'_, str> {
    let count = path.chars().count();
    if count <= max {
        return Cow::Borrowed(path);
    }
    let max = max.max(2);
    let budget = max - 1;
    // Whole components from the end while they fit, after the ellipsis.
    let mut start = path.len();
    let mut used = 0;
    for (at, _) in path.rmatch_indices('/') {
        let piece = path[at..start].chars().count();
        if used + piece > budget {
            break;
        }
        used += piece;
        start = at;
    }
    if start == path.len() {
        // Not even the file name fits: its last characters.
        let skip = count - budget;
        let tail: String = path.chars().skip(skip).collect();
        return Cow::Owned(format!("…{tail}"));
    }
    Cow::Owned(format!("…{}", &path[start..]))
}

/// Whether a comment's anchor can still be found from what the change list says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorState {
    /// The file is among the review's changes (or the comment is on the branch). Its line or
    /// hunk is looked for in the diff when the comment is jumped to.
    InChanges,
    /// The file is not among the review's changes any more: the comment is outdated.
    NotInChanges,
}

/// [`AnchorState`] of `c`, where `in_changes` says whether a path is among the changes.
pub fn anchor_state(c: &ReviewComment, in_changes: impl Fn(&str) -> bool) -> AnchorState {
    match Anchor::of(c).path() {
        Some(path) if !in_changes(path) => AnchorState::NotInChanges,
        _ => AnchorState::InChanges,
    }
}

/// Why a new comment cannot be written on `path` (`None`: on the branch), where `in_changes`
/// says whether a path is among the review's changes; `None` when it can. GlintDiff reviews
/// changes: a file the review does not change (one browsed in **All files**, any file of a
/// review with no changes) has no hunk to anchor to and no place in a pull request review, so
/// it gets no new comment. A comment on the branch needs no file and is always allowed.
/// Editing, replying to and resolving a comment that exists already are not new comments.
///
/// `shows_diff_of` says whether the pane shows the diff of a path. A file that is no change
/// can only be there as it was read before it was put back, and is refused too: the comment
/// would be on a change that is gone. The sentence then says so.
pub fn new_comment_refusal(
    path: Option<&str>,
    in_changes: impl Fn(&str) -> bool,
    shows_diff_of: impl Fn(&str) -> bool,
) -> Option<String> {
    let path = path.filter(|path| !in_changes(path))?;
    Some(if shows_diff_of(path) {
        format!(
            "{path} is not changed any more: you are reading the text from before. Comments can \
             only be added to changed files. Press r to reload."
        )
    } else {
        unchanged_file_message(path)
    })
}

/// The line of the loaded `diff` of a comment's file that a jump to the comment puts the
/// cursor on: the first line of its range, or the first changed line of its hunk. `None` when
/// the diff does not have it: a line beyond the file's end, a hunk whose lines changed since,
/// or a comment that is not on a line or a hunk.
///
/// A line inside collapsed context is not in `diff`, but is there once the whole file is
/// shown; a frontend asks again with its whole context before it says the line is gone.
pub fn line_in_diff(c: &ReviewComment, diff: &FileDiff) -> Option<(DiffSide, u32)> {
    match Anchor::of(c) {
        Anchor::Lines {
            side, start: line, ..
        } => diff_has_line(diff, side, line).then_some((side, line)),
        Anchor::Hunk {
            hash: Some(hash), ..
        } => hunk_line(diff, hash),
        _ => None,
    }
}

/// The first changed line of the hunk of `diff` whose hash is `hash`: its first added line,
/// or its first deleted line for a hunk that only deletes.
pub fn hunk_line(diff: &FileDiff, hash: &str) -> Option<(DiffSide, u32)> {
    let hunk = diff.hunks.iter().find(|h| h.hunk_hash == hash)?;
    let changed = hunk
        .lines
        .iter()
        .filter(|l| l.kind != DiffLineKind::Context);
    let mut first_deleted = None;
    for line in changed {
        if let Some(n) = line.new_line.filter(|_| line.kind == DiffLineKind::Added) {
            return Some((DiffSide::New, n));
        }
        if first_deleted.is_none() {
            first_deleted = line.old_line.map(|n| (DiffSide::Old, n));
        }
    }
    first_deleted.or(Some((DiffSide::New, hunk.new_start.max(1))))
}

/// Whether `diff` shows line `line` of `side`.
pub fn diff_has_line(diff: &FileDiff, side: DiffSide, line: u32) -> bool {
    diff.hunks.iter().any(|h| {
        h.lines.iter().any(|l| match side {
            DiffSide::New => l.new_line == Some(line),
            DiffSide::Old => l.old_line == Some(line),
        })
    })
}

// ----- What the status line says ------------------------------------------------------------

/// Said for a jump to a comment on the branch: there is no code to go to.
pub const BRANCH_COMMENT_MESSAGE: &str = "This comment is on the branch, not on a file.";

/// Said when the file of a comment or a thread is not among the review's changes: nothing is
/// opened, because the file may not be in the repository any more.
pub fn not_in_changes_message(path: &str) -> String {
    format!("{path} is not among this review's changes, so its comments cannot be shown.")
}

/// Said when a new comment is asked for on `path`, which the review does not change.
pub fn unchanged_file_message(path: &str) -> String {
    format!("{path} is not changed in this review. Comments can only be added to changed files.")
}

/// Said when line `line` of `side` is not in `path` any more (the file is shorter now).
pub fn missing_line_message(path: &str, side: DiffSide, line: u32) -> String {
    match side {
        DiffSide::New => format!("Line {line} is not in {path} any more."),
        DiffSide::Old => format!("Line {line} of the old side is not in {path}."),
    }
}

/// Said when a comment is on a line of a version of `path` that is not shown
/// ([`ResolvedPart::has_no_line_of`](crate::review_scope::ResolvedPart::has_no_line_of)).
pub fn line_not_shown_message(path: &str, line: u32) -> String {
    format!(
        "The comment on {path}:{line} is not on a line of what is shown. Show all changes to go \
         to it."
    )
}

/// Said when the hunk a comment is on is not in the diff of `path` any more.
pub fn missing_hunk_message(path: &str) -> String {
    format!("The hunk this comment is on is not in the diff of {path} any more.")
}

/// Said when a pull request thread has no line in the local diff.
pub fn thread_without_line_message(path: &str) -> String {
    format!("This thread is on {path} as a whole; showing the file.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{DiffHunk, DiffLine};
    use crate::store::CommentState;
    use chrono::{DateTime, Utc};

    fn comment(
        path: Option<&str>,
        kind: AnchorKind,
        side: DiffSide,
        start: Option<u32>,
        end: Option<u32>,
        hash: Option<&str>,
    ) -> ReviewComment {
        ReviewComment {
            id: 1,
            session_id: 1,
            path: path.map(str::to_string),
            anchor_kind: kind,
            side,
            start_line: start,
            end_line: end,
            hunk_hash: hash.map(str::to_string),
            label: "change".into(),
            blocking: false,
            state: CommentState::Open,
            body: String::new(),
            snippet: None,
            github_comment_id: None,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
            edited_at: None,
            fold: Default::default(),
            replies: Vec::new(),
        }
    }

    fn line(kind: DiffLineKind, old: Option<u32>, new: Option<u32>) -> DiffLine {
        DiffLine {
            kind,
            old_line: old,
            new_line: new,
            content: String::new(),
            inline_spans: Vec::new(),
        }
    }

    fn diff() -> FileDiff {
        let hunk = |hash: &str, lines: Vec<DiffLine>, new_start| DiffHunk {
            index: 0,
            hunk_hash: hash.to_string(),
            header: String::new(),
            old_start: 1,
            old_count: 0,
            new_start,
            new_count: 0,
            lines,
            side_by_side: Vec::new(),
            hidden_before: 0,
        };
        FileDiff {
            path: "src/lib.rs".to_string(),
            old_path: None,
            is_binary: false,
            truncated: false,
            total_old_lines: 30,
            total_new_lines: 30,
            additions: 1,
            deletions: 2,
            hunks: vec![
                hunk(
                    "adds",
                    vec![
                        line(DiffLineKind::Context, Some(4), Some(4)),
                        line(DiffLineKind::Deleted, Some(5), None),
                        line(DiffLineKind::Added, None, Some(5)),
                    ],
                    4,
                ),
                hunk(
                    "deletes",
                    vec![
                        line(DiffLineKind::Context, Some(19), Some(19)),
                        line(DiffLineKind::Deleted, Some(20), None),
                    ],
                    19,
                ),
            ],
            hidden_after: 0,
        }
    }

    #[test]
    fn labels_name_the_file_and_the_line_range_side_or_kind_of_anchor() {
        let at = |kind, side, start, end| {
            location_label(&comment(Some("src/lib.rs"), kind, side, start, end, None))
        };
        assert_eq!(
            at(AnchorKind::Line, DiffSide::New, Some(12), Some(12)),
            "src/lib.rs:12"
        );
        assert_eq!(
            at(AnchorKind::Range, DiffSide::New, Some(12), Some(14)),
            "src/lib.rs:12–14"
        );
        assert_eq!(
            at(AnchorKind::Line, DiffSide::Old, Some(3), None),
            "src/lib.rs:3 (old)"
        );
        assert_eq!(
            at(AnchorKind::File, DiffSide::New, None, None),
            "src/lib.rs · file comment"
        );
        assert_eq!(
            at(AnchorKind::Hunk, DiffSide::New, None, None),
            "src/lib.rs · hunk"
        );
        // A line comment stored without its line is on the file.
        assert_eq!(
            at(AnchorKind::Line, DiffSide::New, None, None),
            "src/lib.rs · file comment"
        );
        let branch = comment(None, AnchorKind::Branch, DiffSide::New, None, None, None);
        assert_eq!(location_label(&branch), "branch comment");
        // In a narrow list the path gives way, never the line.
        let deep = comment(
            Some("crates/glintdiff-gui/src/views.rs"),
            AnchorKind::Range,
            DiffSide::Old,
            Some(10),
            Some(11),
            None,
        );
        assert_eq!(
            location_label_within(&deep, 26),
            "…/src/views.rs:10–11 (old)"
        );
        assert_eq!(
            location_label_within(&deep, 80),
            "crates/glintdiff-gui/src/views.rs:10–11 (old)"
        );
        assert_eq!(location_label_within(&deep, 4), "…/views.rs:10–11 (old)");
        assert_eq!(Anchor::of(&branch).path(), None);
    }

    #[test]
    fn a_shortened_path_keeps_its_file_name_and_the_folders_next_to_it() {
        let path = "crates/glintdiff-gui/src/views.rs";
        assert_eq!(shorten_path(path, 80), path);
        assert_eq!(shorten_path(path, 15), "…/src/views.rs");
        assert_eq!(shorten_path(path, 10), "…/views.rs");
        assert_eq!(shorten_path(path, 6), "…ws.rs");
        assert!(shorten_path(path, 0).chars().count() <= 2);
        assert_eq!(shorten_path("a/é/ü.rs", 7), "…/ü.rs");
    }

    #[test]
    fn a_comment_on_a_file_outside_the_changes_is_outdated() {
        let c = comment(
            Some("gone.rs"),
            AnchorKind::Line,
            DiffSide::New,
            Some(1),
            None,
            None,
        );
        assert_eq!(
            anchor_state(&c, |p| p == "src/lib.rs"),
            AnchorState::NotInChanges
        );
        assert_eq!(anchor_state(&c, |p| p == "gone.rs"), AnchorState::InChanges);
        let branch = comment(None, AnchorKind::Branch, DiffSide::New, None, None, None);
        assert_eq!(anchor_state(&branch, |_| false), AnchorState::InChanges);
    }

    #[test]
    fn a_new_comment_is_refused_on_a_file_outside_the_changes() {
        let changed = |p: &str| p == "src/lib.rs";
        let refusal = |path, shown: Option<&str>| {
            new_comment_refusal(path, changed, |p: &str| shown == Some(p))
        };
        assert_eq!(refusal(Some("src/lib.rs"), None), None);
        assert_eq!(refusal(Some("src/lib.rs"), Some("src/lib.rs")), None);
        assert_eq!(
            refusal(Some("README.md"), Some("src/lib.rs")).as_deref(),
            Some(
                "README.md is not changed in this review. Comments can only be added to \
                 changed files."
            )
        );
        // The file was a change, and its diff from then is still being read.
        assert_eq!(
            refusal(Some("README.md"), Some("README.md")).as_deref(),
            Some(
                "README.md is not changed any more: you are reading the text from before. \
                 Comments can only be added to changed files. Press r to reload."
            )
        );
        // A review with no changes refuses every file, never the branch.
        let none = |_: &str| false;
        assert!(new_comment_refusal(Some("src/lib.rs"), none, none).is_some());
        assert_eq!(new_comment_refusal(None, none, none), None);
    }

    #[test]
    fn a_line_or_hunk_is_found_in_the_diff_only_while_it_is_there() {
        let d = diff();
        let on = |kind, side, start, hash| {
            line_in_diff(
                &comment(Some("src/lib.rs"), kind, side, start, None, hash),
                &d,
            )
        };
        assert_eq!(
            on(AnchorKind::Line, DiffSide::New, Some(5), None),
            Some((DiffSide::New, 5))
        );
        assert_eq!(
            on(AnchorKind::Line, DiffSide::Old, Some(20), None),
            Some((DiffSide::Old, 20))
        );
        // Not in the diff: outside its hunks, or past the end.
        assert_eq!(on(AnchorKind::Line, DiffSide::New, Some(99), None), None);
        // A hunk: its first added line, or its first deleted line when it only deletes.
        assert_eq!(
            on(AnchorKind::Hunk, DiffSide::New, None, Some("adds")),
            Some((DiffSide::New, 5))
        );
        assert_eq!(
            on(AnchorKind::Hunk, DiffSide::New, None, Some("deletes")),
            Some((DiffSide::Old, 20))
        );
        assert_eq!(
            on(AnchorKind::Hunk, DiffSide::New, None, Some("edited")),
            None
        );
        assert_eq!(on(AnchorKind::File, DiffSide::New, None, None), None);
    }
}
