//! The rules for showing a pull request's review threads next to the reviewer's own comments:
//! where a thread goes in a file's diff ([`place_in_diff`]), or why it goes nowhere
//! ([`Unplaced`]); which threads are the copies of comments GlintDiff published itself
//! ([`shown_threads`]); the text of a thread's place ([`location_label`]); and whether its
//! card is folded ([`ThreadFolds`]).
//!
//! A thread's place is never guessed. A current thread is on its line when the diff has that
//! line and, where the host said what the line read, it still reads so. An outdated thread is
//! on the line it was written on only when the diff has that line reading as it did then;
//! otherwise it is listed with the reason and drawn nowhere.
//!
//! Threads are the host's: nothing here writes to the store, and a fold of a thread's card is
//! kept in memory for as long as the review is shown.

use std::collections::HashMap;

use crate::comment_labels::LabelSet;
use crate::diff::FileDiff;
use crate::providers::{PrReviewSummary, PrReviewThread};
use crate::store::{AnchorKind, DiffSide, ReviewComment};

/// Where a thread goes in its file's diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadPlace {
    /// Under this line.
    Line { side: DiffSide, line: u32 },
    /// On the file as a whole: the thread has no line and never had one.
    File,
    /// Nowhere, for this reason.
    Unplaced(Unplaced),
}

/// Why a thread is drawn nowhere in its file's diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unplaced {
    /// The thread's line is not among the lines the diff shows. It may be in collapsed
    /// context: a frontend asks again with the whole file before it says so.
    LineNotInDiff,
    /// The line reads otherwise here than it did on the pull request: the files under review
    /// are not the pull request's head.
    LineChanged,
    /// Newer commits changed the lines the thread is on, and the line it was written on is not
    /// in the diff as it read then.
    Outdated,
}

impl Unplaced {
    /// The sentence that says why a thread is listed but not drawn on a line.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::LineNotInDiff => "Its line is not part of the diff.",
            Self::LineChanged => "Its line reads differently here than on the pull request.",
            Self::Outdated => {
                "Outdated: the line it was written on has changed since, so it is not shown \
                 in the diff."
            }
        }
    }
}

/// How many lines, up to and including a thread's line, are compared with the diff before a
/// thread is put on it.
const MATCH_LINES: usize = 4;

/// Where `thread` goes in `diff`, the diff of its file.
///
/// The lines that end the host's diff hunk of the thread (up to [`MATCH_LINES`], on the
/// thread's side) are compared with the lines of the diff that end at the thread's line. An
/// outdated thread goes on the line it was written on only when they read the same and at
/// least one of them says something (not only blanks and punctuation: a `}` or an empty line
/// is found anywhere); a current thread goes on its line unless they read differently.
pub fn place_in_diff(thread: &PrReviewThread, diff: &FileDiff) -> ThreadPlace {
    let matched = |line: u32| {
        thread
            .diff_hunk
            .as_deref()
            .map_or(HunkMatch::Unknown, |hunk| {
                compare_hunk(hunk, diff, thread.side, line)
            })
    };
    if thread.is_outdated {
        let placed = thread.original_line.filter(|&line| {
            line_text(diff, thread.side, line).is_some() && matched(line) == HunkMatch::Same
        });
        return match placed {
            Some(line) => ThreadPlace::Line {
                side: thread.side,
                line,
            },
            None => ThreadPlace::Unplaced(Unplaced::Outdated),
        };
    }
    let Some(line) = thread.line else {
        return match thread.original_line {
            // A line once, none now, and not reported outdated: a host that did not say.
            Some(_) => ThreadPlace::Unplaced(Unplaced::Outdated),
            None => ThreadPlace::File,
        };
    };
    if line_text(diff, thread.side, line).is_none() {
        return ThreadPlace::Unplaced(Unplaced::LineNotInDiff);
    }
    match matched(line) {
        HunkMatch::Differs => ThreadPlace::Unplaced(Unplaced::LineChanged),
        HunkMatch::Same | HunkMatch::Unknown => ThreadPlace::Line {
            side: thread.side,
            line,
        },
    }
}

/// What comparing a thread's diff hunk with the diff says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HunkMatch {
    /// All the lines compared read the same, and one of them says something.
    Same,
    /// A line reads differently.
    Differs,
    /// Nothing to tell by: no hunk, no line of it in the diff, or only lines that could be
    /// anywhere.
    Unknown,
}

