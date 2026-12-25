//! Filling in the stats of a change list that was shown before it had them, shared by both
//! frontends.
//!
//! [`ReviewWorkspace::load_change_list`](crate::ReviewWorkspace::load_change_list) returns
//! rows whose stats may be pending. A frontend shows them at once, asks the worker for the
//! stats in batches ([`next_stats_batch`], the rows on screen first) and puts each answer into
//! the rows it has ([`apply_completed_stats`]). Nothing here changes which rows there are,
//! their order, their review status or their triage group: only numbers arrive.

use std::collections::{HashMap, HashSet};

use crate::classify::TriageBucket;
use crate::git::FileChangeStat;
use crate::{ReviewProgressSummary, ReviewedFileEntry};

/// Most rows in the first request for stats: the rows on screen, so their numbers appear
/// after one short answer.
pub const FIRST_STATS_BATCH: usize = 256;

/// Most rows in each later request. One answer takes the worker tens of milliseconds, during
/// which a file the reviewer opens waits; a very large change set is still done in a handful
/// of requests.
pub const STATS_BATCH: usize = 4096;

/// How many rows a request after the first asks for when `pending` rows are left: at least
/// [`STATS_BATCH`], and for a very large list a quarter of what is left, so that it is done in
/// a handful of answers. Each answer is a frame for the frontend that applies it.
pub fn later_batch_size(pending: usize) -> usize {
    STATS_BATCH.max(pending.div_ceil(4))
}

/// What a frontend remembers about filling in the list it shows: which list its requests
/// belong to, and the rows whose stats could not be computed.
///
/// One per frontend. The order of calls is: [`Self::new_list`] when a change list arrives,
/// [`Self::next_batch`] for what to ask the worker, [`Self::apply`] for each answer, and
/// `next_batch` again while `apply` says so.
#[derive(Debug, Default)]
pub struct StatsProgress {
    seq: u64,
    failed: HashSet<String>,
}

/// What an answer changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Applied {
    /// Rows that got their stats.
    pub filled: usize,
    /// Whether to ask for the next batch. Not when the answer brought nothing new: asking
    /// again would bring the same.
    pub ask_again: bool,
}

impl StatsProgress {
    /// The sequence number requests for the current list carry.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// A change list arrived. Answers to requests for the one before are dropped from now
    /// on, and rows that failed before are tried again.
    pub fn new_list(&mut self) {
        self.seq += 1;
        self.failed.clear();
    }

    /// The rows to ask for next (see [`next_stats_batch`]), without those that failed for
    /// this list: asking for them again would fail the same way, and must not keep the rows
    /// after them from being asked for.
    pub fn next_batch(
        &self,
        entries: &[ReviewedFileEntry],
        first: &[&str],
        limit: usize,
    ) -> Vec<FileChangeStat> {
        batch(entries, first, &self.failed, limit)
    }

    /// Applies the answer to request `seq` (see [`apply_completed_stats`]). `None` when the
    /// answer belongs to a list that has been replaced: nothing changes then. A row that
    /// comes back still pending could not be read; it keeps its placeholder until the list
    /// is loaded again.
    pub fn apply(
        &mut self,
        seq: u64,
        entries: &mut [ReviewedFileEntry],
        summary: &mut ReviewProgressSummary,
        answer: Vec<FileChangeStat>,
    ) -> Option<Applied> {
        if seq != self.seq {
            return None;
        }
        let mut newly_failed = 0;
        for row in answer.iter().filter(|row| row.stats_pending) {
            newly_failed += usize::from(self.failed.insert(row.path.clone()));
        }
        let filled = apply_completed_stats(entries, summary, answer);
        Some(Applied {
            filled,
            ask_again: filled > 0 || newly_failed > 0,
        })
    }

    /// Whether every row has line counts to show, or will not get any for this list, so that
    /// an order by size of change can be settled. While counts are still arriving such an
    /// order would change with every answer.
    pub fn counts_settled(&self, entries: &[ReviewedFileEntry]) -> bool {
        entries
            .iter()
            .all(|e| e.stat.has_counts() || self.failed.contains(&e.stat.path))
    }
}

