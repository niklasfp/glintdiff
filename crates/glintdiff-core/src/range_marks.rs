//! What a mark means in a review of a range, whole or in part: the one place that decides
//! whether a file counts as reviewed, whether what is shown of it does, and what marking it or
//! taking a mark back stores. Pure rules: nothing here reads the repository or the database.
//!
//! A version of a file is its blob (or commit, for a submodule) and its mode, and there is none
//! where there is no file. A file's record says: its whole change, from the base's version
//! under the name it had there to this one, was reviewed. There is one per file, and nothing
//! older is kept but [`SideMark::kept`].
//!
//! - **All changes.** The file is reviewed when the record is of the version there is now.
//!   Where the base has another version of the file by now, the one there is has to be exactly
//!   what a clean merge makes of the reviewed one and the base's ([`CleanMerge`]), as it is
//!   after an ordinary merge or rebase. Whatever else it is, the file is reviewed again.
//! - **A part** shows a file from the version it had at the part's start to the one it has now.
//!   A mark there is one of the file when the file was reviewed at the start and the base has
//!   the same version of it since. Otherwise it is one of exactly what was shown
//!   ([`SideMark::half`]), which is there to be seen and never adds up to anything.
//! - **Taking a mark back** in a part keeps that the file was reviewed at the start, so that
//!   the mark can be made again. In all changes nothing is kept.
//!
//! A renamed file had its old name in the base or at the start of the part. A mark taken back
//! under that name later than the file was marked under its new one counts for both.
//!
//! The record is the row `file_reviews` has had all along, so another version of GlintDiff on
//! the same database reads and writes it. What it cannot say is beside it ([`SideMark`]) and
//! counts only while the row is the one it was written with. A record without that is compared
//! by the hash of its change, as the version that wrote it does, and by the blob it names: it
//! counts only where the file has that content.

use std::cell::RefCell;
use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::git::{BeforePart, FileChangeStat};
use crate::review_scope::MarkOutcome;
use crate::store::{DerivedStatus, FileReviewRecord, ReviewStatus, derive_file_status};

/// One version of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// The id of its blob, or the commit of a submodule.
    pub id: String,
    /// Its mode in the tree: a file, an executable, a link or a submodule.
    pub mode: u16,
}

/// The versions of a file on the two sides of a change; `None` where there is no file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sides {
    pub old: Option<Version>,
    pub new: Option<Version>,
    /// The name of the old side.
    pub old_name: Option<String>,
}

impl Sides {
    pub fn of(row: &FileChangeStat) -> Self {
        let pointer = row.submodule.as_ref();
        let version = |blob: &Option<String>, commit: Option<&String>, mode: u16| {
            let id = blob.as_ref().or(commit)?.clone();
            Some(Version { id, mode })
        };
        let old = version(
            &row.old_oid,
            pointer.and_then(|p| p.old_commit.as_ref()),
            row.old_mode,
        );
        Self {
            old_name: old
                .is_some()
                .then(|| row.old_path.as_ref().unwrap_or(&row.path).clone()),
            old,
            new: version(
                &row.new_oid,
                pointer.and_then(|p| p.new_commit.as_ref()),
                row.new_mode,
            ),
        }
    }

    /// Whether both start from the same version under the same name.
    fn same_old(&self, other: &Self) -> bool {
        self.old == other.old && self.old_name == other.old_name
    }

    fn new_id(&self) -> Option<&str> {
        self.new.as_ref().map(|version| version.id.as_str())
    }

    /// The key of a hunk marked where exactly this change is shown. `hash` has no line
    /// numbers, so the same edit at another place of the file has the same one.
    pub(crate) fn hunk_key(&self, hash: &str) -> String {
        let id = |side: &Option<Version>| side.as_ref().map_or("", |v| v.id.as_str()).to_string();
        format!("{}..{}:{hash}", id(&self.old), id(&self.new))
    }
}

/// The question whether `now` is what a clean three-way merge makes of `reviewed` and
/// `base_now`, which both come from `base`. All are blob ids.
///
/// The blobs are read where a row is made ready ([`merges_to_check`]); a row carries the ones
/// that hold ([`FileChangeStat::clean_merges`]), and the rules take any other for a no.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CleanMerge {
    pub base: String,
    pub reviewed: String,
    pub base_now: String,
    pub now: String,
}