/// Compares the last lines of `hunk` on `side` with the lines of `diff` that end at `line`.
///
/// They read the same only when there are [`MATCH_LINES`] of them (or as many as there are
/// from the first line of the file), the diff shows every one of them, each reads as the hunk
/// has it, and one of them says something. One line that matches is not enough: a
/// `return Ok(());` or a `}` is found in many places.
fn compare_hunk(hunk: &str, diff: &FileDiff, side: DiffSide, line: u32) -> HunkMatch {
    let tail = hunk_tail(hunk, side);
    // The hunk reaches the top of the file when its lines end at `line` and start at line 1.
    let whole = tail.len() == MATCH_LINES || tail.len() as u32 == line;
    let mut complete = whole && !tail.is_empty();
    let mut says_something = false;
    for (back, expected) in tail.iter().rev().enumerate() {
        let Some(n) = line.checked_sub(back as u32).filter(|&n| n > 0) else {
            complete = false;
            break;
        };
        let Some(text) = line_text(diff, side, n) else {
            complete = false;
            continue;
        };
        if text != *expected {
            return HunkMatch::Differs;
        }
        says_something |= text.chars().any(char::is_alphanumeric);
    }
    if complete && says_something {
        HunkMatch::Same
    } else {
        HunkMatch::Unknown
    }
}

/// The last [`MATCH_LINES`] lines of a diff hunk as the host shows it that are lines of
/// `side`, without their `+`, `-` or space: the last of them is the line a comment was
/// written on.
fn hunk_tail(hunk: &str, side: DiffSide) -> Vec<&str> {
    let mut lines: Vec<&str> = hunk
        .lines()
        .filter(|l| !l.starts_with("@@") && !l.starts_with('\\'))
        .filter_map(|l| {
            let (mark, text) = match l.chars().next() {
                Some(c @ ('+' | '-' | ' ')) => (c, &l[1..]),
                // An empty context line can lose its space on the way.
                _ => (' ', l),
            };
            let on_side = match side {
                DiffSide::New => mark != '-',
                DiffSide::Old => mark != '+',
            };
            on_side.then(|| text.trim_end_matches('\r'))
        })
        .collect();
    let skip = lines.len().saturating_sub(MATCH_LINES);
    lines.drain(..skip);
    lines
}

/// The text of line `line` of `side` in `diff`, when the diff shows it.
fn line_text(diff: &FileDiff, side: DiffSide, line: u32) -> Option<&str> {
    diff.hunks.iter().flat_map(|h| &h.lines).find_map(|l| {
        let n = match side {
            DiffSide::New => l.new_line,
            DiffSide::Old => l.old_line,
        };
        (n == Some(line)).then(|| l.content.trim_end_matches(['\n', '\r']))
    })
}

/// A thread of a file's diff: its index in the pull request's threads, the local comment
/// whose copy opens it, and where it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedThread {
    pub index: usize,
    pub copy_of: Option<i64>,
    pub place: ThreadPlace,
}

/// The threads of `threads` on the file at `path` that are shown next to `local`
/// ([`shown_threads`]), each with its place in `diff`, the file's diff, in their order.
pub fn placed_in_file(
    threads: &[PrReviewThread],
    local: &[ReviewComment],
    labels: &LabelSet,
    path: &str,
    diff: &FileDiff,
) -> Vec<PlacedThread> {
    threads
        .iter()
        .enumerate()
        .filter(|(_, t)| t.path == path)
        .filter_map(|(index, thread)| {
            let copy_of = published_copy(thread, local, labels);
            let shown = ShownThread { thread, copy_of };
            (copy_of.is_none() || !shown.comments().is_empty()).then(|| PlacedThread {
                index,
                copy_of,
                place: place_in_diff(thread, diff),
            })
        })
        .collect()
}

/// Where a thread is, as one line of text: `src/lib.rs:12`, `src/lib.rs:12 (old)`,
/// `src/lib.rs:12 (outdated)`, or `src/lib.rs · file comment`.
pub fn location_label(thread: &PrReviewThread) -> String {
    let path = &thread.path;
    let line = if thread.is_outdated {
        thread.original_line
    } else {
        thread.line
    };
    let Some(line) = line else {
        return if thread.is_outdated {
            format!("{path} · outdated")
        } else {
            format!("{path} · file comment")
        };
    };
    let mut label = format!("{path}:{line}");
    if thread.side == DiffSide::Old {
        label.push_str(" (old)");
    }
    if thread.is_outdated {
        label.push_str(" (outdated)");
    }
    label
}

/// [`location_label`] in at most `max` characters for a narrow list: the path is shortened from
/// the left ([`crate::comment_location::shorten_path`]), never the line or what follows it.
/// The file name is always kept, so a very narrow list can get a longer label.
pub fn location_label_within(thread: &PrReviewThread, max: usize) -> String {
    let full = location_label(thread);
    let path = thread.path.as_str();
    let tail = &full[path.len()..];
    let file_name = path.rsplit('/').next().unwrap_or(path).chars().count();
    let room = max.saturating_sub(tail.chars().count()).max(file_name + 2);
    format!(
        "{}{tail}",
        crate::comment_location::shorten_path(path, room)
    )
}

/// A thread as the lists show it, and the local comment it is the published copy of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShownThread<'a> {
    pub thread: &'a PrReviewThread,
    /// The local comment the thread's first comment is the published copy of. The local card
    /// stands for that comment; the thread shows its replies only.
    pub copy_of: Option<i64>,
}