/// The rows to ask the worker to complete next: pending rows, those at the paths in `first`
/// (what is on screen) before the others, the others in list order, at most `limit`. Empty
/// when no row is pending.
pub fn next_stats_batch(
    entries: &[ReviewedFileEntry],
    first: &[&str],
    limit: usize,
) -> Vec<FileChangeStat> {
    batch(entries, first, &HashSet::new(), limit)
}

fn batch(
    entries: &[ReviewedFileEntry],
    first: &[&str],
    skip: &HashSet<String>,
    limit: usize,
) -> Vec<FileChangeStat> {
    let wanted: HashSet<&str> = first.iter().copied().collect();
    let pending = || {
        entries
            .iter()
            .filter(|e| e.stat.stats_pending && !skip.contains(&e.stat.path))
    };
    pending()
        .filter(|e| wanted.contains(e.stat.path.as_str()))
        .chain(pending().filter(|e| !wanted.contains(e.stat.path.as_str())))
        .take(limit)
        .map(|e| e.stat.clone())
        .collect()
}

/// Puts completed rows into the list they were requested for and adds their lines to the
/// totals. Returns how many rows were filled in.
///
/// A completed row goes to the entry at its path, and only if that entry is still the
/// pending row it was asked for (same kind, same sides): an answer for a list that has been
/// replaced meanwhile changes nothing. The entry keeps its place, its review status and its
/// triage group.
pub fn apply_completed_stats(
    entries: &mut [ReviewedFileEntry],
    summary: &mut ReviewProgressSummary,
    completed: Vec<FileChangeStat>,
) -> usize {
    if completed.is_empty() {
        return 0;
    }
    let mut by_path: HashMap<String, FileChangeStat> = completed
        .into_iter()
        .filter(|stat| !stat.stats_pending)
        .map(|stat| (stat.path.clone(), stat))
        .collect();
    let mut filled = 0;
    for entry in entries.iter_mut().filter(|e| e.stat.stats_pending) {
        let same_row = by_path
            .get(&entry.stat.path)
            .is_some_and(|done| same_change(done, &entry.stat));
        if !same_row {
            continue;
        }
        let Some(done) = by_path.remove(&entry.stat.path) else {
            continue;
        };
        // What the row showed until now (nothing, or what it had before the list was loaded
        // again) leaves the totals, and what it has now enters them.
        summary.total_additions =
            summary.total_additions.saturating_sub(entry.stat.additions) + done.additions;
        summary.total_deletions =
            summary.total_deletions.saturating_sub(entry.stat.deletions) + done.deletions;
        summary.pending_stats = summary.pending_stats.saturating_sub(1);
        entry.stat = FileChangeStat {
            // What the listing knew and the stats do not: kept as listed.
            is_untracked: entry.stat.is_untracked,
            ..done
        };
        filled += 1;
    }
    filled
}

/// Whether two rows are the same change: the same path, kind and sides.
fn same_change(a: &FileChangeStat, b: &FileChangeStat) -> bool {
    a.path == b.path
        && a.kind == b.kind
        && a.old_path == b.old_path
        && a.old_oid == b.old_oid
        && a.new_oid == b.new_oid
        && a.submodule == b.submodule
}