impl CleanMerge {
    /// The merge that has to hold for the change `now` to be the one of `reviewed` on another
    /// version of the base. `None` when there is none to ask about: the file has another name
    /// in the base, is missing on a side, is no regular file, or its modes do not merge.
    fn between(reviewed: &Sides, now: &Sides) -> Option<Self> {
        let regular = |side: &Option<Version>| {
            side.clone()
                .filter(|version| matches!(version.mode, REGULAR | EXECUTABLE))
        };
        let (base, new) = (regular(&reviewed.old)?, regular(&reviewed.new)?);
        let (base_now, now_new) = (regular(&now.old)?, regular(&now.new)?);
        // There are two modes, so when the two sides differ one of them has the base's.
        let mode = if new.mode == base.mode {
            base_now.mode
        } else {
            new.mode
        };
        (reviewed.old_name == now.old_name && mode == now_new.mode).then_some(Self {
            base: base.id,
            reviewed: new.id,
            base_now: base_now.id,
            now: now_new.id,
        })
    }
}

/// Merges whose answer is kept, of a few hundred bytes each.
const MAX_KNOWN_MERGES: usize = 20_000;

/// The merges asked about so far. Four blobs say all there is to a merge, so a list that is read
/// again reads none of them again.
#[derive(Debug, Default)]
pub struct KnownMerges(RefCell<HashMap<CleanMerge, bool>>);

impl KnownMerges {
    /// Whether `merge` holds, by `work_out` the first time.
    pub fn holds(&self, merge: &CleanMerge, work_out: impl FnOnce() -> bool) -> bool {
        if let Some(&known) = self.0.borrow().get(merge) {
            return known;
        }
        let holds = work_out();
        let mut known = self.0.borrow_mut();
        if known.len() >= MAX_KNOWN_MERGES {
            known.clear();
        }
        known.insert(merge.clone(), holds);
        holds
    }
}

/// The modes of regular files in a tree.
const REGULAR: u16 = 0o100644;
const EXECUTABLE: u16 = 0o100755;

/// A `file_reviews` row as it was when a [`SideMark`] was written beside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrittenWith {
    at: DateTime<Utc>,
    status: ReviewStatus,
    hash: String,
    blob: Option<String>,
}

impl WrittenWith {
    pub fn of(record: &FileReviewRecord) -> Self {
        Self {
            at: record.reviewed_at,
            status: record.status,
            hash: record.net_diff_hash.clone(),
            blob: record.last_reviewed_blob_oid.clone(),
        }
    }
}

/// What a review of a range knows of a file beside its record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideMark {
    /// The record this belongs to; `None` when the file had none.
    pub written_with: Option<WrittenWith>,
    /// The versions the record is of; `None` when another version of GlintDiff wrote it.
    pub record: Option<Sides>,
    /// What was marked in a part without completing the file.
    pub half: Option<Sides>,
    /// An earlier change of the file that was reviewed and not taken back in all changes. It
    /// counts for a part that starts from it.
    pub kept: Option<Sides>,
}

impl SideMark {
    pub fn is_empty(&self) -> bool {
        self.record.is_none() && self.half.is_none() && self.kept.is_none()
    }

    /// Whether the file's record is still the one this was written with.
    pub fn belongs_to(&self, record: Option<&FileReviewRecord>) -> bool {
        self.written_with == record.map(WrittenWith::of)
    }
}

/// What is stored of one file: under its name, and under the ones it had before.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileMarks<'a> {
    pub record: Option<&'a FileReviewRecord>,
    pub side: Option<&'a SideMark>,
    /// Under the name it had at the start of the part shown, when that was another.
    pub old_record: Option<&'a FileReviewRecord>,
    pub old_side: Option<&'a SideMark>,
    /// Under the name it has in the base, when that is another.
    pub base_record: Option<&'a FileReviewRecord>,
}

impl<'a> FileMarks<'a> {
    /// The record under the file's name; `None` when a mark was taken back later under the
    /// name the file has in the base.
    fn own_record(&self) -> Option<&'a FileReviewRecord> {
        self.record
            .filter(|record| !taken_back_after(self.base_record, record))
    }
}

/// Whether `other`, a record of the same file under another name, says that it is not reviewed
/// and is later than `record`.
fn taken_back_after(other: Option<&FileReviewRecord>, record: &FileReviewRecord) -> bool {
    other.is_some_and(|other| {
        other.status != ReviewStatus::Reviewed && other.reviewed_at > record.reviewed_at
    })
}

