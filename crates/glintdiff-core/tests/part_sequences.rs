//! Marks over several pushes of a branch that is reviewed part by part: what counts as
//! reviewed was shown and not taken back since, whatever happened in between.

#[path = "support/part_repo.rs"]
mod part_repo;

use glintdiff_core::review_scope::{MarkOutcome, RangePart};
use glintdiff_core::store::{DerivedStatus, ReviewStatus};
use glintdiff_core::{ReviewProgressSummary, ReviewWorkspace};

use part_repo::{Repo, entry, list, mark, paths, publish, start, view};
use {MarkOutcome::*, ReviewStatus::*};

#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    File,
    Hunk,
}

/// Marks everything a part shows of the file.
fn mark_by(ws: &ReviewWorkspace, path: &str, by: By) -> MarkOutcome {
    let shown = view(ws, path);
    let mut done = None;
    match by {
        By::File => done = Some(ws.mark_shown_file(&shown.change(), Reviewed).unwrap()),
        By::Hunk => {
            for hunk in 0..shown.diff.hunks.len() {
                done = Some(ws.mark_shown_hunk(&shown.change(), hunk, Reviewed).unwrap());
            }
        }
    }
    list(ws);
    done.unwrap()
}

fn progress(ws: &ReviewWorkspace) -> (usize, usize, Vec<String>) {
    let ReviewProgressSummary {
        reviewed_files,
        total_files,
        elsewhere,
        ..
    } = list(ws).1;
    (reviewed_files, total_files, elsewhere.names)
}

fn finished(ws: &ReviewWorkspace, head: &str) -> bool {
    let heads = ws.store.reviewed_heads(ws.session.id).unwrap();
    heads
        .iter()
        .any(|h| h.oid == head && h.finished_at.is_some())
}

/// Settings whose lines repeat: the same edit can be made at several places.
fn settings(changed: &[usize]) -> String {
    (1..=60)
        .map(|i| match (i % 10 == 5, changed.contains(&i)) {
            (true, true) => "    timeout = 20\n".to_string(),
            (true, false) => "    timeout = 10\n".to_string(),
            (false, true) => format!("line {i} changed\n"),
            (false, false) => format!("line {i}\n"),
        })
        .collect()
}

/// A repository whose base has `name` with `text`, on a branch that changed nothing yet.
fn repo_with(name: &str, text: &str) -> Repo {
    let repo = Repo::new();
    repo.git(&["checkout", "main"]);
    repo.put(name, text);
    repo.commit("more of the base");
    repo.git(&["checkout", "-B", "feature"]);
    repo
}

/// The base changes `file` at `lines` and is merged into the branch.
fn merge_a_change_of_the_base(repo: &Repo, file: &str, lines: &[usize]) {
    repo.git(&["checkout", "main"]);
    repo.push("the base moves", &[(file, lines)]);
    repo.git(&["checkout", "feature"]);
    repo.git(&["merge", "main", "-m", "merge the base"]);
}

#[test]
fn the_same_edit_at_another_place_is_not_the_one_that_was_read() {
    for by in [By::File, By::Hunk] {
        let repo = repo_with("s.toml", &settings(&[]));
        repo.put("s.toml", &settings(&[5]));
        repo.commit("first");
        publish(&repo.open(RangePart::All));

        repo.put("s.toml", &settings(&[5, 35]));
        repo.commit("second");
        let ws = repo.open(RangePart::SinceReview);
        assert_eq!(mark_by(&ws, "s.toml", by), ShownOnly, "{by:?}");
        assert!(entry(&ws, "s.toml").shown_reviewed);
        assert_eq!(progress(&ws), (0, 1, vec!["s.toml".into()]), "{by:?}");
        // The mark is one of what was shown: the same edit elsewhere is not marked by it.
        let all = view(&repo.open(RangePart::All), "s.toml");
        assert_eq!(all.hunk_statuses, [DerivedStatus::Unreviewed; 2], "{by:?}");

        repo.put("s.toml", &settings(&[5, 20, 35]));
        repo.commit("third");
        let ws = repo.open(RangePart::SinceReview);
        assert!(!entry(&ws, "s.toml").shown_reviewed, "{by:?}");
        assert_eq!(mark_by(&ws, "s.toml", by), ShownOnly, "{by:?}");
        assert_eq!(progress(&ws), (0, 1, vec!["s.toml".into()]), "{by:?}");
    }
}