impl<'a> ShownThread<'a> {
    /// The comments of the thread to show: all of them, or only the replies when the first one
    /// is a copy of a local comment.
    pub fn comments(&self) -> &'a [crate::providers::PrThreadComment] {
        let comments = self.thread.comments.as_slice();
        match self.copy_of {
            Some(_) => comments.get(1..).unwrap_or_default(),
            None => comments,
        }
    }
}

impl ShownThread<'_> {
    /// What a folded card says after its heading: how many comments it folds away and the
    /// first line of the first, `2 comments — Is this still needed?`.
    pub fn folded_line(&self) -> String {
        let comments = self.comments();
        let count = match comments.len() {
            1 => "1 comment".to_string(),
            n => format!("{n} comments"),
        };
        match comments.first() {
            Some(first) => {
                format!("{count} — {}", crate::comment_fold::first_line(&first.body))
            }
            None => count,
        }
    }
}

/// Said when the key that edits a comment is pressed on a thread from GitHub. Replying,
/// resolving and reopening are [`crate::thread_actions`].
pub const ON_GITHUB_MESSAGE: &str =
    "This thread is on GitHub: its comments are edited on the pull request's page.";

/// The threads of `threads` to show next to `local`, in their order. A thread whose first
/// comment is the copy of a comment GlintDiff published is shown only when somebody replied
/// to it, and then for its replies; one with nothing but the copy is not shown at all, since
/// the local card says the same.
pub fn shown_threads<'a>(
    threads: &'a [PrReviewThread],
    local: &[ReviewComment],
    labels: &LabelSet,
) -> Vec<ShownThread<'a>> {
    threads
        .iter()
        .filter_map(|thread| {
            let copy_of = published_copy(thread, local, labels);
            let shown = ShownThread { thread, copy_of };
            (copy_of.is_none() || !shown.comments().is_empty()).then_some(shown)
        })
        .collect()
}

/// The local comment whose published copy opens `thread`: one published in the review the
/// thread's first comment came in, on the same file, line and side, saying what that comment
/// says. A comment edited on the host since says something else and is not matched, so both
/// are shown.
pub fn published_copy(
    thread: &PrReviewThread,
    local: &[ReviewComment],
    labels: &LabelSet,
) -> Option<i64> {
    let first = thread.comments.first()?;
    let review = first.review_id?;
    // The line a comment was published on is the line it was written on, which stays the
    // thread's original line when newer commits move it.
    let line = thread.original_line.or(thread.line)?;
    local
        .iter()
        .find(|c| {
            c.github_comment_id.as_deref().and_then(published_review_id) == Some(review)
                && matches!(c.anchor_kind, AnchorKind::Line | AnchorKind::Range)
                && c.path.as_deref() == Some(thread.path.as_str())
                && c.start_line == Some(line)
                && c.side == thread.side
                && labels.written(&c.label, c.blocking, &c.body).trim() == first.body.trim()
        })
        .map(|c| c.id)
}

/// The thread on the host that holds the published copy of the local comment `id`, once a
/// sync has read it. A reply to the comment on the host goes to this thread: its card is not
/// shown while it holds nothing but the copy ([`shown_threads`]), so the comment's own card is
/// where the reviewer finds it.
pub fn thread_of_published<'a>(
    threads: &'a [PrReviewThread],
    local: &[ReviewComment],
    labels: &LabelSet,
    id: i64,
) -> Option<&'a PrReviewThread> {
    threads
        .iter()
        .find(|thread| published_copy(thread, local, labels) == Some(id))
}

/// Where "published to GitHub" on a comment's card leads: the published copy itself once a
/// sync has read its `thread`, else the review it went out in. Only a web address; a comment
/// published through an MCP server stored only the review's number and has no link.
pub fn published_link(comment: &ReviewComment, thread: Option<&PrReviewThread>) -> Option<String> {
    let web = |url: &&str| crate::references::is_http_url(url);
    thread
        .and_then(|t| t.comments.first())
        .and_then(|c| c.url.as_deref())
        .filter(web)
        .or_else(|| comment.github_comment_id.as_deref().filter(web))
        .map(str::to_string)
}

/// What replying to a published comment says before a sync has read its thread on the host.
pub const PUBLISHED_NOT_SYNCED_MESSAGE: &str =
    "Its thread on GitHub has not been read yet: sync (S) to reply to it there.";

/// What replying to a published comment says once a sync has read the review it went out in
/// and found it in that review's summary.
pub const PUBLISHED_IN_SUMMARY_MESSAGE: &str = "It is in the summary of the review on GitHub, \
    which has no thread to reply to. Reply to it there.";

/// Whether the published `comment` is one of the notes in the summary of its review, as the
/// last sync read it: about a file or the branch, or about a line the pull request does not
/// have. It has no thread there, however often it is synced.
pub fn is_in_summary(comment: &ReviewComment, reviews: &[PrReviewSummary]) -> bool {
    let review = comment
        .github_comment_id
        .as_deref()
        .and_then(published_review_id);
    let number = |review: &PrReviewSummary| {
        let url = review.url.as_deref().and_then(published_review_id);
        url.or_else(|| review.id.parse().ok())
    };
    let body = comment.body.trim();
    review.is_some()
        && !body.is_empty()
        && reviews
            .iter()
            .any(|r| number(r) == review && r.body.contains(body))
}