/// A change of a file that was reviewed.
enum Claim<'a> {
    Known(&'a Sides),
    /// The record of another version of GlintDiff.
    Record(&'a FileReviewRecord),
}

impl<'a> Claim<'a> {
    fn of(record: &'a FileReviewRecord, side: Option<&'a SideMark>) -> Option<Self> {
        if record.status != ReviewStatus::Reviewed {
            return None;
        }
        Some(match side.and_then(|side| side.record.as_ref()) {
            Some(sides) => Self::Known(sides),
            None => Self::Record(record),
        })
    }

    /// Whether the change of `row` is the one reviewed. `merges`: those that hold.
    fn is_of(&self, row: &FileChangeStat, merges: &[CleanMerge]) -> bool {
        let sides = Sides::of(row);
        match self {
            Self::Known(reviewed) => is_still(reviewed, &sides, merges),
            // Content over the size cap is not in the hash.
            Self::Record(record) if row.truncated => names(record, &sides),
            // The hash has no line numbers and no names: the same edit at another place has the
            // same one, but not the same content.
            Self::Record(record) => {
                !row.stats_pending
                    && record.net_diff_hash == row.net_diff_hash
                    && record.last_reviewed_blob_oid == row.new_oid
            }
        }
    }

    /// [`Self::is_of`] for the change at the start of a part.
    fn is_at_start(&self, start: &FileChangeStat, merges: &[CleanMerge]) -> bool {
        let named = match self {
            Self::Known(_) => true,
            Self::Record(record) => names(record, &Sides::of(start)),
        };
        named && self.is_of(start, merges)
    }
}

/// Whether `now` is the change `reviewed` was, on whatever version of the base.
fn is_still(reviewed: &Sides, now: &Sides, merges: &[CleanMerge]) -> bool {
    if reviewed.same_old(now) {
        return reviewed.new == now.new;
    }
    CleanMerge::between(reviewed, now).is_some_and(|merge| merges.contains(&merge))
}

/// Whether the record names the blob on the new side of `sides`.
fn names(record: &FileReviewRecord, sides: &Sides) -> bool {
    let blob = record.last_reviewed_blob_oid.as_deref();
    blob.is_some() && blob == sides.new_id()
}

/// What a file counts as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The state of the file's whole change.
    pub status: DerivedStatus,
    /// What is shown is marked although the file is not reviewed.
    pub shown_reviewed: bool,
    /// Marking what is shown completes the file: everything else of it was reviewed.
    pub rest_reviewed: bool,
}

/// What to store for a mark, and what it came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkPlan {
    /// The status to write into the file's record; `None` leaves the record as it is.
    pub record: Option<ReviewStatus>,
    /// Without [`SideMark::written_with`], which is only known once the record is written.
    pub side: SideMark,
    pub outcome: MarkOutcome,
}

/// The rows whose hashes [`standing`] and [`plan`] need: that of the file's whole change, and
/// that of its change at the start of the part. Only the records of another version of
/// GlintDiff are compared by them.
pub fn needed_hashes(row: &FileChangeStat, in_part: bool, marks: &FileMarks<'_>) -> (bool, bool) {
    let by_hash = |claim: Claim<'_>| matches!(claim, Claim::Record(_));
    let own = marks.record.and_then(|r| Claim::of(r, marks.side));
    let whole = own.is_some_and(by_hash) && whole_of(row, in_part).is_some();
    let start =
        matches!(row.before_part, BeforePart::Changed(_)) && claims_at_start(marks).any(by_hash);
    (whole, start)
}

/// The merges [`standing`] and [`plan`] ask about for `row`: none unless the base has another
/// version of the file than the reviewed one was compared with.
pub fn merges_to_check(
    row: &FileChangeStat,
    in_part: bool,
    marks: &FileMarks<'_>,
) -> Vec<CleanMerge> {
    let mut merges = Vec::new();
    let mut ask = |reviewed: &Sides, now: &Sides| {
        if !reviewed.same_old(now) {
            merges.extend(CleanMerge::between(reviewed, now));
        }
    };
    let Some(whole) = whole_of(row, in_part).map(Sides::of) else {
        return merges;
    };
    if let Some(Claim::Known(sides)) = marks.record.and_then(|r| Claim::of(r, marks.side)) {
        ask(sides, &whole);
    }
    if let BeforePart::Changed(start) = &row.before_part {
        let start = Sides::of(start);
        let mut claimed = false;
        for claim in claims_at_start(marks) {
            claimed = true;
            if let Claim::Known(sides) = claim {
                ask(sides, &start);
            }
        }
        if claimed {
            ask(&start, &whole);
        }
    }
    merges
}

