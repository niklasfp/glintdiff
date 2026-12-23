//! What a mark means in a review of a range, whole or in part: the one place that decides
//! whether a file counts as reviewed, whether what is shown of it does, and what marking it or
//! taking a mark back stores. Pure rules: nothing here reads the repository or the database.
//!
//! A version of a file is the id of its blob (of its commit for a submodule), and no id where
//! there is no file. A file's record says: its whole change, from the base's version to this
//! one, was reviewed. There is one per file, and nothing older is kept but [`SideMark::kept`].
//!
//! - **All changes.** The file is reviewed when the record is of the version there is now.
//!   Where the base has another version of the file by now, the change itself is compared, by
//!   its hash: it is the same after an ordinary merge of the base, and another one when the
//!   merge left out what the base changed. That errs towards reviewing a file again.
//! - **A part** shows a file from the version it had at the part's start to the one it has now.
//!   A mark there is one of the file when the file was reviewed at the start and the base has
//!   the same version of it since. Otherwise it is one of exactly what was shown
//!   ([`SideMark::half`]), which is there to be seen and never adds up to anything.
//! - **Taking a mark back** in a part keeps that the file was reviewed at the start, so that
//!   the mark can be made again. In all changes nothing is kept.
//!
//! A renamed file had its old name at the start of the part. The later of the records under
//! the two names counts, so a mark taken back under the new name is not brought back by the
//! one under the old.
//!
//! The record is the row `file_reviews` has had all along, so another version of GlintDiff on
//! the same database reads and writes it. What it cannot say is beside it ([`SideMark`]) and
//! counts only while the row is the one it was written with. A record without that is compared
//! by the hash of its change, as the version that wrote it does. For a part it counts only
//! when it names the blob the part starts from.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::git::{BeforePart, FileChangeStat};
use crate::review_scope::MarkOutcome;
use crate::store::{DerivedStatus, FileReviewRecord, ReviewStatus, derive_file_status};

/// The versions of a file on the two sides of a change; `None` where there is no file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sides {
    pub old: Option<String>,
    pub new: Option<String>,
}

impl Sides {
    pub fn of(row: &FileChangeStat) -> Self {
        let pointer = row.submodule.as_ref();
        Self {
            old: row
                .old_oid
                .clone()
                .or_else(|| pointer.and_then(|p| p.old_commit.clone())),
            new: row
                .new_oid
                .clone()
                .or_else(|| pointer.and_then(|p| p.new_commit.clone())),
        }
    }

    /// The key of a hunk marked where exactly this change is shown. `hash` has no line
    /// numbers, so the same edit at another place of the file has the same one.
    pub(crate) fn hunk_key(&self, hash: &str) -> String {
        let id = |side: &Option<String>| side.clone().unwrap_or_default();
        format!("{}..{}:{hash}", id(&self.old), id(&self.new))
    }
}

/// A file that was reviewed: the change from `base` to `new`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewed {
    #[serde(flatten)]
    pub sides: Sides,
    pub hash: String,
}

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
    /// That the file was reviewed at the start of the part its record was last changed in.
    pub kept: Option<Reviewed>,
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

/// What is stored of one file: under its name, and under the one it had at the start of the
/// part shown when that was another.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileMarks<'a> {
    pub record: Option<&'a FileReviewRecord>,
    pub side: Option<&'a SideMark>,
    pub old_record: Option<&'a FileReviewRecord>,
    pub old_side: Option<&'a SideMark>,
}

/// A record that says a file was reviewed. What it does not know is `None`.
struct Claim<'a> {
    base: Option<&'a Option<String>>,
    new: Option<&'a str>,
    hash: &'a str,
}

impl<'a> Claim<'a> {
    fn of(record: &'a FileReviewRecord, side: Option<&'a SideMark>) -> Option<Self> {
        if record.status != ReviewStatus::Reviewed {
            return None;
        }
        let sides = side.and_then(|side| side.record.as_ref());
        Some(Self {
            base: sides.map(|sides| &sides.old),
            new: match sides {
                Some(sides) => sides.new.as_deref(),
                None => record.last_reviewed_blob_oid.as_deref(),
            },
            hash: &record.net_diff_hash,
        })
    }

    fn of_kept(kept: &'a Reviewed) -> Self {
        Self {
            base: Some(&kept.sides.old),
            new: kept.sides.new.as_deref(),
            hash: &kept.hash,
        }
    }

    /// Whether the versions alone do not say if the change of `row` is the one reviewed.
    fn needs_hash(&self, row: &FileChangeStat) -> bool {
        self.base != Some(&Sides::of(row).old)
    }

    /// Whether the change of `row` is the one reviewed.
    fn is_of(&self, row: &FileChangeStat) -> bool {
        let sides = Sides::of(row);
        if self.base == Some(&sides.old) {
            return self.new == sides.new.as_deref();
        }
        if row.truncated {
            // Content over the size cap is not in the hash.
            return self.base.is_none() && self.new.is_some() && self.new == sides.new.as_deref();
        }
        self.has_hash_of(row)
    }