#[test]
fn a_mark_of_a_hunk_is_not_one_of_the_same_edit_beside_it() {
    let repo = repo_with("s.toml", &settings(&[]));
    repo.put("s.toml", &settings(&[25]));
    repo.commit("first");
    mark(&repo.open(RangePart::All), "s.toml", Reviewed);
    repo.put("s.toml", &settings(&[5, 25, 55]));
    repo.commit("second");
    for (part, marked) in [(RangePart::SinceReview, 1), (RangePart::All, 2)] {
        let ws = repo.open(part.clone());
        let shown = view(&ws, "s.toml");
        ws.mark_shown_hunk(&shown.change(), 0, Reviewed).unwrap();
        let shown = view(&ws, "s.toml");
        let reviewed = |s: &&DerivedStatus| **s == DerivedStatus::Reviewed;
        let count = shown.hunk_statuses.iter().filter(reviewed).count();
        assert!(count <= marked, "{part:?}: {:?}", shown.hunk_statuses);
        assert_ne!(shown.file_status, DerivedStatus::Reviewed, "{part:?}");
    }
}

#[test]
fn an_edit_that_moved_within_its_file_is_another_version() {
    let repo = repo_with("s.toml", &settings(&[]));
    repo.put("s.toml", &settings(&[5]));
    repo.commit("first");
    mark(&repo.open(RangePart::All), "s.toml", Reviewed);
    repo.put("s.toml", &settings(&[35]));
    repo.commit("second");
    let all = repo.open(RangePart::All);
    assert_eq!(entry(&all, "s.toml").status, DerivedStatus::Stale);
}

#[test]
fn versions_of_a_file_too_large_to_read_are_told_apart() {
    let big = |changed: usize| -> String {
        (0..260_000)
            .map(|i| match i < changed {
                true => format!("changed {i:06}\n"),
                false => format!("line {i:06}\n"),
            })
            .collect()
    };
    let repo = repo_with("big.txt", &big(0));
    repo.put("big.txt", &big(1));
    repo.commit("first");
    publish(&repo.open(RangePart::All));
    repo.put("big.txt", &big(2));
    repo.commit("second");
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(mark(&ws, "big.txt", Reviewed), ShownOnly);
    assert!(view(&ws, "big.txt").stat.truncated);

    let all = repo.open(RangePart::All);
    assert_eq!(mark(&all, "big.txt", Reviewed), Complete);
    assert_eq!(entry(&all, "big.txt").status, DerivedStatus::Reviewed);
    repo.put("big.txt", &big(3));
    repo.commit("third");
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(entry(&ws, "big.txt").status, DerivedStatus::Stale);
    assert_eq!(mark(&ws, "big.txt", Reviewed), Complete);
}

#[test]
fn a_mark_taken_back_in_all_changes_does_not_count_in_a_part() {
    for by in [By::File, By::Hunk] {
        let repo = Repo::new();
        repo.push("first", &[("a", &[5]), ("b", &[5])]);
        let ws = repo.open(RangePart::All);
        mark(&ws, "a.txt", Reviewed);
        mark(&ws, "b.txt", Reviewed);
        repo.push("second", &[("a", &[5, 35])]);

        let all = repo.open(RangePart::All);
        match by {
            By::File => {
                mark(&all, "a.txt", Reviewed);
                mark(&all, "a.txt", Unreviewed);
            }
            By::Hunk => {
                let shown = view(&all, "a.txt");
                assert_eq!(shown.hunk_statuses[0], DerivedStatus::Reviewed);
                all.mark_shown_hunk(&shown.change(), 0, Unreviewed).unwrap();
            }
        }
        assert_eq!(entry(&all, "a.txt").status, DerivedStatus::Unreviewed);

        let ws = repo.open(RangePart::SinceReview);
        assert_eq!(progress(&ws), (1, 2, vec!["a.txt".into()]), "{by:?}");
        assert_eq!(mark_by(&ws, "a.txt", by), ShownOnly, "{by:?}");
        assert_eq!(progress(&ws), (1, 2, vec!["a.txt".into()]), "{by:?}");
        let status = entry(&repo.open(RangePart::All), "a.txt").status;
        assert_eq!(status, DerivedStatus::Unreviewed, "{by:?}");
    }
}