/// The row of the file's whole change; `None` when all changes leave the file as it was.
fn whole_of(row: &FileChangeStat, in_part: bool) -> Option<&FileChangeStat> {
    if in_part {
        row.whole.as_deref()
    } else {
        Some(row)
    }
}

/// What can say that the file was reviewed at the start of the part: the later record of the
/// two names it had, and what was kept when that under its name was changed.
fn claims_at_start<'a>(marks: &FileMarks<'a>) -> impl Iterator<Item = Claim<'a>> {
    let record = marks.own_record();
    let later = match (record, marks.old_record) {
        (Some(new), Some(old)) if old.reviewed_at > new.reviewed_at => {
            Claim::of(old, marks.old_side)
        }
        (Some(new), _) => Claim::of(new, marks.side),
        (None, Some(old)) => Claim::of(old, marks.old_side),
        (None, None) => None,
    };
    let kept = marks.side.and_then(|side| side.kept.as_ref());
    let kept = kept.filter(|_| record.is_some_and(|r| !taken_back_after(marks.old_record, r)));
    kept.map(Claim::Known).into_iter().chain(later)
}

/// The file's change at the start of the part `row` is of, if that was reviewed.
fn reviewed_at_start(row: &FileChangeStat, marks: &FileMarks<'_>) -> Option<Sides> {
    let BeforePart::Changed(start) = &row.before_part else {
        return None;
    };
    claims_at_start(marks)
        .any(|claim| claim.is_at_start(start, &row.clean_merges))
        .then(|| Sides::of(start))
}

/// What the file of `row` counts as. `in_part`: only a part of the range is shown, and `row`
/// is of that part.
pub fn standing(row: &FileChangeStat, in_part: bool, marks: &FileMarks<'_>) -> Standing {
    let shown = Sides::of(row);
    let record = marks.own_record();
    let half = in_part && marks.side.and_then(|side| side.half.as_ref()) == Some(&shown);
    let Some(whole) = whole_of(row, in_part) else {
        // There is nothing of it but what is shown.
        let status = match record.map(|record| record.status) {
            _ if half => DerivedStatus::Reviewed,
            Some(ReviewStatus::Reviewed) => DerivedStatus::Stale,
            _ => derive_file_status(record, ""),
        };
        return Standing {
            status,
            shown_reviewed: false,
            rest_reviewed: true,
        };
    };
    let status = match record.and_then(|r| Claim::of(r, marks.side)) {
        Some(claim) if claim.is_of(whole, &row.clean_merges) => DerivedStatus::Reviewed,
        Some(_) => DerivedStatus::Stale,
        None => derive_file_status(record, ""),
    };
    Standing {
        status,
        shown_reviewed: half && status != DerivedStatus::Reviewed,
        rest_reviewed: !in_part || rest_reviewed(row, whole, marks),
    }
}

fn rest_reviewed(row: &FileChangeStat, whole: &FileChangeStat, marks: &FileMarks<'_>) -> bool {
    let (shown, all) = (Sides::of(row), Sides::of(whole));
    if shown == all {
        return true;
    }
    if row.before_part == BeforePart::Unknown {
        return false;
    }
    if shown.same_old(&all) {
        return true;
    }
    reviewed_at_start(row, marks).is_some_and(|at_start| {
        at_start.same_old(&all) || is_still(&at_start, &all, &row.clean_merges)
    })
}

