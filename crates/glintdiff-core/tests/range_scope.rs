//! Showing a part of a range (a pull request, a comparison): what changed since the head last
//! reviewed, and one of its commits. The repository plays the pull request's author: new
//! commits on the branch, and history that is rewritten under the reviewer.

use std::path::{Path, PathBuf};
use std::process::Command;

use glintdiff_core::blame::{BlameRequest, blame_file};
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::references::LinkResolver;
use glintdiff_core::review_scope::{RangePart, ResolvedPart, scope_name, scope_note, scopes};
use glintdiff_core::store::{AnchorKind, DerivedStatus, DiffSide, NewComment, ReviewStatus};
use glintdiff_core::{FocusedFileView, ReviewWorkspace};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn lines(name: &str, edit: &[(usize, &str)]) -> String {
    (1..=40)
        .map(|i| {
            let text = edit
                .iter()
                .find(|(at, _)| *at == i)
                .map_or("as it was", |(_, text)| text);
            format!("{name} {i}: {text}\n")
        })
        .collect()
}

/// `main` with three files, and the branch `feature` that changes two of them.
struct Repo {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        git(&path, &["init", "-b", "main"]);
        git(&path, &["config", "core.autocrlf", "false"]);
        let repo = Self { _dir: dir, path };
        for name in ["a", "b", "base"] {
            repo.write(name, &[]);
        }
        repo.commit("base");
        git(&repo.path, &["checkout", "-b", "feature"]);
        repo.write("a", &[(5, "first")]);
        repo.write("b", &[(5, "first")]);
        repo.commit("change a and b");
        repo
    }

    fn write(&self, name: &str, edit: &[(usize, &str)]) {
        std::fs::write(self.path.join(format!("{name}.txt")), lines(name, edit)).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        git(&self.path, &["add", "."]);
        git(&self.path, &["commit", "-m", message]);
        git(&self.path, &["rev-parse", "HEAD"])
    }

    fn open(&self, part: RangePart) -> ReviewWorkspace {
        let target = DiffTarget::Range {
            base: "main".into(),
            head: "feature".into(),
            name: None,
            part,
        };
        ReviewWorkspace::open(&self.path, None, target).unwrap()
    }
}

fn paths(ws: &ReviewWorkspace) -> Vec<String> {
    let (entries, _) = ws.load_file_entries().unwrap();
    entries.into_iter().map(|e| e.stat.path).collect()
}

fn status(ws: &ReviewWorkspace, path: &str) -> DerivedStatus {
    let (entries, _) = ws.load_change_list().unwrap();
    entries
        .iter()
        .find(|e| e.stat.path == path)
        .unwrap_or_else(|| panic!("{path} is not listed"))
        .status
}

fn view(ws: &ReviewWorkspace, path: &str) -> FocusedFileView {
    let (entries, _) = ws.load_change_list().unwrap();
    let entry = entries.iter().find(|e| e.stat.path == path).unwrap();
    ws.load_focused_file(&entry.stat, &DiffOptions::default(), false)
        .unwrap()
}

fn mark(ws: &ReviewWorkspace, path: &str, status: ReviewStatus) {
    let view = view(ws, path);
    ws.mark_shown_file(&view.change(), status).unwrap();
}

/// Marks every file and lists again, as both frontends do after a mark.
fn review_all(ws: &ReviewWorkspace) {
    for path in paths(ws) {
        mark(ws, &path, ReviewStatus::Reviewed);
    }
    ws.load_change_list().unwrap();
}

fn publish(ws: &ReviewWorkspace) {
    let head = ws.context.head_oid.clone().unwrap();
    ws.store
        .note_head_finished(
            ws.session.id,
            &head,
            ws.context.merge_base_oid.as_deref(),
            true,
        )
        .unwrap();
}

/// The head the part shown starts from.
fn starts_at(ws: &ReviewWorkspace) -> Option<String> {
    match &ws.context.part {
        ResolvedPart::Since { head, .. } => Some(head.clone()),
        _ => None,
    }
}

#[test]
fn new_commits_since_the_last_review_are_all_that_is_shown() {
    let repo = Repo::new();
    let ws = repo.open(RangePart::All);
    let reviewed = ws.context.head_oid.clone().unwrap();
    review_all(&ws);

    repo.write("b", &[(5, "first"), (30, "second")]);
    repo.write("c", &[(1, "new")]);
    repo.commit("more");

    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(starts_at(&ws), Some(reviewed));
    assert_eq!(paths(&ws), ["b.txt", "c.txt"]);
    let b = view(&ws, "b.txt");
    assert_eq!((b.stat.additions, b.stat.deletions), (1, 1));
    assert_eq!(b.diff.hunks.len(), 1, "only the second change of b");
    assert_eq!(b.file_status, DerivedStatus::Stale);
    // The whole is as it was, in the same review.
    let all = repo.open(RangePart::All);
    assert_eq!(all.session.id, ws.session.id);
    assert_eq!(paths(&all), ["a.txt", "b.txt", "c.txt"]);
    assert_eq!(view(&all, "b.txt").diff.hunks.len(), 2);
}