/// Why the published `comment`, which has no thread on GitHub that is known here, cannot be
/// replied to.
pub fn no_thread_message(comment: &ReviewComment, reviews: &[PrReviewSummary]) -> &'static str {
    if is_in_summary(comment, reviews) {
        PUBLISHED_IN_SUMMARY_MESSAGE
    } else {
        PUBLISHED_NOT_SYNCED_MESSAGE
    }
}

/// The number of the review a published comment went out in, from what was stored when it
/// was published: the review's page (`…/pull/7#pullrequestreview-123`) or `review #123`.
pub fn published_review_id(stored: &str) -> Option<u64> {
    let digits = stored
        .rsplit_once("pullrequestreview-")
        .or_else(|| stored.rsplit_once("review #"))?
        .1;
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().ok()
}

/// Which comments the Comments tab lists: all of them, the reviewer's own, or GitHub's.
/// `H` cycles it in both frontends; it lasts as long as the app runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommentFilter {
    #[default]
    All,
    Mine,
    GitHub,
}

impl CommentFilter {
    /// The filter `H` goes to next.
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Mine,
            Self::Mine => Self::GitHub,
            Self::GitHub => Self::All,
        }
    }

    /// The filter's name on its chip and in the status line.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Mine => "Mine",
            Self::GitHub => "GitHub",
        }
    }

    /// The filter that applies while the review has `github_threads` threads from GitHub to
    /// list. Without any there is nothing to pick between and no chip to pick with, so the
    /// tab lists everything, whatever was picked before.
    pub fn effective(self, github_threads: usize) -> Self {
        if github_threads == 0 { Self::All } else { self }
    }

    pub const ALL: [Self; 3] = [Self::All, Self::Mine, Self::GitHub];

    /// What the tab says when the filter leaves nothing to list but there are comments.
    pub fn empty_sentence(self) -> &'static str {
        match self {
            Self::All => "No review comments yet. Press c on a changed file to add one.",
            Self::Mine => "None of the comments are yours. Press H to show all of them.",
            Self::GitHub => "No comments from GitHub. Press H to show all of them.",
        }
    }
}

/// What the cursor of the Comments tab is on: a comment of the reviewer's, by its id, or a
/// thread from GitHub, by the host's id. Neither moves when the list is loaded again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CommentKey {
    Local(i64),
    GitHub(String),
}

/// One entry of the Comments tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentItem<'a> {
    /// A comment of the reviewer's: its index in the list of local comments.
    Local(usize),
    /// A thread from GitHub.
    GitHub(ShownThread<'a>),
}

impl CommentItem<'_> {
    /// The key the cursor keeps for this entry.
    pub fn key(&self, local: &[ReviewComment]) -> Option<CommentKey> {
        match self {
            Self::Local(index) => local.get(*index).map(|c| CommentKey::Local(c.id)),
            Self::GitHub(shown) => Some(CommentKey::GitHub(shown.thread.id.clone())),
        }
    }
}

/// The Comments tab's list, worked out once for a frame: its entries, how many threads from
/// GitHub the review has to list, and the filter that applies ([`CommentFilter::effective`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentList<'a> {
    pub items: Vec<CommentItem<'a>>,
    pub github_threads: usize,
    pub filter: CommentFilter,
}

/// The entries of the Comments tab under the `picked` filter: the reviewer's comments in their
/// order, then GitHub's threads by file and line. A thread that is only the copy of a
/// published comment is the local comment's entry ([`shown_threads`]). Without threads to
/// list, `picked` does not apply and every comment is listed.
pub fn comment_list<'a>(
    local: &[ReviewComment],
    threads: &'a [PrReviewThread],
    labels: &LabelSet,
    picked: CommentFilter,
) -> CommentList<'a> {
    let mut shown = shown_threads(threads, local, labels);
    let github_threads = shown.len();
    let filter = picked.effective(github_threads);
    let mut items: Vec<CommentItem<'a>> = Vec::new();
    if filter != CommentFilter::GitHub {
        items.extend((0..local.len()).map(CommentItem::Local));
    }
    if filter != CommentFilter::Mine {
        shown.sort_by(|a, b| {
            let line = |t: &PrReviewThread| t.line.or(t.original_line).unwrap_or(0);
            (a.thread.path.as_str(), line(a.thread)).cmp(&(b.thread.path.as_str(), line(b.thread)))
        });
        items.extend(shown.into_iter().map(CommentItem::GitHub));
    }
    CommentList {
        items,
        github_threads,
        filter,
    }
}

/// The entries of [`comment_list`].
pub fn comment_items<'a>(
    local: &[ReviewComment],
    threads: &'a [PrReviewThread],
    labels: &LabelSet,
    filter: CommentFilter,
) -> Vec<CommentItem<'a>> {
    comment_list(local, threads, labels, filter).items
}