#[test]
fn a_mark_made_in_all_changes_and_taken_back_in_a_part_leaves_nothing() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5, 20]), ("b", &[5])]);
    publish(&repo.open(RangePart::All));
    // Line 20 is back to what it was: all changes do not show that it was ever another.
    repo.push("second", &[("a", &[5])]);
    mark(&repo.open(RangePart::All), "a.txt", Reviewed);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(entry(&ws, "a.txt").status, DerivedStatus::Reviewed);
    mark(&ws, "a.txt", Unreviewed);
    assert_eq!(progress(&ws).2, ["a.txt", "b.txt"]);
    assert_eq!(mark(&ws, "a.txt", Reviewed), ShownOnly);
}

#[test]
fn a_mark_made_again_ends_where_the_first_one_did() {
    // The base merged into the branch changes the file or not, and so does the branch.
    for (base, branch) in [(false, true), (true, false)] {
        for by in [By::File, By::Hunk] {
            let at = format!("base {base}, branch {branch}, {by:?}");
            let repo = Repo::new();
            repo.push("first", &[("a", &[5]), ("b", &[5])]);
            let ws = repo.open(RangePart::All);
            mark(&ws, "a.txt", Reviewed);
            mark(&ws, "b.txt", Reviewed);
            if base {
                merge_a_change_of_the_base(&repo, "a", &[35]);
            }
            if branch {
                repo.push("second", &[("a", &[5, 20])]);
            }
            let ws = repo.open(RangePart::SinceReview);
            if branch {
                assert_eq!(mark_by(&ws, "a.txt", by), Complete, "{at}");
            }
            for _ in 0..2 {
                assert_eq!(progress(&ws), (2, 2, vec![]), "{at}");
                assert!(finished(&ws, ws.context.head_oid.as_deref().unwrap()));
                assert_eq!(mark(&ws, "a.txt", Unreviewed), Complete, "{at}");
                assert_eq!(entry(&ws, "a.txt").status, DerivedStatus::Unreviewed);
                assert_eq!(progress(&ws), (1, 2, vec![]), "{at}");
                assert_eq!(mark_by(&ws, "a.txt", by), Complete, "{at}");
            }
        }
    }
}

#[test]
fn a_file_changed_by_the_base_and_the_branch_is_read_again_in_all_changes() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5])]);
    let ws = repo.open(RangePart::All);
    mark(&ws, "a.txt", Reviewed);
    mark(&ws, "b.txt", Reviewed);
    // The merge leaves out what the base changed: no part shows that.
    repo.git(&["checkout", "main"]);
    repo.push("the base moves", &[("a", &[35])]);
    repo.git(&["checkout", "feature"]);
    repo.git(&["merge", "-s", "ours", "main", "-m", "merge the base"]);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(paths(&ws), Vec::<String>::new());
    assert_eq!(progress(&ws), (1, 2, vec!["a.txt".into()]));

    repo.push("second", &[("a", &[5, 20])]);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(mark(&ws, "a.txt", Reviewed), ShownOnly);
    assert_eq!(progress(&ws), (1, 2, vec!["a.txt".into()]));
    assert_eq!(
        mark(&repo.open(RangePart::All), "a.txt", Reviewed),
        Complete
    );
    assert_eq!(progress(&ws), (2, 2, vec![]));
}

#[test]
fn a_base_that_takes_over_what_was_read_leaves_the_rest_to_a_part() {
    let repo = Repo::new();
    repo.push("one", &[("a", &[5])]);
    mark(&repo.open(RangePart::All), "a.txt", Reviewed);
    repo.git(&["branch", "-f", "main", "feature"]);
    repo.push("two", &[("a", &[5, 20]), ("b", &[5])]);
    let ws = repo.open(RangePart::SinceReview);
    // The part shows all there is of both files.
    assert_eq!(progress(&ws), (0, 2, vec![]));
    assert_eq!(mark(&ws, "a.txt", Reviewed), Complete);
    assert_eq!(mark(&ws, "b.txt", Reviewed), Complete);
}

/// What the version of GlintDiff before parts does to mark a file.
fn mark_as_an_older_version(ws: &ReviewWorkspace, path: &str, status: ReviewStatus) {
    let stat = view(ws, path).stat;
    ws.store
        .set_file_review(
            ws.session.id,
            path,
            status,
            stat.review_hash(),
            stat.new_oid.as_deref(),
            None,
        )
        .unwrap();
}