#[test]
fn a_mark_in_what_is_new_counts_for_the_whole_file_in_every_part() {
    let repo = Repo::new();
    review_all(&repo.open(RangePart::All));
    repo.write("b", &[(5, "first"), (30, "second")]);
    repo.commit("more");

    let since = repo.open(RangePart::SinceReview);
    mark(&since, "b.txt", ReviewStatus::Reviewed);
    assert_eq!(status(&since, "b.txt"), DerivedStatus::Reviewed);
    let all = repo.open(RangePart::All);
    assert_eq!(status(&all, "b.txt"), DerivedStatus::Reviewed);
    let b = view(&all, "b.txt");
    assert_eq!(b.hunk_statuses, [DerivedStatus::Reviewed; 2]);
    assert_eq!(b.hunk_progress.reviewed_hunks, 2);

    // And the other way round.
    mark(&all, "b.txt", ReviewStatus::Unreviewed);
    assert_eq!(status(&since, "b.txt"), DerivedStatus::Unreviewed);

    // A mark taken back in all changes is gone with what it was built on: what is new does not
    // complete the file any more.
    mark(&since, "b.txt", ReviewStatus::Reviewed);
    assert_eq!(status(&all, "b.txt"), DerivedStatus::Unreviewed);

    // Marking everything does not empty the list the reviewer is in: the last review it is
    // compared with is still the earlier one.
    review_all(&all);
    let since = repo.open(RangePart::SinceReview);
    assert_eq!(paths(&since), ["b.txt"]);
    // From the next head on it is the last review.
    repo.write("a", &[(5, "third")]);
    repo.commit("third");
    assert_eq!(paths(&repo.open(RangePart::SinceReview)), ["a.txt"]);
}

#[test]
fn the_hunks_of_a_part_complete_a_file_only_when_the_rest_was_reviewed() {
    let repo = Repo::new();
    let ws = repo.open(RangePart::All);
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    publish(&ws);
    repo.write("a", &[(5, "first"), (30, "second")]);
    repo.write("b", &[(5, "first"), (30, "second")]);
    repo.commit("more");

    let since = repo.open(RangePart::SinceReview);
    for path in ["a.txt", "b.txt"] {
        let view = view(&since, path);
        since
            .mark_shown_hunk(&view.change(), 0, ReviewStatus::Reviewed)
            .unwrap();
    }
    assert_eq!(status(&since, "a.txt"), DerivedStatus::Reviewed);
    // The first change of b was never marked, and is not shown here.
    assert_eq!(status(&since, "b.txt"), DerivedStatus::Unreviewed);
    assert_eq!(
        view(&since, "b.txt").hunk_statuses,
        [DerivedStatus::Reviewed]
    );
}

#[test]
fn a_force_push_is_compared_with_the_old_head_and_leaves_the_base_out() {
    let repo = Repo::new();
    let ws = repo.open(RangePart::All);
    let reviewed = ws.context.head_oid.clone().unwrap();
    publish(&ws);

    // The base moves on, and the branch is written anew on top of it.
    git(&repo.path, &["checkout", "main"]);
    repo.write("base", &[(9, "moved on")]);
    repo.commit("base moves");
    git(&repo.path, &["checkout", "-B", "feature", "main"]);
    repo.write("a", &[(5, "first")]);
    repo.write("b", &[(5, "rewritten")]);
    repo.commit("the branch again");

    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(starts_at(&ws), Some(reviewed));
    assert_eq!(
        paths(&ws),
        ["b.txt"],
        "a is as it was reviewed, and base.txt is no change of the branch"
    );
    let b = view(&ws, "b.txt");
    assert!(b.blobs.old_text.contains("b 5: first"));
    assert!(b.blobs.new_text.contains("b 5: rewritten"));
}

#[test]
fn a_file_the_branch_no_longer_changes_is_part_of_what_is_new() {
    let repo = Repo::new();
    publish(&repo.open(RangePart::All));
    repo.write("a", &[]);
    repo.commit("take a back");
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(paths(&ws), ["a.txt"]);
    assert!(view(&ws, "a.txt").stat.whole.is_none());
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    assert_eq!(status(&ws, "a.txt"), DerivedStatus::Reviewed);
    assert_eq!(paths(&repo.open(RangePart::All)), ["b.txt"]);
}