    fn has_hash_of(&self, row: &FileChangeStat) -> bool {
        !row.stats_pending && !row.truncated && self.hash == row.net_diff_hash
    }

    /// [`Self::is_of`] for the change at the start of a part.
    fn is_at_start(&self, start: &FileChangeStat) -> bool {
        let names_it = self.new.is_some() && self.new == Sides::of(start).new.as_deref();
        self.is_of(start) && (self.base.is_some() || names_it)
    }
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
/// that of its change at the start of the part. The versions decide without them otherwise.
pub fn needed_hashes(row: &FileChangeStat, in_part: bool, marks: &FileMarks<'_>) -> (bool, bool) {
    let whole = whole_of(row, in_part);
    let own = marks.record.and_then(|r| Claim::of(r, marks.side));
    let mut whole_needed =
        own.is_some_and(|claim| whole.is_some_and(|whole| claim.needs_hash(whole)));
    let mut start_needed = false;
    if let (BeforePart::Changed(start), Some(whole)) = (&row.before_part, whole) {
        for claim in claims_at_start(marks) {
            start_needed |= claim.needs_hash(start);
            whole_needed |= Sides::of(start).old != Sides::of(whole).old;
        }
    }
    (whole_needed, start_needed)
}

/// The row of the file's whole change; `None` when all changes leave the file as it was.
fn whole_of(row: &FileChangeStat, in_part: bool) -> Option<&FileChangeStat> {
    if in_part {
        row.whole.as_deref()
    } else {
        Some(row)
    }
}

/// What can say that the file was reviewed at the start of the part: what was kept when its
/// record was changed, which can be of the start of an earlier part, and the later record.
fn claims_at_start<'a>(marks: &FileMarks<'a>) -> impl Iterator<Item = Claim<'a>> {
    let kept = marks.side.and_then(|side| side.kept.as_ref());
    let later = match (marks.record, marks.old_record) {
        (Some(new), Some(old)) if old.reviewed_at > new.reviewed_at => {
            Claim::of(old, marks.old_side)
        }
        (Some(new), _) => Claim::of(new, marks.side),
        (None, Some(old)) => Claim::of(old, marks.old_side),
        (None, None) => None,
    };
    kept.map(Claim::of_kept).into_iter().chain(later)
}

/// What is stored of the file being reviewed at the start of the part `row` is of, if it was.
fn reviewed_at_start(row: &FileChangeStat, marks: &FileMarks<'_>) -> Option<Reviewed> {
    let BeforePart::Changed(start) = &row.before_part else {
        return None;
    };
    let claim = claims_at_start(marks).find(|claim| claim.is_at_start(start))?;
    Some(Reviewed {
        sides: Sides::of(start),
        hash: claim.hash.to_string(),
    })
}