#[test]
fn an_older_version_that_marks_or_takes_back_is_noticed() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5])]);
    let ws = repo.open(RangePart::All);
    mark_as_an_older_version(&ws, "a.txt", Reviewed);
    mark_as_an_older_version(&ws, "b.txt", Reviewed);
    assert_eq!(progress(&ws).0, 2, "its marks count in all changes");

    repo.push("second", &[("a", &[5, 35])]);
    let since = repo.open(RangePart::SinceReview);
    assert_eq!(
        mark(&since, "a.txt", Reviewed),
        Complete,
        "and as what a part starts from"
    );
    // It takes the mark back, and with it what was kept for the part.
    let all = repo.open(RangePart::All);
    mark_as_an_older_version(&all, "a.txt", Unreviewed);
    let since = repo.open(RangePart::SinceReview);
    assert_eq!(entry(&since, "a.txt").status, DerivedStatus::Unreviewed);
    assert_eq!(mark(&since, "a.txt", Reviewed), ShownOnly);
    // A half mark goes with it too.
    mark_as_an_older_version(&all, "a.txt", Unreviewed);
    assert!(!entry(&since, "a.txt").shown_reviewed);
}

#[test]
fn a_record_without_a_blob_id_does_not_count_for_a_part() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5])]);
    let ws = repo.open(RangePart::All);
    let stat = view(&ws, "a.txt").stat;
    ws.store
        .set_file_review(
            ws.session.id,
            "a.txt",
            Reviewed,
            &stat.net_diff_hash,
            None,
            None,
        )
        .unwrap();
    assert_eq!(entry(&ws, "a.txt").status, DerivedStatus::Reviewed);
    publish(&ws);
    repo.push("second", &[("a", &[5, 35])]);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(mark(&ws, "a.txt", Reviewed), ShownOnly);
}

#[test]
fn a_window_at_an_old_head_does_not_reopen_its_review() {
    let repo = Repo::new();
    let first = repo.push("first", &[("a", &[5]), ("b", &[5])]);
    let old = repo.open(RangePart::All);
    mark(&old, "a.txt", Reviewed);
    mark(&old, "b.txt", Reviewed);
    repo.push("second", &[("a", &[5, 35])]);
    let new = repo.open(RangePart::SinceReview);
    mark(&new, "a.txt", Reviewed);
    mark(&new, "a.txt", Unreviewed);
    old.load_file_entries().unwrap();
    assert!(finished(&old, &first));
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(start(&ws).as_deref(), Some(first.as_str()));
}

#[test]
fn a_flag_is_taken_off_with_one_press() {
    for flag in [Flagged, Question] {
        let repo = Repo::new();
        repo.push("first", &[("a", &[5]), ("b", &[5])]);
        let ws = repo.open(RangePart::All);
        mark(&ws, "a.txt", flag);
        publish(&ws);
        repo.push("second", &[("a", &[5, 35])]);
        let ws = repo.open(RangePart::SinceReview);
        assert_eq!(mark(&ws, "a.txt", Reviewed), ShownOnly);
        let a = entry(&ws, "a.txt");
        assert_eq!(a.status, DerivedStatus::Unreviewed, "marked, not flagged");
        assert!(a.shown_reviewed);
        mark(&ws, "a.txt", flag);
        assert!(!entry(&ws, "a.txt").shown_reviewed);
        mark(&ws, "a.txt", Unreviewed);
        let a = entry(&ws, "a.txt");
        assert_eq!(
            (a.status, a.shown_reviewed),
            (DerivedStatus::Unreviewed, false)
        );
    }
}

#[test]
fn a_renamed_file_is_followed_from_the_name_it_had() {
    for (read, then_taken_back) in [(false, false), (true, false), (true, true)] {
        let at = format!("read {read}, taken back {then_taken_back}");
        let repo = Repo::new();
        repo.push("first", &[("a", &[5])]);
        let ws = repo.open(RangePart::All);
        if read {
            mark(&ws, "a.txt", Reviewed);
        }
        publish(&ws);
        repo.git(&["mv", "a.txt", "z.txt"]);
        let text = std::fs::read_to_string(repo.path.join("z.txt")).unwrap();
        repo.put(
            "z.txt",
            &text.replace("a 35: as it was", "a 35: another line"),
        );
        repo.commit("rename");
        if then_taken_back {
            let all = repo.open(RangePart::All);
            mark(&all, "z.txt", Reviewed);
            mark(&all, "z.txt", Unreviewed);
        }
        let ws = repo.open(RangePart::SinceReview);
        assert_eq!(paths(&ws), ["z.txt"], "{at}");
        let counts = read && !then_taken_back;
        let outcome = if counts { Complete } else { ShownOnly };
        assert_eq!(mark(&ws, "z.txt", Reviewed), outcome, "{at}");
        assert_eq!(progress(&ws).0, usize::from(counts), "{at}");
        mark(&ws, "z.txt", Unreviewed);
        assert_eq!(mark(&ws, "z.txt", Reviewed), outcome, "{at}: once more");
    }
}