#[test]
fn a_reviewed_commit_that_is_gone_shows_all_changes_and_says_so() {
    let repo = Repo::new();
    let ws = repo.open(RangePart::All);
    let reviewed = ws.context.head_oid.clone().unwrap();
    publish(&ws);
    drop(ws);

    git(&repo.path, &["checkout", "-B", "feature", "main"]);
    repo.write("a", &[(5, "again")]);
    repo.write("b", &[(5, "again")]);
    repo.commit("pushed over it");
    git(&repo.path, &["reflog", "expire", "--expire=now", "--all"]);
    git(&repo.path, &["gc", "--prune=now", "-q"]);

    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(
        ws.context.part,
        ResolvedPart::SinceGone {
            head: reviewed.clone()
        }
    );
    assert!(ws.context.part.shows_all());
    assert_eq!(paths(&ws), ["a.txt", "b.txt"]);
    let note = scope_note(&ws.target, &ws.context, &ws.load_change_list().unwrap().1).unwrap();
    assert!(
        note.contains(&reviewed[..8]) && note.contains("force push") && note.contains("All"),
        "{note}"
    );
    // Marks work as in all changes, because that is what is shown.
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    assert_eq!(status(&ws, "a.txt"), DerivedStatus::Reviewed);
}

#[test]
fn without_an_earlier_review_all_changes_are_shown() {
    let repo = Repo::new();
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(ws.context.part, ResolvedPart::SinceNothing);
    assert_eq!(paths(&ws), ["a.txt", "b.txt"]);
    // The review that is going on is no earlier one, also when every file is marked.
    review_all(&ws);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(ws.context.part, ResolvedPart::SinceNothing);
    assert_eq!(paths(&ws), ["a.txt", "b.txt"]);
}

#[test]
fn a_published_review_of_the_current_head_leaves_nothing_new() {
    let repo = Repo::new();
    publish(&repo.open(RangePart::All));
    let ws = repo.open(RangePart::SinceReview);
    assert!(paths(&ws).is_empty());
    let note = scope_note(&ws.target, &ws.context, &ws.load_change_list().unwrap().1).unwrap();
    assert!(note.starts_with("Nothing has changed"), "{note}");
}

#[test]
fn a_review_that_was_left_halfway_starts_at_the_first_head_worked_on() {
    let repo = Repo::new();
    let ws = repo.open(RangePart::All);
    let first = ws.context.head_oid.clone().unwrap();
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    repo.write("b", &[(5, "first"), (30, "second")]);
    repo.commit("more");
    // Another file is marked at the second head. What changed in b before it was not read.
    mark(&repo.open(RangePart::All), "a.txt", ReviewStatus::Reviewed);
    repo.write("a", &[(5, "third")]);
    repo.commit("third");
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(starts_at(&ws), Some(first));
    assert_eq!(paths(&ws), ["a.txt", "b.txt"]);
}

#[test]
fn one_commit_is_shown_alone_and_takes_no_marks() {
    let repo = Repo::new();
    repo.write("b", &[(5, "first"), (30, "second")]);
    let second = repo.commit("more of b");
    repo.write("b", &[(5, "first"), (30, "third")]);
    let third = repo.commit("b again");

    let ws = repo.open(RangePart::Commit {
        rev: second[..9].into(),
    });
    assert_eq!(paths(&ws), ["b.txt"]);
    let b = view(&ws, "b.txt");
    assert!(b.blobs.new_text.contains("b 30: second"));
    let err = ws
        .mark_shown_file(&b.change(), ReviewStatus::Reviewed)
        .unwrap_err();
    assert!(err.to_string().contains("Show all changes"), "{err}");
    assert!(
        ws.mark_shown_hunk(&b.change(), 0, ReviewStatus::Reviewed)
            .is_err()
    );
    // The file the reader opens is the commit's too.
    let source = ws.load_source_file("b.txt", false).unwrap();
    assert!(source.blob.text.contains("b 30: second"));

    // Only the newest commit has the lines a comment can be published on.
    let part = &ws.context.part;
    let head = ws.context.head_oid.as_deref();
    assert!(part.comment_refusal(DiffSide::New, head).is_some());
    let newest = repo.open(RangePart::Commit { rev: third });
    let part = &newest.context.part;
    assert_eq!(part.comment_refusal(DiffSide::New, head), None);
    assert!(part.comment_refusal(DiffSide::Old, head).is_some());
}