/// What the file of `row` counts as. `in_part`: only a part of the range is shown, and `row`
/// is of that part.
pub fn standing(row: &FileChangeStat, in_part: bool, marks: &FileMarks<'_>) -> Standing {
    let shown = Sides::of(row);
    let half = in_part && marks.side.and_then(|side| side.half.as_ref()) == Some(&shown);
    let Some(whole) = whole_of(row, in_part) else {
        // There is nothing of it but what is shown.
        let status = match marks.record.map(|record| record.status) {
            _ if half => DerivedStatus::Reviewed,
            Some(ReviewStatus::Reviewed) => DerivedStatus::Stale,
            _ => derive_file_status(marks.record, ""),
        };
        return Standing {
            status,
            shown_reviewed: false,
            rest_reviewed: true,
        };
    };
    let status = match marks.record.and_then(|r| Claim::of(r, marks.side)) {
        Some(claim) if claim.is_of(whole) => DerivedStatus::Reviewed,
        Some(_) => DerivedStatus::Stale,
        None => derive_file_status(marks.record, ""),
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
    if shown.old == all.old {
        return true;
    }
    reviewed_at_start(row, marks).is_some_and(|at_start| {
        at_start.sides.old == all.old || Claim::of_kept(&at_start).has_hash_of(whole)
    })
}

/// What marking the change of `row` with `to` stores. The hashes of the row and of the rows it
/// carries are known.
pub fn plan(
    row: &FileChangeStat,
    in_part: bool,
    marks: &FileMarks<'_>,
    to: ReviewStatus,
) -> MarkPlan {
    let now = standing(row, in_part, marks);
    let whole = whole_of(row, in_part);
    let kept = in_part.then(|| reviewed_at_start(row, marks)).flatten();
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

    /// A change between two versions; `-` is no file. Its hash is `hash`, else made of the two.
    fn row(old: &str, new: &str, hash: Option<&str>) -> FileChangeStat {
        let side = |id: &str| (id != "-").then(|| id.to_string());
        FileChangeStat {
            path: "f".into(),
            old_oid: side(old),
            new_oid: side(new),
            net_diff_hash: hash.map_or_else(|| format!("{old}>{new}"), str::to_string),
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

    fn stored(what: Stored, hash: Option<&str>) -> (Option<FileReviewRecord>, Option<SideMark>) {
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
            Stored::Here(status, old, new) => made(status, &row(old, new, hash), true, None),
            Stored::ByAnother(status, old, new) => {
                (made(status, &row(old, new, hash), false, None).0, None)
            }
            Stored::MarkedInPart(old, new) => {
                let kept = Reviewed {
                    sides: Sides::of(&row(old, "earlier", None)),
                    hash: "another".into(),
                };
                made(
                    ReviewStatus::Reviewed,
                    &row(old, new, hash),
                    true,
                    Some(kept),
                )
            }
            Stored::TakenBackInPart(old, new) => {
                let start = row(old, new, hash);
                let kept = Reviewed {
                    sides: Sides::of(&start),
                    hash: start.net_diff_hash,
                };
                made(
                    ReviewStatus::Unreviewed,
                    &row(old, "later", None),
                    true,
                    Some(kept),
                )
            }
        }
    }

    /// The versions in a case: the base's and the branch's at the start of the part, and the
    /// two there are now. A part shows `start` to `now`, all changes `base` to `now`.
    struct Versions(&'static str, &'static str, &'static str, &'static str);

    fn part_row(v: &Versions, same_hash: bool) -> FileChangeStat {
        let hash = same_hash.then_some("same");
        let mut shown = row(v.1, v.3, None);
        shown.whole = (v.2 != v.3).then(|| Box::new(row(v.2, v.3, hash)));
        shown.before_part = if v.0 == v.1 {
            BeforePart::Unchanged
        } else {
            BeforePart::Changed(Box::new(row(v.0, v.1, hash)))
        };
        shown
    }

    #[test]
    fn a_mark_completes_a_file_only_when_the_rest_of_it_was_reviewed() {
        use ReviewStatus::{Flagged, Reviewed, Unreviewed};
        use Stored::*;
        // (case, versions, the change hashes the same at both ends, stored, status now,
        // whether a mark in the part completes the file)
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
                "the same edit at another place",
                Versions("m", "a", "m", "b"),
                true,
                Here(Reviewed, "m", "a"),
                S::Stale,
                true,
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
        for (case, versions, same_hash, what, status, completes) in cases {
            let (record, side) = stored(what, same_hash.then_some("same"));
            let marks = FileMarks {
                record: record.as_ref(),
                side: side.as_ref(),
                ..Default::default()
            };
            let row = part_row(&versions, same_hash);
            let now = standing(&row, true, &marks);
            assert_eq!(now.status, status, "{case}");
            // The whole says the same whether all of it or a part is shown.
            let whole = standing(row.whole.as_deref().unwrap(), false, &marks);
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
    fn a_take_back_in_all_changes_keeps_nothing() {
        let versions = Versions("m", "a", "m", "b");
        for what in [
            Stored::Here(ReviewStatus::Reviewed, "m", "a"),
            Stored::Here(ReviewStatus::Reviewed, "m", "b"),
            Stored::TakenBackInPart("m", "a"),
        ] {
            let (record, side) = stored(what, None);
            let marks = FileMarks {
                record: record.as_ref(),
                side: side.as_ref(),
                ..Default::default()
            };
            let row = part_row(&versions, false);
            let whole = row.whole.as_deref().unwrap();
            let back = plan(whole, false, &marks, ReviewStatus::Unreviewed);
            assert_eq!(back.record, Some(ReviewStatus::Unreviewed));
            assert_eq!((back.side.half, back.side.kept), (None, None), "{what:?}");
        }
    }

    #[test]
    fn the_later_of_the_records_of_a_renamed_file_counts() {
        use ReviewStatus::{Reviewed, Unreviewed};
        let row = part_row(&Versions("m", "a", "m", "b"), false);
        let start = self::row("m", "a", None);
        let old = record(Reviewed, &start, 5);
        for (minute, status, completes) in [
            (4, Unreviewed, true),
            (6, Unreviewed, false),
            (4, Reviewed, true),
        ] {
            let new = record(status, &self::row("m", "b2", None), minute);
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
        let change = row("m", "a", None);
        let written = record(ReviewStatus::Reviewed, &change, 1);
        let side = SideMark {
            written_with: Some(WrittenWith::of(&written)),
            ..Default::default()
        };
        assert!(side.belongs_to(Some(&written)));
        assert!(!side.belongs_to(None));
        // Another version of GlintDiff wrote the record at the very same time.
        let taken_back = record(ReviewStatus::Unreviewed, &change, 1);
        let another = record(ReviewStatus::Reviewed, &row("m", "b", None), 1);
        assert!(!side.belongs_to(Some(&taken_back)));
        assert!(!side.belongs_to(Some(&another)));
        assert!(!SideMark::default().belongs_to(Some(&written)));
    }

    #[test]
    fn versions_over_the_size_cap_are_not_compared_by_their_hash() {
        let mut start = row("m", "a", Some("nothing of the content"));
        start.truncated = true;
        let mut now = row("m", "b", Some("nothing of the content"));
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