#[test]
fn files_that_come_and_go_have_a_version_on_the_side_that_has_them() {
    // Deleted at the first head and brought back.
    for read in [false, true] {
        let repo = Repo::new();
        std::fs::remove_file(repo.path.join("c.txt")).unwrap();
        repo.commit("delete");
        let ws = repo.open(RangePart::All);
        if read {
            mark(&ws, "c.txt", Reviewed);
        }
        publish(&ws);
        repo.push("back", &[("c", &[7])]);
        let ws = repo.open(RangePart::SinceReview);
        let outcome = if read { Complete } else { ShownOnly };
        assert_eq!(mark(&ws, "c.txt", Reviewed), outcome, "read {read}");
    }
    // Added, removed, and added again as it was.
    let repo = Repo::new();
    repo.put("n.txt", "one\ntwo\n");
    repo.commit("add");
    publish(&repo.open(RangePart::All));
    std::fs::remove_file(repo.path.join("n.txt")).unwrap();
    repo.commit("remove");
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(mark(&ws, "n.txt", Reviewed), Complete);
    assert_eq!(entry(&ws, "n.txt").status, DerivedStatus::Reviewed);
    assert_eq!(progress(&ws), (0, 0, vec![]), "nothing of it is left");
    mark(&ws, "n.txt", Unreviewed);
    assert_eq!(entry(&ws, "n.txt").status, DerivedStatus::Unreviewed);
    mark(&ws, "n.txt", Reviewed);
    repo.put("n.txt", "one\ntwo\n");
    repo.commit("add again");
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(progress(&ws), (0, 1, vec!["n.txt".into()]));
}

#[test]
fn a_submodule_is_followed_by_its_commits() {
    let repo = Repo::new();
    let point = |commit: char| {
        let entry = format!("160000,{},lib", commit.to_string().repeat(40));
        repo.git(&["update-index", "--add", "--cacheinfo", &entry]);
        repo.git(&["commit", "-m", "point"]);
    };
    point('1');
    mark(&repo.open(RangePart::All), "lib", Reviewed);
    point('2');
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(entry(&ws, "lib").status, DerivedStatus::Stale);
    assert_eq!(mark(&ws, "lib", Reviewed), Complete);
    let all = repo.open(RangePart::All);
    assert_eq!(entry(&all, "lib").status, DerivedStatus::Reviewed);
    mark(&all, "lib", Unreviewed);
    publish(&all);
    point('3');
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(mark(&ws, "lib", Reviewed), ShownOnly);
}

#[test]
fn an_export_of_a_part_says_so_and_counts_the_whole_review() {
    use glintdiff_core::export::{ExportFormat, ExportOptions, ExportProgress, render_export};
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5]), ("c", &[5])]);
    publish(&repo.open(RangePart::All));
    repo.push("second", &[("a", &[5, 35])]);
    let export = |ws: &ReviewWorkspace, format| {
        let (entries, summary) = list(ws);
        let files: Vec<_> = entries.iter().map(|e| (&e.stat, e.status)).collect();
        let options = ExportOptions {
            format,
            progress: Some(ExportProgress::of(
                &ws.target,
                &ws.context,
                &summary,
                &entries,
            )),
            ..ExportOptions::default()
        };
        let external = ws.load_cached_external_context().unwrap();
        render_export(&ws.context, &files, &[], &external, &options).unwrap()
    };
    let ws = repo.open(RangePart::SinceReview);
    mark(&ws, "a.txt", Reviewed);
    let markdown = export(&ws, ExportFormat::Markdown);
    for said in [
        "- **Part:** Only what changed since your last review",
        "Not reviewed outside of this: a.txt, b.txt and c.txt.",
        "- **Progress:** 0/3 reviewed",
        "- **Reviewed in this part only:** `a.txt`",
    ] {
        assert!(markdown.contains(said), "{said}\n{markdown}");
    }
    let json: serde_json::Value = serde_json::from_str(&export(&ws, ExportFormat::Json)).unwrap();
    let progress = &json["progress"];
    assert_eq!(progress["total_files"], 3);
    assert_eq!(progress["reviewed_files"], 0);
    assert_eq!(progress["reviewed_in_this_part"][0], "a.txt");
    assert!(progress["part"].as_str().unwrap().contains("since your"));

    let all = repo.open(RangePart::All);
    assert!(!export(&all, ExportFormat::Markdown).contains("**Part:**"));
    let json: serde_json::Value = serde_json::from_str(&export(&all, ExportFormat::Json)).unwrap();
    assert!(json["progress"]["part"].is_null());
}