#[test]
fn a_commit_that_is_not_of_the_branch_any_more_shows_all_changes() {
    let repo = Repo::new();
    let old = git(&repo.path, &["rev-parse", "HEAD"]);
    git(&repo.path, &["commit", "--amend", "-m", "written anew"]);
    let ws = repo.open(RangePart::Commit { rev: old });
    assert!(matches!(ws.context.part, ResolvedPart::CommitGone { .. }));
    assert_eq!(paths(&ws), ["a.txt", "b.txt"]);
    // A commit of the base is none of the branch's either.
    let base = git(&repo.path, &["rev-parse", "main"]);
    let ws = repo.open(RangePart::Commit { rev: base });
    assert!(ws.context.part.fell_back());
}

#[test]
fn comments_are_shown_only_on_the_lines_they_were_written_on() {
    let repo = Repo::new();
    let ws = repo.open(RangePart::All);
    let add = |side, line| {
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some("b.txt".into()),
                anchor_kind: AnchorKind::Line,
                side,
                start_line: Some(line),
                end_line: Some(line),
                hunk_hash: None,
                label: "nit".into(),
                blocking: false,
                body: format!("on line {line}"),
                snippet: None,
            })
            .unwrap()
    };
    add(DiffSide::Old, 5);
    add(DiffSide::New, 30);
    publish(&ws);
    repo.write("b", &[(5, "first"), (30, "second")]);
    repo.commit("more");

    let bodies = |part| {
        let ws = repo.open(part);
        let view = view(&ws, "b.txt");
        view.comments
            .into_iter()
            .map(|c| c.body)
            .collect::<Vec<_>>()
    };
    assert_eq!(bodies(RangePart::All), ["on line 5", "on line 30"]);
    // The old side here is the head reviewed last, not the base the comment is on.
    assert_eq!(bodies(RangePart::SinceReview), ["on line 30"]);
}

#[test]
fn both_kinds_of_review_list_the_parts_that_can_be_shown() {
    let repo = Repo::new();
    repo.write("b", &[(5, "again")]);
    repo.commit("b again");
    let ws = repo.open(RangePart::SinceReview);
    let offered = scopes(&ws.target, &ws.context, 1);
    let labels: Vec<&str> = offered.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(
        labels,
        ["All changes", "Since your last review", "b again"],
        "the newest commit first, and no more than asked for"
    );
    for scope in &offered {
        assert!(scope.target.same_review(&ws.target), "{}", scope.label);
        assert_eq!(scope_name(&scope.target, &ws.context), scope.label);
    }
    assert_eq!(offered[1].target, ws.target);

    let ws = ReviewWorkspace::open(&repo.path, Some("main"), DiffTarget::default()).unwrap();
    let labels: Vec<String> = scopes(&ws.target, &ws.context, 0)
        .into_iter()
        .map(|s| s.label)
        .collect();
    assert_eq!(
        labels,
        [
            "All changes",
            "Since your last review",
            "Uncommitted",
            "Committed"
        ]
    );
    assert_eq!(
        scope_note(&ws.target, &ws.context, &ws.load_change_list().unwrap().1),
        None
    );
}

/// What a commit changed and which name a file had before it are facts about that commit. The part
/// of the review that is shown changes neither.
#[test]
fn a_commit_and_a_blame_read_the_same_in_every_part() {
    let repo = Repo::new();
    std::fs::remove_file(repo.path.join("a.txt")).unwrap();
    let text = lines("a", &[(5, "first"), (9, "with the new name")]);
    std::fs::write(repo.path.join("renamed.txt"), text).unwrap();
    let renamed = repo.commit("rename a");
    repo.write("b", &[(5, "first"), (30, "last")]);
    let last = repo.commit("more of b");

    let whole = repo.open(RangePart::All);
    publish(&whole);
    let links = LinkResolver::default();
    let files_of = |ws: &ReviewWorkspace| -> Vec<String> {
        let detail = ws.commit_detail(&renamed, &links).unwrap();
        detail.files.into_iter().map(|file| file.path).collect()
    };
    let name_before = |ws: &ReviewWorkspace| {
        let request = BlameRequest::around("renamed.txt", 9);
        let blamed = blame_file(&ws.git, &ws.context, &ws.target, &request, 1_800_000_000);
        let file = blamed.unwrap();
        let commit = file.at(9).unwrap().commit.clone().unwrap();
        assert_eq!(commit.oid, renamed);
        commit.path_at_commit
    };
    for part in [
        RangePart::All,
        RangePart::SinceReview,
        RangePart::Commit { rev: last },
    ] {
        let ws = repo.open(part.clone());
        assert_eq!(files_of(&ws), ["renamed.txt"], "{part:?}");
        assert_eq!(name_before(&ws).as_deref(), Some("a.txt"), "{part:?}");
    }
}