/// How many comments the review has, as the side panel's tab says it: `3` or `3 + 5 GitHub`.
/// `None` when there are none of either.
pub fn count_label(local: usize, github: usize) -> Option<String> {
    match (local, github) {
        (0, 0) => None,
        (n, 0) => Some(n.to_string()),
        (0, g) => Some(format!("{g} GitHub")),
        (n, g) => Some(format!("{n} + {g} GitHub")),
    }
}

/// Whether a thread's card starts folded: once it is resolved or outdated, like a resolved
/// local comment.
pub fn folded_by_default(thread: &PrReviewThread) -> bool {
    thread.is_resolved || thread.is_outdated
}

/// The folds the reviewer made by hand of the cards of a review's threads, one per frontend.
/// Kept in memory only, and forgotten when the app shows another review.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadFolds {
    by_hand: HashMap<String, bool>,
}

impl ThreadFolds {
    /// Whether the card of `thread` is folded: as the reviewer left it, else as its state has
    /// it.
    pub fn is_folded(&self, thread: &PrReviewThread) -> bool {
        self.by_hand
            .get(&thread.id)
            .copied()
            .unwrap_or_else(|| folded_by_default(thread))
    }

    /// Folds an open card or opens a folded one.
    pub fn toggle(&mut self, thread: &PrReviewThread) {
        let folded = !self.is_folded(thread);
        if folded == folded_by_default(thread) {
            self.by_hand.remove(&thread.id);
        } else {
            self.by_hand.insert(thread.id.clone(), folded);
        }
    }