#[test]
fn a_line_under_the_old_name_of_a_file_is_refused_in_words_that_fit() {
    use glintdiff_core::store::DiffSide;
    let repo = Repo::new();
    repo.push("first", &[("a", &[5])]);
    publish(&repo.open(RangePart::All));
    // Written anew, so what is new shows a file that went away and one that came.
    std::fs::remove_file(repo.path.join("a.txt")).unwrap();
    repo.put("z.txt", "nothing\nof the\nold text\n");
    repo.put("n.txt", "for a moment\n");
    repo.commit("away");
    publish(&repo.open(RangePart::All));
    std::fs::remove_file(repo.path.join("n.txt")).unwrap();
    repo.commit("gone again");
    let ws = repo.open(RangePart::SinceReview);
    let row = entry(&ws, "n.txt").stat;
    let refused = ws
        .context
        .part
        .new_line_comment_refusal(DiffSide::Old, ws.context.head_oid.as_deref(), Some(&row))
        .unwrap();
    assert!(
        refused.contains("do not list a file of this name"),
        "{refused}"
    );
}

// ---- Random sequences against a plain model ------------------------------------------------
//
// The model remembers, place by place, which lines were on screen when something was marked,
// and forgets them when that is taken back. It knows nothing of versions, hashes or records. A
// file may count as reviewed only when each line all changes show of it was on screen in a mark
// that still stands.

/// A small generator with a fixed sequence per seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % sides
    }
}

const PLACES: usize = 4;
const FILES: [&str; 2] = ["a.txt", "b.txt"];
/// What each place of a file says.
type Text = [usize; PLACES];

fn write_text(text: &Text, unique: bool) -> String {
    let mut out = String::new();
    for (place, value) in text.iter().enumerate() {
        for line in 0..8 {
            out.push_str(&format!("place {place}, line {line}\n"));
        }
        match unique {
            true => out.push_str(&format!("setting {place} = {value}\n")),
            // The same edit can be made at every place.
            false => out.push_str(&format!("setting = {value}\n")),
        }
    }
    out.push_str("the end\n");
    out
}

/// What was on screen when a file or a hunk was marked: the lines at some of its places.
#[derive(Clone, Debug)]
struct Seen {
    old: Text,
    new: Text,
    places: Vec<usize>,
}

struct Model {
    /// The commits of the branch: what both files say in each.
    commits: Vec<(String, [Text; 2])>,
    base: [Text; 2],
    seen: [Vec<Seen>; 2],
    /// Whether the file was only ever marked and changed since the last head that was
    /// reviewed whole: a mark in what is new since then has to complete it.
    straight: [bool; 2],
}

fn changed(old: &Text, new: &Text) -> Vec<usize> {
    (0..PLACES).filter(|&p| old[p] != new[p]).collect()
}