/// What marking the change of `row` with `to` stores. The hashes of the row and of the rows it
/// carries are known, and so are its merges.
pub fn plan(
    row: &FileChangeStat,
    in_part: bool,
    marks: &FileMarks<'_>,
    to: ReviewStatus,
) -> MarkPlan {
    let now = standing(row, in_part, marks);
    let whole = whole_of(row, in_part);
    let kept = if in_part {
        reviewed_at_start(row, marks)
    } else if to == ReviewStatus::Reviewed {
        // What was reviewed before, for a part that starts from it.
        match marks.own_record().and_then(|r| Claim::of(r, marks.side)) {
            Some(Claim::Known(before)) if *before != Sides::of(row) => Some(before.clone()),
            Some(_) => marks.side.and_then(|side| side.kept.clone()),
            None => None,
        }
    } else {
        None
    };
    let record = |status: ReviewStatus, half: Option<Sides>| {
        let side = SideMark {
            written_with: None,
            record: Some(Sides::of(whole.unwrap_or(row))),
            half,
            kept: kept.clone(),
        };
        (Some(status), side)
    };
    let flagged = matches!(now.status, DerivedStatus::Flagged | DerivedStatus::Question);
    // Marks only what is shown, or takes that back, and leaves the file's record alone. A flag
    // is taken off: the reviewer has gone on from it.
    let only_shown = |half: Option<Sides>| {
        if flagged {
            return record(ReviewStatus::Unreviewed, half);
        }
        let side = marks.side.cloned().unwrap_or_default();
        (None, SideMark { half, ..side })
    };
    let ((record, side), outcome) = match to {
        ReviewStatus::Reviewed if whole.is_none() => {
            (only_shown(Some(Sides::of(row))), MarkOutcome::Complete)
        }
        ReviewStatus::Unreviewed if whole.is_none() => (only_shown(None), MarkOutcome::Complete),
        ReviewStatus::Reviewed if now.status == DerivedStatus::Reviewed || now.rest_reviewed => {
            (record(to, None), MarkOutcome::Complete)
        }
        ReviewStatus::Reviewed => (only_shown(Some(Sides::of(row))), MarkOutcome::ShownOnly),
        ReviewStatus::Unreviewed if now.shown_reviewed && !flagged => {
            (only_shown(None), MarkOutcome::ShownOnly)
        }
        _ => (record(to, None), MarkOutcome::Complete),
    };
    MarkPlan {
        record,
        side,
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DerivedStatus as S;

    /// A change between two versions; `-` is no file, and `x` at the end of one an executable.
    fn row(old: &str, new: &str) -> FileChangeStat {
        let side = |id: &str| (id != "-").then(|| id.trim_end_matches('x').to_string());
        let mode = |id: &str| match id {
            "-" => 0,
            id if id.ends_with('x') => EXECUTABLE,
            _ => REGULAR,
        };
        FileChangeStat {
            path: "f".into(),
            old_oid: side(old),
            new_oid: side(new),
            old_mode: mode(old),
            new_mode: mode(new),
            net_diff_hash: format!("{old}>{new}"),
            ..Default::default()
        }
    }

    fn record(status: ReviewStatus, of: &FileChangeStat, minute: u32) -> FileReviewRecord {
        FileReviewRecord {
            session_id: 1,
            path: of.path.clone(),
            status,
            net_diff_hash: of.net_diff_hash.clone(),
            last_reviewed_blob_oid: of.new_oid.clone(),
            has_snapshot: false,
            reviewed_at: DateTime::from_timestamp(i64::from(minute) * 60, 0).unwrap(),
        }
    }

    /// What was stored before, by which version of GlintDiff.
    #[derive(Clone, Copy, Debug)]
    enum Stored {
        Nothing,
        /// The record of a change, with its base's version beside it.
        Here(ReviewStatus, &'static str, &'static str),
        /// A record another version wrote.
        ByAnother(ReviewStatus, &'static str, &'static str),
        /// The record of a change that completed what was reviewed at the start of a part.
        MarkedInPart(&'static str, &'static str),
        /// Taken back in a part that starts from this change, which was reviewed.
        TakenBackInPart(&'static str, &'static str),
    }

    fn stored(what: Stored) -> (Option<FileReviewRecord>, Option<SideMark>) {
        let made = |status, of: &FileChangeStat, known: bool, kept| {
            let side = SideMark {
                written_with: None,
                record: known.then(|| Sides::of(of)),
                half: None,
                kept,
            };
            (Some(record(status, of, 1)), Some(side))
        };
        match what {
            Stored::Nothing => (None, None),
            Stored::Here(status, old, new) => made(status, &row(old, new), true, None),
            Stored::ByAnother(status, old, new) => {
                (made(status, &row(old, new), false, None).0, None)
            }
            Stored::MarkedInPart(old, new) => {
                let kept = Sides::of(&row(old, "earlier"));
                made(ReviewStatus::Reviewed, &row(old, new), true, Some(kept))
            }
            Stored::TakenBackInPart(old, new) => {
                let kept = Sides::of(&row(old, new));
                made(
                    ReviewStatus::Unreviewed,
                    &row(old, "later"),
                    true,
                    Some(kept),
                )
            }
        }
    }

    /// The versions in a case: the base's and the branch's at the start of the part, and the
    /// two there are now. A part shows `start` to `now`, all changes `base` to `now`.
    struct Versions(&'static str, &'static str, &'static str, &'static str);

    fn part_row(v: &Versions) -> FileChangeStat {
        let mut shown = row(v.1, v.3);
        shown.whole = (v.2 != v.3).then(|| Box::new(row(v.2, v.3)));
        shown.before_part = if v.0 == v.1 {
            BeforePart::Unchanged
        } else {
            BeforePart::Changed(Box::new(row(v.0, v.1)))
        };
        shown
    }

    #[test]
    fn a_mark_completes_a_file_only_when_the_rest_of_it_was_reviewed() {
        use ReviewStatus::{Flagged, Reviewed, Unreviewed};
        use Stored::*;
        // (case, versions, the merges asked about hold, stored, status now, whether a mark in
        // the part completes the file)
        let cases = [
            (
                "reviewed at the start",
                Versions("m", "a", "m", "b"),
                false,
                Here(Reviewed, "m", "a"),
                S::Stale,
                true,
            ),
            (
                "completed at the start in an earlier part",
                Versions("m", "a", "m", "b"),
                false,
                MarkedInPart("m", "a"),
                S::Stale,
                true,
            ),
            (
                "never reviewed",
                Versions("m", "a", "m", "b"),
                false,
                Nothing,
                S::Unreviewed,
                false,
            ),
            (
                "reviewed before the start",
                Versions("m", "a", "m", "b"),
                false,
                Here(Reviewed, "m", "z"),
                S::Stale,
                false,
            ),
            (
                "reviewed as it is",
                Versions("m", "a", "m", "b"),
                false,
                Here(Reviewed, "m", "b"),
                S::Reviewed,
                true,
            ),
            (
                "taken back in all changes",
                Versions("m", "a", "m", "b"),
                false,
                Here(Unreviewed, "m", "b"),
                S::Unreviewed,
                false,
            ),
            (
                "taken back in the part",
                Versions("m", "a", "m", "b"),
                false,
                TakenBackInPart("m", "a"),
                S::Unreviewed,
                true,
            ),
            (
                "taken back in another part",
                Versions("m", "a", "m", "b"),
                false,
                TakenBackInPart("m", "z"),
                S::Unreviewed,
                false,
            ),
            (
                "flagged",
                Versions("m", "a", "m", "b"),
                false,
                Here(Flagged, "m", "a"),
                S::Flagged,
                false,
            ),
            (
                "first changed in the part",
                Versions("m", "m", "m", "b"),
                false,
                Nothing,
                S::Unreviewed,
                true,
            ),
            (
                "the mode changed in the part",
                Versions("m", "a", "m", "ax"),
                false,
                Here(Reviewed, "m", "a"),
                S::Stale,
                true,
            ),
            (
                "the mode changed before, unread",
                Versions("m", "mx", "m", "bx"),
                false,
                Nothing,
                S::Unreviewed,
                false,
            ),
            (
                "the base changed the mode",
                Versions("m", "a", "mx", "bx"),
                true,
                Here(Reviewed, "m", "a"),
                S::Reviewed,
                true,
            ),
            (
                "the merge left the mode of the base out",
                Versions("m", "a", "mx", "b"),
                true,
                Here(Reviewed, "m", "a"),
                S::Stale,
                false,
            ),
            // The base moved.
            (
                "merged, the change is the same",
                Versions("m", "a", "n", "b"),
                true,
                Here(Reviewed, "m", "a"),
                S::Reviewed,
                true,
            ),
            (
                "merged, the change is another",
                Versions("m", "a", "n", "b"),
                false,
                Here(Reviewed, "m", "a"),
                S::Stale,
                false,
            ),
            (
                "merged, and taken back since",
                Versions("m", "a", "n", "b"),
                true,
                TakenBackInPart("m", "a"),
                S::Unreviewed,
                true,
            ),
            (
                "merged before the start",
                Versions("n", "a", "n", "b"),
                true,
                Here(Reviewed, "m", "z"),
                S::Reviewed,
                true,
            ),
            (
                "first changed in the part, and merged",
                Versions("m", "m", "n", "b"),
                false,
                Nothing,
                S::Unreviewed,
                false,
            ),
            (
                "the base took over the start",
                Versions("m", "a", "a", "b"),
                false,
                Nothing,
                S::Unreviewed,
                true,
            ),
            // Files that come and go.
            (
                "added in the part",
                Versions("-", "-", "-", "b"),
                false,
                Nothing,
                S::Unreviewed,
                true,
            ),
            (
                "added before",
                Versions("-", "a", "-", "b"),
                false,
                Here(Reviewed, "-", "a"),
                S::Stale,
                true,
            ),
            (
                "deleted in the part",
                Versions("m", "a", "m", "-"),
                false,
                Here(Reviewed, "m", "a"),
                S::Stale,
                true,
            ),
            (
                "deleted, unread before",
                Versions("m", "a", "m", "-"),
                false,
                Nothing,
                S::Unreviewed,
                false,
            ),
            (
                "deleted before and back",
                Versions("m", "-", "m", "b"),
                false,
                Here(Reviewed, "m", "-"),
                S::Stale,
                true,
            ),
            // Records of another version of GlintDiff.
            (
                "reviewed at the start by another",
                Versions("m", "a", "m", "b"),
                false,
                ByAnother(Reviewed, "m", "a"),
                S::Stale,
                true,
            ),
            (
                "reviewed as it is by another",
                Versions("m", "a", "m", "b"),
                false,
                ByAnother(Reviewed, "m", "b"),
                S::Reviewed,
                true,
            ),
            (
                "deletion reviewed by another",
                Versions("m", "-", "m", "b"),
                false,
                ByAnother(Reviewed, "m", "-"),
                S::Stale,
                false,
            ),
        ];
        for (case, versions, clean, what, status, completes) in cases {
            let (record, side) = stored(what);
            let marks = FileMarks {
                record: record.as_ref(),
                side: side.as_ref(),
                ..Default::default()
            };
            let mut row = part_row(&versions);
            let ready = |row: &mut FileChangeStat, in_part, marks: &FileMarks<'_>| {
                if clean {
                    row.clean_merges = merges_to_check(row, in_part, marks);
                }
            };
            ready(&mut row, true, &marks);
            let now = standing(&row, true, &marks);
            assert_eq!(now.status, status, "{case}");
            // The whole says the same whether all of it or a part is shown.
            let mut whole = row.whole.as_deref().unwrap().clone();
            ready(&mut whole, false, &marks);
            let whole = standing(&whole, false, &marks);
            assert_eq!(whole.status, status, "{case}");

            let marked = plan(&row, true, &marks, Reviewed);
            let outcome = if completes {
                MarkOutcome::Complete
            } else {
                MarkOutcome::ShownOnly
            };
            assert_eq!(marked.outcome, outcome, "{case}");
            // After it the file counts as what the outcome says, and taking it back and
            // marking again ends there too.
            let after = |plan: &MarkPlan| {
                let written = plan
                    .record
                    .map(|to| self::record(to, row.whole.as_deref().unwrap(), 2));
                (written.or_else(|| record.clone()), plan.side.clone())
            };
            let (record_now, side_now) = after(&marked);
            let marks_now = FileMarks {
                record: record_now.as_ref(),
                side: Some(&side_now),
                ..Default::default()
            };
            let now = standing(&row, true, &marks_now);
            assert_eq!(now.status == S::Reviewed, completes, "{case}");
            assert_eq!(now.shown_reviewed, !completes, "{case}");
            let back = plan(&row, true, &marks_now, Unreviewed);
            assert_eq!(back.outcome, outcome, "{case}");
            let (record_back, side_back) = after(&back);
            let marks_back = FileMarks {
                record: record_back.as_ref(),
                side: Some(&side_back),
                ..Default::default()
            };
            let now = standing(&row, true, &marks_back);
            assert_ne!(now.status, S::Reviewed, "{case}");
            assert!(!now.shown_reviewed, "{case}");
            // But for a file that was not reviewed at the start: its mark was one of all
            // changes, and nothing is left of that.
            let at_start = !matches!(what, Here(Reviewed, "m", "b") | ByAnother(_, "m", "b"));
            assert_eq!(
                plan(&row, true, &marks_back, Reviewed).outcome == MarkOutcome::Complete,
                completes && at_start,
                "{case}"
            );
        }
    }

    #[test]
    fn a_merge_is_worked_out_once() {
        let merge = CleanMerge::between(&Sides::of(&row("m", "a")), &Sides::of(&row("n", "b")));
        let (merge, known) = (merge.unwrap(), KnownMerges::default());
        assert!(known.holds(&merge, || true));
        assert!(known.holds(&merge, || unreachable!("worked out again")));
        let other = CleanMerge {
            now: "c".into(),
            ..merge
        };
        assert!(!known.holds(&other, || false));
    }

    #[test]
    fn the_name_in_the_base_is_part_of_what_was_reviewed() {
        let renamed = |mut row: FileChangeStat, from: &str| {
            row.old_path = Some(from.into());
            row
        };
        let read = Sides::of(&renamed(row("m", "m"), "one"));
        let (record, side) = (
            record(ReviewStatus::Reviewed, &row("m", "m"), 1),
            SideMark {
                record: Some(read),
                ..Default::default()
            },
        );
        let marks = FileMarks {
            record: Some(&record),
            side: Some(&side),
            ..Default::default()
        };
        let status = |mut row: FileChangeStat| {
            row.clean_merges = merges_to_check(&row, false, &marks);
            standing(&row, false, &marks).status
        };
        assert_eq!(status(renamed(row("m", "m"), "one")), S::Reviewed);
        assert_eq!(status(renamed(row("m", "m"), "two")), S::Stale);
        assert_eq!(status(renamed(row("n", "n"), "two")), S::Stale);
        assert_eq!(status(renamed(row("n", "n"), "one")), S::Reviewed, "merged");

        // A rename at the start of a part that the part does not show.
        let mut shown = row("m", "b");
        shown.whole = Some(Box::new(renamed(row("m", "b"), "one")));
        shown.before_part = BeforePart::Changed(Box::new(renamed(row("m", "m"), "one")));
        let rest = |marks: &FileMarks<'_>| standing(&shown, true, marks).rest_reviewed;
        assert!(!rest(&FileMarks::default()));
        assert!(rest(&marks));
    }

    #[test]
    fn a_take_back_in_all_changes_keeps_nothing() {
        let versions = Versions("m", "a", "m", "b");
        for what in [
            Stored::Here(ReviewStatus::Reviewed, "m", "a"),
            Stored::Here(ReviewStatus::Reviewed, "m", "b"),
            Stored::TakenBackInPart("m", "a"),
        ] {
            let (record, side) = stored(what);
            let marks = FileMarks {
                record: record.as_ref(),
                side: side.as_ref(),
                ..Default::default()
            };
            let row = part_row(&versions);
            let whole = row.whole.as_deref().unwrap();
            let back = plan(whole, false, &marks, ReviewStatus::Unreviewed);
            assert_eq!(back.record, Some(ReviewStatus::Unreviewed));
            assert_eq!((back.side.half, back.side.kept), (None, None), "{what:?}");
        }
    }

    #[test]
    fn the_later_of_the_records_of_a_renamed_file_counts() {
        use ReviewStatus::{Reviewed, Unreviewed};
        let row = part_row(&Versions("m", "a", "m", "b"));
        let start = self::row("m", "a");
        let old = record(Reviewed, &start, 5);
        for (minute, status, completes) in [
            (4, Unreviewed, true),
            (6, Unreviewed, false),
            (4, Reviewed, true),
        ] {
            let new = record(status, &self::row("m", "b2"), minute);
            let marks = FileMarks {
                record: Some(&new),
                old_record: Some(&old),
                ..Default::default()
            };
            assert_eq!(
                standing(&row, true, &marks).rest_reviewed,
                completes,
                "{status:?} at {minute}"
            );
        }
    }

    #[test]
    fn a_side_mark_belongs_to_the_very_record_it_was_written_with() {
        let change = row("m", "a");
        let written = record(ReviewStatus::Reviewed, &change, 1);
        let side = SideMark {
            written_with: Some(WrittenWith::of(&written)),
            ..Default::default()
        };
        assert!(side.belongs_to(Some(&written)));
        assert!(!side.belongs_to(None));
        // Another version of GlintDiff wrote the record at the very same time.
        let taken_back = record(ReviewStatus::Unreviewed, &change, 1);
        let another = record(ReviewStatus::Reviewed, &row("m", "b"), 1);
        assert!(!side.belongs_to(Some(&taken_back)));
        assert!(!side.belongs_to(Some(&another)));
        assert!(!SideMark::default().belongs_to(Some(&written)));
    }

    #[test]
    fn versions_over_the_size_cap_are_not_compared_by_their_hash() {
        let mut start = row("m", "a");
        start.net_diff_hash = "nothing of the content".into();
        start.truncated = true;
        let mut now = row("m", "b");
        now.net_diff_hash = "nothing of the content".into();
        now.truncated = true;
        let old = record(ReviewStatus::Reviewed, &start, 1);
        let marks = FileMarks {
            record: Some(&old),
            ..Default::default()
        };
        assert_eq!(standing(&start, false, &marks).status, S::Reviewed);
        assert_eq!(standing(&now, false, &marks).status, S::Stale);
    }
}