    /// Forgets every fold, for another review.
    pub fn clear(&mut self) {
        self.by_hand.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{DiffOptions, compute_file_diff};
    use crate::providers::PrThreadComment;

    const OLD: &str = "fn read(c: &str) {\n    c.parse().unwrap()\n}\n\nfn other() {}\n";
    const NEW: &str = "fn read(c: &str) {\n    c.parse().ok()\n}\n\nfn other() {}\n";

    fn diff() -> FileDiff {
        compute_file_diff("src/a.rs", None, OLD, NEW, &DiffOptions::default())
    }

    fn thread(line: Option<u32>) -> PrReviewThread {
        PrReviewThread {
            id: "t".into(),
            path: "src/a.rs".into(),
            line,
            side: DiffSide::New,
            comments: vec![PrThreadComment {
                id: "c".into(),
                author: "reviewer".into(),
                body: "Why?".into(),
                ..PrThreadComment::default()
            }],
            ..PrReviewThread::default()
        }
    }

    #[test]
    fn a_comment_in_the_summary_of_its_review_is_said_to_be_there() {
        let mut comment = published_local();
        comment.body = "About the whole file.".into();
        comment.github_comment_id =
            Some("https://github.com/acme/platform/pull/7#pullrequestreview-55".into());
        let review = |id: &str, url: Option<&str>, body: &str| PrReviewSummary {
            id: id.into(),
            author: "me".into(),
            state: crate::providers::ReviewState::Commented,
            body: body.into(),
            submitted_at: chrono::Utc::now(),
            url: url.map(str::to_string),
        };
        let notes = "### Review Notes\n- `a.rs`: nit: About the whole file.";
        let page = "https://github.com/acme/platform/pull/7#pullrequestreview-55";
        for reviews in [
            vec![review("PRR_x", Some(page), notes)],
            vec![review("55", None, notes)],
        ] {
            assert_eq!(
                no_thread_message(&comment, &reviews),
                PUBLISHED_IN_SUMMARY_MESSAGE
            );
        }
        for reviews in [
            vec![],
            vec![review("56", None, notes)],
            vec![review("55", None, "In short")],
        ] {
            assert_eq!(
                no_thread_message(&comment, &reviews),
                PUBLISHED_NOT_SYNCED_MESSAGE
            );
        }
    }

    #[test]
    fn a_current_thread_goes_under_its_line() {
        assert_eq!(
            place_in_diff(&thread(Some(2)), &diff()),
            ThreadPlace::Line {
                side: DiffSide::New,
                line: 2
            }
        );
        assert_eq!(place_in_diff(&thread(None), &diff()), ThreadPlace::File);
    }

    #[test]
    fn a_line_the_diff_does_not_show_is_not_guessed() {
        assert_eq!(
            place_in_diff(&thread(Some(400)), &diff()),
            ThreadPlace::Unplaced(Unplaced::LineNotInDiff)
        );
    }

    #[test]
    fn a_line_that_reads_otherwise_than_on_the_pull_request_is_not_used() {
        let mut t = thread(Some(2));
        t.diff_hunk = Some("@@ -1,2 +1,2 @@\n fn read(c: &str) {\n+    c.parse().ok()".into());
        assert!(matches!(
            place_in_diff(&t, &diff()),
            ThreadPlace::Line { .. }
        ));
        t.diff_hunk = Some("@@ -1,2 +1,2 @@\n fn read(c: &str) {\n+    c.trim()".into());
        assert_eq!(
            place_in_diff(&t, &diff()),
            ThreadPlace::Unplaced(Unplaced::LineChanged)
        );
    }

    #[test]
    fn an_outdated_thread_is_placed_only_where_its_line_reads_as_it_did() {
        let mut t = thread(None);
        t.is_outdated = true;
        t.original_line = Some(2);
        // No text to check against: never placed.
        assert_eq!(
            place_in_diff(&t, &diff()),
            ThreadPlace::Unplaced(Unplaced::Outdated)
        );
        // Written on the old line 2; the diff's new line 2 reads otherwise.
        t.diff_hunk = Some("@@ -1,2 +1,2 @@\n fn read(c: &str) {\n+    c.parse().unwrap()".into());
        assert_eq!(
            place_in_diff(&t, &diff()),
            ThreadPlace::Unplaced(Unplaced::Outdated)
        );
        // Line 1 still reads as it did.
        t.original_line = Some(1);
        t.diff_hunk = Some("@@ -1,1 +1,1 @@\n+fn read(c: &str) {".into());
        assert_eq!(
            place_in_diff(&t, &diff()),
            ThreadPlace::Line {
                side: DiffSide::New,
                line: 1
            }
        );
        // On the old side, the old text.
        t.side = DiffSide::Old;
        t.original_line = Some(2);
        t.diff_hunk = Some("@@ -1,2 +1,2 @@\n fn read(c: &str) {\n-    c.parse().unwrap()".into());
        assert_eq!(
            place_in_diff(&t, &diff()),
            ThreadPlace::Line {
                side: DiffSide::Old,
                line: 2
            }
        );
    }

    #[test]
    fn a_line_that_could_be_anywhere_is_not_enough_to_place_an_outdated_thread() {
        let old = "fn a() {\n    one();\n}\n\nfn b() {\n    two();\n}\n";
        let new = "fn a() {\n    one();\n}\n\nfn b() {\n    three();\n}\n";
        let diff = compute_file_diff("src/a.rs", None, old, new, &DiffOptions::default());
        let mut t = thread(None);
        t.is_outdated = true;
        // Written on a `}` (new line 7) whose lines above read otherwise now.
        t.original_line = Some(7);
        t.diff_hunk = Some("@@ -5,3 +5,3 @@\n fn b() {\n+    four();\n }".into());
        assert_eq!(
            place_in_diff(&t, &diff),
            ThreadPlace::Unplaced(Unplaced::Outdated)
        );
        // Only the `}` to go by: nothing says it is this one.
        t.diff_hunk = Some("@@ -7 +7 @@\n }".into());
        assert_eq!(
            place_in_diff(&t, &diff),
            ThreadPlace::Unplaced(Unplaced::Outdated)
        );
        // One line that says something and matches, at the top of the host's hunk: still
        // not enough, the line could be anywhere.
        t.original_line = Some(6);
        t.diff_hunk = Some("@@ -6 +6 @@\n+    three();".into());
        assert_eq!(
            place_in_diff(&t, &diff),
            ThreadPlace::Unplaced(Unplaced::Outdated)
        );
        // Three of the four lines before it: not enough either.
        t.original_line = Some(7);
        t.diff_hunk = Some("@@ -5,3 +5,3 @@\n fn b() {\n+    three();\n }".into());
        assert_eq!(
            place_in_diff(&t, &diff),
            ThreadPlace::Unplaced(Unplaced::Outdated)
        );
        // The `}` under the four lines it was written under.
        t.diff_hunk = Some("@@ -4,4 +4,4 @@\n \n fn b() {\n+    three();\n }".into());
        assert_eq!(
            place_in_diff(&t, &diff),
            ThreadPlace::Line {
                side: DiffSide::New,
                line: 7
            }
        );
    }

    #[test]
    fn the_threads_of_a_file_are_placed_in_its_diff() {
        let labels = LabelSet::default();
        let mut other = thread(Some(2));
        other.path = "src/b.rs".into();
        let mut outdated = thread(None);
        outdated.is_outdated = true;
        let threads = vec![thread(Some(2)), other, outdated, published_thread()];
        let placed = placed_in_file(&threads, &[published_local()], &labels, "src/a.rs", &diff());
        let got: Vec<(usize, ThreadPlace)> = placed.iter().map(|p| (p.index, p.place)).collect();
        assert_eq!(
            got,
            [
                (
                    0,
                    ThreadPlace::Line {
                        side: DiffSide::New,
                        line: 2
                    }
                ),
                (2, ThreadPlace::Unplaced(Unplaced::Outdated)),
            ]
        );
    }

    #[test]
    fn a_folded_thread_says_how_many_comments_it_folds_away() {
        let mut t = thread(Some(2));
        t.comments = vec![
            PrThreadComment {
                body: "Is this still needed?\nIt was added for the old reader.".into(),
                ..Default::default()
            },
            PrThreadComment {
                body: "Yes.".into(),
                ..Default::default()
            },
        ];
        let shown = ShownThread {
            thread: &t,
            copy_of: None,
        };
        assert_eq!(shown.folded_line(), "2 comments — Is this still needed?");
        let replies = ShownThread {
            thread: &t,
            copy_of: Some(1),
        };
        assert_eq!(replies.folded_line(), "1 comment — Yes.");
    }

    #[test]
    fn labels_say_where_a_thread_is() {
        let mut t = thread(Some(12));
        assert_eq!(location_label(&t), "src/a.rs:12");
        t.side = DiffSide::Old;
        assert_eq!(location_label(&t), "src/a.rs:12 (old)");
        t.side = DiffSide::New;
        t.line = None;
        assert_eq!(location_label(&t), "src/a.rs · file comment");
        t.is_outdated = true;
        t.original_line = Some(7);
        assert_eq!(location_label(&t), "src/a.rs:7 (outdated)");
        t.original_line = None;
        assert_eq!(location_label(&t), "src/a.rs · outdated");
    }

    #[test]
    fn a_narrow_label_shortens_the_path_from_the_left_and_keeps_the_line() {
        let mut t = thread(Some(1234));
        t.path = "crates/glintdiff-core/src/review_threads.rs".into();
        t.side = DiffSide::Old;
        let full = location_label(&t);
        assert_eq!(location_label_within(&t, 200), full);
        let narrow = location_label_within(&t, 30);
        assert!(narrow.chars().count() <= 30, "{narrow}");
        assert!(narrow.starts_with('…'), "{narrow}");
        assert!(narrow.ends_with("review_threads.rs:1234 (old)"), "{narrow}");
        // Narrower than the file name and its place: the file name stays whole.
        let tiny = location_label_within(&t, 5);
        assert!(tiny.ends_with("review_threads.rs:1234 (old)"), "{tiny}");
        t.line = None;
        assert!(location_label_within(&t, 25).ends_with(" · file comment"));
    }

    #[test]
    fn the_review_a_comment_was_published_in_is_read_back() {
        assert_eq!(
            published_review_id("https://github.com/acme/platform/pull/7#pullrequestreview-123"),
            Some(123)
        );
        assert_eq!(published_review_id("review #45"), Some(45));
        assert_eq!(published_review_id("published review on PR #7"), None);
        assert_eq!(
            published_review_id("https://github.com/acme/platform/pull/7"),
            None
        );
    }

    fn published_local() -> ReviewComment {
        let mut c = crate::store::sample_file_comments("src/a.rs").remove(0);
        c.id = 9;
        c.anchor_kind = AnchorKind::Line;
        c.side = DiffSide::New;
        c.start_line = Some(2);
        c.end_line = Some(2);
        c.label = "nit".into();
        c.blocking = false;
        c.body = "Rename this.".into();
        c.github_comment_id =
            Some("https://github.com/acme/platform/pull/7#pullrequestreview-77".into());
        c
    }

    fn published_thread() -> PrReviewThread {
        let mut t = thread(Some(2));
        t.original_line = Some(2);
        t.comments[0].review_id = Some(77);
        t.comments[0].body = "nit: Rename this.".into();
        t
    }

    #[test]
    fn a_published_comment_is_not_shown_twice() {
        let labels = LabelSet::default();
        let local = vec![published_local()];
        let threads = vec![published_thread(), thread(Some(1))];
        assert_eq!(published_copy(&threads[0], &local, &labels), Some(9));
        let shown = shown_threads(&threads, &local, &labels);
        assert_eq!(shown.len(), 1, "only the other thread is shown");
        assert_eq!(shown[0].thread.id, threads[1].id);
        assert_eq!(shown[0].copy_of, None);
    }

    #[test]
    fn a_published_comment_links_to_its_copy_once_read_and_to_its_review_before() {
        let local = published_local();
        assert_eq!(
            published_link(&local, None).as_deref(),
            Some("https://github.com/acme/platform/pull/7#pullrequestreview-77")
        );
        let mut thread = published_thread();
        thread.comments[0].url =
            Some("https://github.com/acme/platform/pull/7#discussion_r5".into());
        assert_eq!(
            published_link(&local, Some(&thread)).as_deref(),
            Some("https://github.com/acme/platform/pull/7#discussion_r5")
        );
        let mut by_mcp = local.clone();
        by_mcp.github_comment_id = Some("review #77".into());
        assert_eq!(published_link(&by_mcp, None), None);
        // A copy whose address is not a web address leads to the review instead, and to
        // nothing when that has none either.
        let mut odd = thread.clone();
        odd.comments[0].url = Some("file:///etc/passwd".into());
        assert_eq!(
            published_link(&local, Some(&odd)).as_deref(),
            Some("https://github.com/acme/platform/pull/7#pullrequestreview-77")
        );
        assert_eq!(published_link(&by_mcp, Some(&odd)), None);
    }

    #[test]
    fn a_published_comment_is_replied_to_in_the_thread_that_holds_its_copy() {
        let labels = LabelSet::default();
        let local = vec![published_local()];
        let threads = vec![thread(Some(1)), published_thread()];
        assert_eq!(
            thread_of_published(&threads, &local, &labels, 9).map(|t| t.id.as_str()),
            Some(threads[1].id.as_str())
        );
        // Not before a sync read it, and not for a comment it is no copy of.
        assert!(thread_of_published(&threads[..1], &local, &labels, 9).is_none());
        assert!(thread_of_published(&threads, &local, &labels, 10).is_none());
        // A copy edited on GitHub is a thread of its own, shown with its card.
        let mut edited = published_thread();
        edited.comments[0].body = "nit: Rename this, please.".into();
        assert!(thread_of_published(&[edited], &local, &labels, 9).is_none());
    }

    #[test]
    fn replies_to_a_published_comment_are_shown_without_it() {
        let labels = LabelSet::default();
        let local = vec![published_local()];
        let mut t = published_thread();
        t.comments.push(PrThreadComment {
            id: "r".into(),
            author: "author".into(),
            body: "Done.".into(),
            ..PrThreadComment::default()
        });
        let threads = vec![t];
        let shown = shown_threads(&threads, &local, &labels);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].copy_of, Some(9));
        assert_eq!(shown[0].comments().len(), 1);
        assert_eq!(shown[0].comments()[0].body, "Done.");
    }

    #[test]
    fn a_comment_from_another_review_or_edited_on_the_host_is_not_a_copy() {
        let labels = LabelSet::default();
        let local = vec![published_local()];
        let mut other_review = published_thread();
        other_review.comments[0].review_id = Some(78);
        assert_eq!(published_copy(&other_review, &local, &labels), None);
        let mut edited = published_thread();
        edited.comments[0].body = "nit: Rename this, please.".into();
        assert_eq!(published_copy(&edited, &local, &labels), None);
        let mut moved = published_thread();
        moved.original_line = Some(3);
        assert_eq!(published_copy(&moved, &local, &labels), None);
        let mut unpublished = published_local();
        unpublished.github_comment_id = None;
        assert_eq!(
            published_copy(&published_thread(), &[unpublished], &labels),
            None
        );
    }

    #[test]
    fn the_comments_tab_lists_own_comments_then_github_threads_by_place() {
        let labels = LabelSet::default();
        let local = vec![published_local()];
        let mut later = thread(Some(9));
        later.id = "later".into();
        let mut earlier = thread(Some(1));
        earlier.id = "earlier".into();
        let threads = vec![published_thread(), later, earlier];
        let keys = |filter| -> Vec<CommentKey> {
            comment_items(&local, &threads, &labels, filter)
                .iter()
                .filter_map(|item| item.key(&local))
                .collect()
        };
        assert_eq!(
            keys(CommentFilter::All),
            [
                CommentKey::Local(9),
                CommentKey::GitHub("earlier".into()),
                CommentKey::GitHub("later".into()),
            ]
        );
        assert_eq!(keys(CommentFilter::Mine), [CommentKey::Local(9)]);
        assert_eq!(keys(CommentFilter::GitHub).len(), 2);
        assert_eq!(CommentFilter::All.next(), CommentFilter::Mine);
        assert_eq!(CommentFilter::GitHub.next(), CommentFilter::All);
        assert_eq!(count_label(0, 0), None);
        assert_eq!(count_label(3, 0).as_deref(), Some("3"));
        assert_eq!(count_label(3, 5).as_deref(), Some("3 + 5 GitHub"));
        assert_eq!(count_label(0, 5).as_deref(), Some("5 GitHub"));
    }

    #[test]
    fn without_github_threads_a_filter_picked_before_lists_everything() {
        let labels = LabelSet::default();
        let local = vec![published_local()];
        // Only the copy of the published comment: nothing from GitHub to list.
        let threads = vec![published_thread()];
        for picked in CommentFilter::ALL {
            let list = comment_list(&local, &threads, &labels, picked);
            assert_eq!(list.github_threads, 0);
            assert_eq!(list.filter, CommentFilter::All);
            assert_eq!(list.items, [CommentItem::Local(0)]);
        }
        let other = [thread(Some(2))];
        let list = comment_list(&local, &other, &labels, CommentFilter::GitHub);
        assert_eq!(list.github_threads, 1);
        assert_eq!(list.filter, CommentFilter::GitHub);
        assert_eq!(list.items.len(), 1);
    }

    #[test]
    fn resolved_and_outdated_cards_start_folded_and_a_fold_by_hand_holds() {
        let open = thread(Some(2));
        let mut resolved = thread(Some(2));
        resolved.id = "resolved".into();
        resolved.is_resolved = true;
        let mut outdated = thread(None);
        outdated.id = "outdated".into();
        outdated.is_outdated = true;
        let mut folds = ThreadFolds::default();
        assert!(!folds.is_folded(&open));
        assert!(folds.is_folded(&resolved));
        assert!(folds.is_folded(&outdated));
        folds.toggle(&resolved);
        assert!(!folds.is_folded(&resolved));
        folds.toggle(&open);
        assert!(folds.is_folded(&open));
        folds.toggle(&open);
        assert_eq!(
            folds.by_hand.len(),
            1,
            "a fold back to the default is not kept"
        );
        folds.clear();
        assert!(folds.is_folded(&resolved));
    }
}