/// Returns how often a mark in what is new completed a file that had been read up to there.
fn random_sequence(seed: u64, unique: bool) -> usize {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut log: Vec<String> = Vec::new();
    let repo = Repo::new();
    let put = |texts: &[Text; 2]| {
        for (name, text) in FILES.iter().zip(texts) {
            repo.put(name, &write_text(text, unique));
        }
    };
    repo.git(&["checkout", "main"]);
    let first = [[0; PLACES]; 2];
    put(&first);
    repo.commit("the base");
    repo.git(&["checkout", "-B", "feature"]);
    let mut model = Model {
        commits: Vec::new(),
        base: first,
        seen: [Vec::new(), Vec::new()],
        straight: [true, true],
    };
    let mut head = first;
    let push = |model: &mut Model, head: &mut [Text; 2], dice: &mut Dice| {
        for _ in 0..=dice.roll(2) {
            head[dice.roll(2)][dice.roll(PLACES)] = dice.roll(3);
        }
        put(head);
        let id = repo.commit("push");
        model.commits.push((id, *head));
    };
    push(&mut model, &mut head, &mut dice);

    let mut ws = repo.open(RangePart::All);
    let mut whole_at_start = false;
    let mut completed_in_a_part = 0;
    for step in 0..26 {
        let action = dice.roll(20);
        match action {
            0..=3 => {
                push(&mut model, &mut head, &mut dice);
                log.push(format!("push {head:?}"));
            }
            4 if unique => {
                // The base changes one place and is merged, whole or without that change.
                let (file, place) = (dice.roll(2), dice.roll(PLACES));
                let mut base = model.base;
                base[file][place] = 3 + dice.roll(2);
                let left_out = dice.roll(3) == 0;
                if head[file][place] == model.base[file][place] && !left_out {
                    head[file][place] = base[file][place];
                }
                repo.git(&["checkout", "main"]);
                put(&base);
                repo.commit("the base moves");
                repo.git(&["checkout", "feature"]);
                repo.git(&["merge", "--no-commit", "--no-ff", "-s", "ours", "main"]);
                put(&head);
                let id = repo.commit("merge");
                model.base = base;
                model.commits.push((id, head));
                model.straight = [false; 2];
                log.push(format!("merge {base:?} into {head:?}, left out {left_out}"));
            }
            5 if unique && model.commits.len() > 1 => {
                // The base takes over the branch up to one of its last commits.
                let taken = model.commits.len() - 1 - dice.roll(2);
                let (id, text) = model.commits[taken].clone();
                repo.git(&["branch", "-f", "main", &id]);
                model.commits.drain(..taken);
                model.base = text;
                model.straight = [false; 2];
                log.push(format!("the base takes over {text:?}"));
            }
            6 => {
                let summary = list(&ws).1;
                whole_at_start &= summary.reviewed_files == summary.total_files;
                publish(&ws);
                log.push("publish".into());
            }
            _ => {}
        }
        if action < 6 || action.is_multiple_of(3) {
            let part = match dice.roll(3) {
                0 => RangePart::All,
                _ => RangePart::SinceReview,
            };
            ws = repo.open(part.clone());
            log.push(format!("open {part:?}"));
        }
        let at = |log: &[String]| format!("seed {seed}, step {step}:\n{}", log.join("\n"));

        // What the review shows: the texts of the two commits it compares.
        let text_of = |id: Option<&str>| {
            let found = model.commits.iter().find(|(c, _)| Some(c.as_str()) == id);
            found.map(|(_, text)| *text)
        };
        let since = start(&ws);
        let new = text_of(ws.context.head_oid.as_deref()).unwrap();
        let old = match &since {
            // A commit the base has taken over: what it said is asked of Git.
            Some(id) => text_of(Some(id)).unwrap_or_else(|| read_texts(&repo, id)),
            None => model.base,
        };
        let entries = list(&ws).0;
        for (file, name) in FILES.iter().enumerate() {
            let whole = changed(&model.base[file], &new[file]);
            let row = entries.iter().find(|e| e.stat.path == *name);
            // Marks and takes back what is shown of the file, whole or one hunk of it.
            if let Some(row) = row
                && dice.roll(5) < 3
            {
                let places = changed(&old[file], &new[file]);
                let shown = view(&ws, name);
                let by_hunk = dice.roll(3) == 0 && (unique || since.is_some());
                let to = match dice.roll(8) {
                    0 => Unreviewed,
                    1 if row.is_read() => Unreviewed,
                    2 if !by_hunk => Flagged,
                    _ => Reviewed,
                };
                let hunk = dice.roll(shown.diff.hunks.len());
                let touched: Vec<usize> = match by_hunk {
                    // The places are too far from each other to share a hunk.
                    true => vec![places[hunk]],
                    false => places.clone(),
                };
                let outcome = match by_hunk {
                    true => ws.mark_shown_hunk(&shown.change(), hunk, to),
                    false => ws.mark_shown_file(&shown.change(), to),
                };
                let outcome = outcome.unwrap();
                log.push(format!("{to:?} {name} {touched:?} -> {outcome:?}"));
                let seen = &mut model.seen[file];
                if to == Reviewed {
                    seen.push(Seen {
                        old: old[file],
                        new: new[file],
                        places: touched,
                    });
                    if !by_hunk && since.is_some() && whole_at_start && model.straight[file] {
                        assert_eq!(outcome, Complete, "{}", at(&log));
                        completed_in_a_part += 1;
                    }
                    if !by_hunk {
                        let complete = outcome == Complete;
                        assert!(complete || since.is_some(), "{}", at(&log));
                        let row = entry(&ws, name);
                        let reviewed = row.status == DerivedStatus::Reviewed;
                        assert_eq!(reviewed, complete, "{name}. {}", at(&log));
                        assert!(row.is_read(), "{name}. {}", at(&log));
                    }
                } else {
                    model.straight[file] = false;
                    if since.is_none() && !by_hunk {
                        seen.clear();
                    } else {
                        // In a part: what was marked of this version. A hunk in all changes:
                        // that place, whenever it was marked.
                        for s in seen.iter_mut() {
                            if since.is_none() || s.new == new[file] {
                                s.places.retain(|p| !touched.contains(p));
                            }
                        }
                    }
                }
            }

            // The state it has now, in the list as it is after the mark.
            let all = repo.open(RangePart::All);
            let status = |ws: &ReviewWorkspace| {
                let (entries, _) = ws.load_change_list().unwrap();
                let row = entries.into_iter().find(|e| e.stat.path == *name);
                row.map(|row| row.status)
            };
            if all.context.head_oid == ws.context.head_oid {
                let was_on_screen = |place: usize| {
                    let seen = &model.seen[file];
                    let new_line = seen
                        .iter()
                        .any(|s| s.places.contains(&place) && s.new[place] == new[file][place]);
                    let old_line = seen.iter().any(|s| {
                        s.places.contains(&place) && s.old[place] == model.base[file][place]
                    });
                    new_line && old_line
                };
                let read = whole.iter().all(|&place| was_on_screen(place));
                let now = status(&all);
                if now == Some(DerivedStatus::Reviewed) {
                    assert!(read, "{name} was not read whole. {}", at(&log));
                }
                if let (Some(now), true) = (now, row.is_some() && since.is_some()) {
                    assert_eq!(status(&ws), Some(now), "{name} in the part. {}", at(&log));
                }
            }
        }
        // What is left outside of a part is named, unless all of it is on screen here.
        if since.is_some() {
            let (entries, summary) = list(&ws);
            for (file, name) in FILES.iter().enumerate() {
                let whole = changed(&model.base[file], &new[file]);
                let here = changed(&old[file], &new[file]);
                let row = entries.iter().find(|e| e.stat.path == *name);
                let reviewed = row.is_some_and(|e| e.status == DerivedStatus::Reviewed);
                let unseen = whole.iter().any(|p| {
                    !here.contains(p)
                        && !model.seen[file]
                            .iter()
                            .any(|s| s.places.contains(p) && s.new[*p] == new[file][*p])
                });
                if unseen {
                    assert!(!reviewed, "{name}. {}", at(&log));
                    let named = summary.elsewhere.names.iter().any(|n| n == name);
                    assert!(named, "{name} is not named. {}", at(&log));
                }
            }
        }
        let summary = list(&ws).1;
        if summary.reviewed_files == summary.total_files && summary.total_files > 0 {
            // The head is reviewed whole: what is new counts from here on.
            whole_at_start = true;
            model.straight = [true; 2];
        }
    }
    completed_in_a_part
}

/// What both files say in the commit `id`.
fn read_texts(repo: &Repo, id: &str) -> [Text; 2] {
    FILES.map(|name| {
        let text = repo.git(&["show", &format!("{id}:{name}")]);
        let mut out = [0; PLACES];
        let values = text.lines().filter(|line| line.starts_with("setting"));
        for (place, line) in values.enumerate() {
            out[place] = line.rsplit(' ').next().unwrap().parse().unwrap();
        }
        out
    })
}

#[test]
fn random_sequences_never_count_what_was_not_shown() {
    let completed: usize = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..4u64)
            .map(|part| {
                scope.spawn(move || {
                    let seeds = (1..=24).filter(|seed| seed % 4 == part);
                    seeds
                        .map(|seed| random_sequence(seed, seed % 3 != 0))
                        .sum::<usize>()
                })
            })
            .collect();
        runs.into_iter().map(|run| run.join().unwrap()).sum()
    });
    assert!(completed > 10, "only {completed} files completed in a part");
}