/// For a list that was loaded again (after a file was marked, a comment stored, a reload):
/// gives each pending row of `entries` the stats the same change had in `previous`, to show
/// until they have been computed again, and adds their lines to the totals. Without this
/// every line count would blink to its placeholder and back each time the list is loaded.
/// It also keeps a row in the triage group it was shown in when the only reason for another
/// one is that its content has meanwhile been seen to be binary.
///
/// The rows stay pending ([`FileChangeStat::has_counts`] says they have something to show):
/// they are still asked for, nothing can be marked against them, and what arrives replaces
/// what was kept. A row that is new, or whose sides changed, keeps its placeholder.
pub fn keep_known_stats(
    previous: &[ReviewedFileEntry],
    entries: &mut [ReviewedFileEntry],
    summary: &mut ReviewProgressSummary,
) {
    if previous.is_empty() {
        return;
    }
    let before: HashMap<&str, &ReviewedFileEntry> =
        previous.iter().map(|e| (e.stat.path.as_str(), e)).collect();
    for entry in entries.iter_mut() {
        let Some(before) = before.get(entry.stat.path.as_str()) else {
            continue;
        };
        if !same_change(&before.stat, &entry.stat) {
            continue;
        }
        // The same change is in the binary group now and was not before: it was listed
        // before anything had looked at its content, and its stats have since said that it
        // is binary. It stays where the reviewer has seen it. (Review status still moves a
        // row: that is the reviewer's own doing.)
        if entry.stat.is_binary
            && entry.base_bucket == TriageBucket::GeneratedOrBinary
            && before.base_bucket != TriageBucket::GeneratedOrBinary
        {
            if entry.effective_bucket == entry.base_bucket {
                entry.effective_bucket = before.base_bucket;
            }
            entry.base_bucket = before.base_bucket;
        }
        let known = !before.stat.net_diff_hash.is_empty();
        if entry.stat.stats_pending && known {
            summary.total_additions += before.stat.additions;
            summary.total_deletions += before.stat.deletions;
            entry.stat = FileChangeStat {
                is_untracked: entry.stat.is_untracked,
                stats_pending: true,
                ..before.stat.clone()
            };
        }
    }
}

/// Whether every row has line counts to show.
pub fn all_counts_known(entries: &[ReviewedFileEntry]) -> bool {
    entries.iter().all(|e| e.stat.has_counts())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::TriageBucket;
    use crate::git::FileChangeKind;
    use crate::store::DerivedStatus;

    fn pending(path: &str) -> ReviewedFileEntry {
        ReviewedFileEntry {
            stat: FileChangeStat {
                path: path.into(),
                kind: FileChangeKind::Modified,
                old_oid: Some("a".repeat(40)),
                stats_pending: true,
                ..Default::default()
            },
            base_bucket: TriageBucket::Source,
            effective_bucket: TriageBucket::Source,
            status: DerivedStatus::Unreviewed,
            open_comments: 0,
            addressed_comments: 0,
            has_snapshot: false,
            marked_hunks: 0,
            shown_reviewed: false,
        }
    }

    fn done(entry: &ReviewedFileEntry, additions: usize, deletions: usize) -> FileChangeStat {
        FileChangeStat {
            additions,
            deletions,
            net_diff_hash: "ab".repeat(32),
            stats_pending: false,
            ..entry.stat.clone()
        }
    }

    fn paths(batch: &[FileChangeStat]) -> Vec<&str> {
        batch.iter().map(|s| s.path.as_str()).collect()
    }

    #[test]
    fn the_rows_on_screen_are_asked_for_first_then_the_rest_in_list_order() {
        let mut entries: Vec<ReviewedFileEntry> =
            ["a", "b", "c", "d", "e"].into_iter().map(pending).collect();
        entries[1].stat = done(&entries[1], 1, 1);

        // `b` has its stats and `z` is no row: neither is asked for.
        assert_eq!(
            paths(&next_stats_batch(&entries, &["d", "b", "z"], 10)),
            ["d", "a", "c", "e"]
        );
        assert_eq!(
            paths(&next_stats_batch(&entries, &["d", "e"], 3)),
            ["d", "e", "a"]
        );
        assert_eq!(paths(&next_stats_batch(&entries, &[], 2)), ["a", "c"]);

        for entry in &mut entries {
            entry.stat.stats_pending = false;
        }
        assert!(next_stats_batch(&entries, &["a"], 10).is_empty());
    }

    #[test]
    fn completed_rows_fill_in_place_and_nothing_else_about_a_row_changes() {
        let mut entries: Vec<ReviewedFileEntry> =
            ["a", "b", "c"].into_iter().map(pending).collect();
        entries[0].stat.is_untracked = true;
        entries[2].status = DerivedStatus::Flagged;
        entries[2].effective_bucket = TriageBucket::StaleOrFlagged;
        let mut summary = ReviewProgressSummary {
            total_files: 3,
            pending_stats: 3,
            ..Default::default()
        };

        let batch = vec![done(&entries[2], 4, 1), done(&entries[0], 10, 0)];
        assert_eq!(apply_completed_stats(&mut entries, &mut summary, batch), 2);
        assert_eq!(
            entries
                .iter()
                .map(|e| e.stat.path.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert_eq!(
            (entries[0].stat.additions, entries[0].stat.stats_pending),
            (10, false)
        );
        assert!(entries[0].stat.is_untracked);
        assert!(entries[1].stat.stats_pending);
        assert_eq!(entries[2].status, DerivedStatus::Flagged);
        assert_eq!(entries[2].effective_bucket, TriageBucket::StaleOrFlagged);
        assert_eq!(
            (
                summary.total_additions,
                summary.total_deletions,
                summary.pending_stats
            ),
            (14, 1, 1)
        );

        // The same answer again changes nothing, and neither does a row still pending.
        let again = vec![done(&pending("a"), 99, 99), pending("b").stat];
        assert_eq!(apply_completed_stats(&mut entries, &mut summary, again), 0);
        assert_eq!(entries[0].stat.additions, 10);
        assert_eq!(summary.pending_stats, 1);
    }

    #[test]
    fn an_answer_for_a_row_the_list_no_longer_has_is_dropped() {
        let mut entries = vec![pending("a"), pending("b")];
        let mut summary = ReviewProgressSummary {
            total_files: 2,
            pending_stats: 2,
            ..Default::default()
        };
        // The list was replaced: `a` is another change now, and `gone` is not in it.
        let mut stale = done(&entries[0], 5, 5);
        stale.old_oid = Some("b".repeat(40));
        let other = done(&pending("gone"), 1, 1);
        assert_eq!(
            apply_completed_stats(&mut entries, &mut summary, vec![stale, other]),
            0
        );
        assert!(entries.iter().all(|e| e.stat.stats_pending));
        assert_eq!((summary.total_additions, summary.pending_stats), (0, 2));
    }
}

#[cfg(test)]
mod keep_tests {
    use super::*;
    use crate::classify::TriageBucket;
    use crate::git::FileChangeKind;
    use crate::store::DerivedStatus;

    fn row(path: &str, old: &str, pending: bool, counts: (usize, usize)) -> ReviewedFileEntry {
        ReviewedFileEntry {
            stat: FileChangeStat {
                path: path.into(),
                kind: FileChangeKind::Modified,
                old_oid: Some(old.repeat(40)),
                additions: counts.0,
                deletions: counts.1,
                net_diff_hash: if pending {
                    String::new()
                } else {
                    "cd".repeat(32)
                },
                stats_pending: pending,
                ..Default::default()
            },
            base_bucket: TriageBucket::Source,
            effective_bucket: TriageBucket::Source,
            status: DerivedStatus::Unreviewed,
            open_comments: 0,
            addressed_comments: 0,
            has_snapshot: false,
            marked_hunks: 0,
            shown_reviewed: false,
        }
    }

    #[test]
    fn a_list_loaded_again_keeps_showing_what_its_rows_had_until_the_stats_are_back() {
        let previous = vec![
            row("a", "a", false, (5, 1)),
            row("b", "a", false, (0, 0)),
            row("changed-base", "a", false, (9, 9)),
            row("was-pending", "a", true, (0, 0)),
        ];
        let mut entries = vec![
            row("a", "a", true, (0, 0)),
            row("b", "a", true, (0, 0)),
            row("changed-base", "b", true, (0, 0)),
            row("new", "a", true, (0, 0)),
            row("was-pending", "a", true, (0, 0)),
        ];
        let mut summary = ReviewProgressSummary {
            total_files: 5,
            pending_stats: 5,
            ..Default::default()
        };
        keep_known_stats(&previous, &mut entries, &mut summary);

        // Still pending, all of them: asked for, and not to be marked.
        assert!(entries.iter().all(|e| e.stat.stats_pending));
        assert_eq!(summary.pending_stats, 5);
        assert_eq!(next_stats_batch(&entries, &[], 10).len(), 5);
        // The same changes show what they had, also one whose counts are zero.
        assert!(entries[0].stat.has_counts() && entries[1].stat.has_counts());
        assert_eq!(
            (entries[0].stat.additions, entries[0].stat.deletions),
            (5, 1)
        );
        // Another base, a new row, and a row that never had stats: the placeholder.
        for other in &entries[2..] {
            assert!(!other.stat.has_counts(), "{}", other.stat.path);
            assert_eq!(other.stat.additions, 0);
        }
        assert_eq!((summary.total_additions, summary.total_deletions), (5, 1));
        assert!(!all_counts_known(&entries));

        // The stats arrive and replace what was kept; the totals follow.
        let done = |entry: &ReviewedFileEntry, counts: (usize, usize)| FileChangeStat {
            additions: counts.0,
            deletions: counts.1,
            net_diff_hash: "ef".repeat(32),
            stats_pending: false,
            ..entry.stat.clone()
        };
        let batch = vec![
            done(&entries[0], (6, 1)),
            done(&entries[1], (0, 0)),
            done(&entries[2], (2, 2)),
            done(&entries[3], (1, 0)),
            done(&entries[4], (0, 3)),
        ];
        assert_eq!(apply_completed_stats(&mut entries, &mut summary, batch), 5);
        assert_eq!((summary.total_additions, summary.total_deletions), (9, 6));
        assert_eq!(summary.pending_stats, 0);
        assert_eq!(entries[0].stat.net_diff_hash, "ef".repeat(32));
        assert!(all_counts_known(&entries));
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;
    use crate::classify::TriageBucket;
    use crate::git::FileChangeKind;
    use crate::store::DerivedStatus;

    fn pending(path: &str) -> ReviewedFileEntry {
        ReviewedFileEntry {
            stat: FileChangeStat {
                path: path.into(),
                kind: FileChangeKind::Modified,
                old_oid: Some("a".repeat(40)),
                stats_pending: true,
                ..Default::default()
            },
            base_bucket: TriageBucket::Source,
            effective_bucket: TriageBucket::Source,
            status: DerivedStatus::Unreviewed,
            open_comments: 0,
            addressed_comments: 0,
            has_snapshot: false,
            marked_hunks: 0,
            shown_reviewed: false,
        }
    }

    fn done(stat: &FileChangeStat) -> FileChangeStat {
        FileChangeStat {
            additions: 2,
            net_diff_hash: "ab".repeat(32),
            stats_pending: false,
            ..stat.clone()
        }
    }

    fn paths(batch: &[FileChangeStat]) -> Vec<&str> {
        batch.iter().map(|s| s.path.as_str()).collect()
    }

    /// One file that cannot be read must not keep the files after it from getting their
    /// stats: it is left out of the next request, and the rest is asked for.
    #[test]
    fn a_row_that_failed_is_not_asked_again_and_the_rows_after_it_still_are() {
        let mut entries: Vec<ReviewedFileEntry> =
            ["a", "b", "c", "d", "e"].into_iter().map(pending).collect();
        let mut summary = ReviewProgressSummary {
            total_files: 5,
            pending_stats: 5,
            ..Default::default()
        };
        let mut progress = StatsProgress::default();
        progress.new_list();
        let seq = progress.seq();

        // Two rows per request. In the first, `a` cannot be read and comes back pending.
        let first = progress.next_batch(&entries, &[], 2);
        assert_eq!(paths(&first), ["a", "b"]);
        let answer = vec![first[0].clone(), done(&first[1])];
        let applied = progress
            .apply(seq, &mut entries, &mut summary, answer)
            .unwrap();
        assert_eq!(
            applied,
            Applied {
                filled: 1,
                ask_again: true
            }
        );
        assert!(!progress.counts_settled(&entries));

        // `a` is left out; the rows after it are asked for.
        let second = progress.next_batch(&entries, &["a"], 2);
        assert_eq!(paths(&second), ["c", "d"]);
        // Both fail: still worth asking for what is left.
        let applied = progress
            .apply(seq, &mut entries, &mut summary, second.clone())
            .unwrap();
        assert_eq!(
            applied,
            Applied {
                filled: 0,
                ask_again: true
            }
        );
        let third = progress.next_batch(&entries, &[], 2);
        assert_eq!(paths(&third), ["e"]);
        let applied = progress
            .apply(seq, &mut entries, &mut summary, vec![done(&third[0])])
            .unwrap();
        assert!(applied.ask_again);

        // Nothing is left to ask for: the list is as complete as it gets, and an order by
        // size of change can be settled although three rows have no counts.
        assert!(progress.next_batch(&entries, &[], 2).is_empty());
        assert!(progress.counts_settled(&entries));
        assert!(!all_counts_known(&entries));
        assert_eq!(summary.pending_stats, 3);

        // An answer that brings nothing new does not ask again.
        let applied = progress
            .apply(seq, &mut entries, &mut summary, second)
            .unwrap();
        assert_eq!(
            applied,
            Applied {
                filled: 0,
                ask_again: false
            }
        );

        // A new list: earlier answers are dropped, and the failed rows are tried again.
        progress.new_list();
        let late = vec![done(&entries[0].stat)];
        assert!(
            progress
                .apply(seq, &mut entries, &mut summary, late)
                .is_none()
        );
        assert!(entries[0].stat.stats_pending);
        assert_eq!(
            paths(&progress.next_batch(&entries, &[], 9)),
            ["a", "c", "d"]
        );
    }

    #[test]
    fn later_requests_are_larger_for_a_very_large_list() {
        assert_eq!(later_batch_size(0), STATS_BATCH);
        assert_eq!(later_batch_size(10_000), STATS_BATCH);
        assert_eq!(later_batch_size(65_000), 16_250);
        assert_eq!(later_batch_size(65_001), 16_251);
    }

    /// A row that was shown before anything had looked at its content stays in its group
    /// when the list is loaded again with the stats that say it is binary.
    #[test]
    fn a_row_does_not_change_group_because_its_content_was_seen_to_be_binary() {
        let previous = vec![
            ReviewedFileEntry {
                stat: FileChangeStat {
                    is_binary: true,
                    ..done(&pending("data/blob.dat").stat)
                },
                ..pending("data/blob.dat")
            },
            ReviewedFileEntry {
                stat: done(&pending("src/a.rs").stat),
                ..pending("src/a.rs")
            },
        ];
        let binary_now = |path: &str, status: DerivedStatus| ReviewedFileEntry {
            stat: FileChangeStat {
                is_binary: true,
                ..done(&pending(path).stat)
            },
            base_bucket: TriageBucket::GeneratedOrBinary,
            effective_bucket: if status == DerivedStatus::Flagged {
                TriageBucket::StaleOrFlagged
            } else {
                TriageBucket::GeneratedOrBinary
            },
            status,
            ..pending(path)
        };
        let mut summary = ReviewProgressSummary::default();

        let mut entries = vec![
            binary_now("data/blob.dat", DerivedStatus::Unreviewed),
            binary_now("data/new.dat", DerivedStatus::Unreviewed),
        ];
        keep_known_stats(&previous, &mut entries, &mut summary);
        assert_eq!(entries[0].base_bucket, TriageBucket::Source);
        assert_eq!(entries[0].effective_bucket, TriageBucket::Source);
        // A row that was not there before is where its content puts it.
        assert_eq!(entries[1].effective_bucket, TriageBucket::GeneratedOrBinary);

        // What the reviewer did to the row still moves it.
        let mut entries = vec![binary_now("data/blob.dat", DerivedStatus::Flagged)];
        keep_known_stats(&previous, &mut entries, &mut summary);
        assert_eq!(entries[0].base_bucket, TriageBucket::Source);
        assert_eq!(entries[0].effective_bucket, TriageBucket::StaleOrFlagged);
    }
}
