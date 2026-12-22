//! What a mark means in each part of a pull request: it covers only what was on screen. A file
//! is complete when its whole change was shown, or when the version the part starts from was
//! reviewed and the rest was shown. What was never read is offered again or named.

use std::path::{Path, PathBuf};
use std::process::Command;

use glintdiff_core::comment_labels::LabelSet;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::providers::{
    ReviewVerdict, build_publish_request_from_comments, outside_sentence,
};
use glintdiff_core::review_scope::{MarkOutcome, RangePart, ResolvedPart, scope_note};
use glintdiff_core::store::{AnchorKind, DerivedStatus, DiffSide, NewComment, ReviewStatus};
use glintdiff_core::{FocusedFileView, ReviewProgressSummary, ReviewWorkspace, ReviewedFileEntry};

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
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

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
        repo.push("base", &[("a", &[]), ("b", &[]), ("c", &[])]);
        git(&repo.path, &["checkout", "-b", "feature"]);
        repo
    }

    /// Commits `files`, each 40 lines with the numbered ones changed.
    fn push(&self, message: &str, files: &[(&str, &[usize])]) -> String {
        for (name, changed) in files {
            let text: String = (1..=40)
                .map(|i| match changed.contains(&i) {
                    true => format!("{name} {i}: changed\n"),
                    false => format!("{name} {i}: as it was\n"),
                })
                .collect();
            std::fs::write(self.path.join(format!("{name}.txt")), text).unwrap();
        }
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

fn list(ws: &ReviewWorkspace) -> (Vec<ReviewedFileEntry>, ReviewProgressSummary) {
    ws.load_change_list().unwrap()
}

fn paths(ws: &ReviewWorkspace) -> Vec<String> {
    list(ws).0.into_iter().map(|e| e.stat.path).collect()
}

fn entry(ws: &ReviewWorkspace, path: &str) -> ReviewedFileEntry {
    let found = list(ws).0.into_iter().find(|e| e.stat.path == path);
    found.unwrap_or_else(|| panic!("{path} is not listed"))
}

fn view(ws: &ReviewWorkspace, path: &str) -> FocusedFileView {
    let stat = entry(ws, path).stat;
    ws.load_focused_file(&stat, &DiffOptions::default(), false)
        .unwrap()
}

fn mark(ws: &ReviewWorkspace, path: &str, status: ReviewStatus) -> MarkOutcome {
    let done = ws.mark_shown_file(&view(ws, path).change(), status);
    list(ws);
    done.unwrap()
}

fn publish(ws: &ReviewWorkspace) {
    let head = ws.context.head_oid.clone().unwrap();
    ws.store
        .note_head_finished(ws.session.id, &head, true)
        .unwrap();
}

/// A comment on line 5 of `path`.
fn comment(ws: &ReviewWorkspace, path: &str) {
    ws.store
        .add_comment(&NewComment {
            session_id: ws.session.id,
            path: Some(path.to_string()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(5),
            end_line: Some(5),
            hunk_hash: None,
            label: "comment".into(),
            blocking: false,
            body: format!("about {path}"),
            snippet: None,
        })
        .unwrap();
}

fn start(ws: &ReviewWorkspace) -> Option<String> {
    match &ws.context.part {
        ResolvedPart::Since { head } => Some(head.clone()),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shown {
    All,
    Commit,
    Since,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Was {
    Reviewed,
    Never,
    OutOfDate,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    File,
    Hunk,
}

#[test]
fn a_mark_covers_what_was_shown_and_the_next_push_offers_the_rest() {
    for shown in [Shown::All, Shown::Commit, Shown::Since] {
        for was in [Was::Reviewed, Was::Never, Was::OutOfDate] {
            for by in [By::File, By::Hunk] {
                case(shown, was, by);
            }
        }
    }
}

fn case(shown: Shown, was: Was, by: By) {
    let at = format!("{shown:?} / {was:?} / {by:?}");
    let repo = Repo::new();
    // The state a.txt is in when a review is published from the first head.
    if was == Was::OutOfDate {
        repo.push("before", &[("a", &[20]), ("b", &[5])]);
        let ws = repo.open(RangePart::All);
        mark(&ws, "a.txt", ReviewStatus::Reviewed);
        mark(&ws, "b.txt", ReviewStatus::Reviewed);
        repo.push("first", &[("a", &[5, 20])]);
    } else {
        repo.push("first", &[("a", &[5]), ("b", &[5])]);
        let ws = repo.open(RangePart::All);
        mark(&ws, "b.txt", ReviewStatus::Reviewed);
        if was == Was::Reviewed {
            mark(&ws, "a.txt", ReviewStatus::Reviewed);
        }
    }
    let ws = repo.open(RangePart::All);
    let first = ws.context.head_oid.clone().unwrap();
    publish(&ws);

    let earlier: &[usize] = if was == Was::OutOfDate {
        &[5, 20]
    } else {
        &[5]
    };
    let changed: Vec<usize> = earlier.iter().copied().chain([35]).collect();
    let second = repo.push("second", &[("a", &changed)]);

    let ws = repo.open(match shown {
        Shown::All => RangePart::All,
        Shown::Commit => RangePart::Commit {
            rev: second.clone(),
        },
        Shown::Since => RangePart::SinceReview,
    });
    let a = view(&ws, "a.txt");
    let marked = match by {
        By::File => ws.mark_shown_file(&a.change(), ReviewStatus::Reviewed),
        By::Hunk => (0..a.diff.hunks.len())
            .map(|hunk| ws.mark_shown_hunk(&a.change(), hunk, ReviewStatus::Reviewed))
            .last()
            .unwrap(),
    };
    let complete = shown == Shown::All || (shown == Shown::Since && was == Was::Reviewed);
    match (shown, complete) {
        (Shown::Commit, _) => assert!(marked.is_err(), "{at}"),
        (_, true) => assert_eq!(marked.unwrap(), MarkOutcome::Complete, "{at}"),
        (_, false) => assert_eq!(marked.unwrap(), MarkOutcome::ShownOnly, "{at}"),
    }

    // The part that is shown counts the whole pull request, and names what it does not show.
    let (entries, summary) = list(&ws);
    assert_eq!(
        (summary.reviewed_files, summary.total_files),
        (1 + usize::from(complete), 2),
        "{at}"
    );
    let only_shown = shown == Shown::Since && !complete;
    let a = entries.iter().find(|e| e.stat.path == "a.txt").unwrap();
    assert_eq!(a.shown_reviewed, only_shown, "{at}");
    let named: &[&str] = if shown == Shown::All || complete {
        &[]
    } else {
        &["a.txt"]
    };
    assert_eq!(summary.elsewhere.names, named, "{at}");
    let note = scope_note(&ws.target, &ws.context, &summary);
    assert_eq!(
        note.is_some_and(|note| note.contains("a.txt")),
        !named.is_empty(),
        "{at}"
    );

    // In all changes only what was on screen is marked.
    let all = repo.open(RangePart::All);
    let whole = view(&all, "a.txt");
    let expected = match (complete, was) {
        (true, _) => DerivedStatus::Reviewed,
        (false, Was::Never) => DerivedStatus::Unreviewed,
        (false, _) => DerivedStatus::Stale,
    };
    assert_eq!(whole.file_status, expected, "{at}");
    let marked_hunks = |view: &FocusedFileView| {
        let reviewed = |s: &&DerivedStatus| **s == DerivedStatus::Reviewed;
        view.hunk_statuses.iter().filter(reviewed).count()
    };
    let hunks = whole.diff.hunks.len();
    match (complete, shown, was) {
        (true, ..) => assert_eq!(marked_hunks(&whole), hunks, "{at}"),
        (_, Shown::Since, Was::Never) => assert_eq!(marked_hunks(&whole), 1, "{at}"),
        _ => assert!(marked_hunks(&whole) < hunks, "{at}"),
    }

    // The next push changes another file. A head counts as reviewed only when all of the pull
    // request was; otherwise a.txt is offered again from where it was left.
    repo.push("third", &[("b", &[5, 35])]);
    let ws = repo.open(RangePart::SinceReview);
    let (_, summary) = list(&ws);
    if complete {
        assert_eq!(start(&ws).as_deref(), Some(second.as_str()), "{at}");
        assert_eq!(paths(&ws), ["b.txt"], "{at}");
        assert_eq!(summary.elsewhere.count, 0, "{at}");
    } else {
        assert_eq!(start(&ws).as_deref(), Some(first.as_str()), "{at}");
        assert_eq!(paths(&ws), ["a.txt", "b.txt"], "{at}");
        // What was not read before the part starts is said, on a listed file too.
        let unread = usize::from(was != Was::Reviewed);
        assert_eq!(summary.elsewhere.count, unread, "{at}");
    }
}

#[test]
fn one_commit_with_every_file_reviewed_does_not_finish_the_pull_request() {
    let repo = Repo::new();
    let first = repo.push("a and b", &[("a", &[5]), ("b", &[5])]);
    repo.push("c", &[("c", &[5])]);
    let all = repo.open(RangePart::All);
    mark(&all, "a.txt", ReviewStatus::Reviewed);
    mark(&all, "b.txt", ReviewStatus::Reviewed);
    let ws = repo.open(RangePart::Commit { rev: first });
    let (entries, summary) = list(&ws);
    assert!(entries.iter().all(|e| e.status == DerivedStatus::Reviewed));
    assert_eq!((summary.reviewed_files, summary.total_files), (2, 3));
    assert_eq!(summary.elsewhere.names, ["c.txt"]);
    let heads = ws.store.reviewed_heads(ws.session.id).unwrap();
    assert!(heads.iter().all(|h| h.finished_at.is_none()), "{heads:?}");
}

#[test]
fn a_file_that_was_never_opened_is_named_when_it_did_not_change() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5])]);
    mark(&repo.open(RangePart::All), "a.txt", ReviewStatus::Reviewed);
    repo.push("second", &[("a", &[5, 35])]);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(
        mark(&ws, "a.txt", ReviewStatus::Reviewed),
        MarkOutcome::Complete
    );
    let (entries, summary) = list(&ws);
    assert_eq!(entries.len(), 1);
    assert_eq!((summary.reviewed_files, summary.total_files), (1, 2));
    assert_eq!(summary.elsewhere.names, ["b.txt"]);
    let note = scope_note(&ws.target, &ws.context, &summary).unwrap();
    assert!(note.contains("b.txt"), "{note}");
    // The head is not finished, so the file is not lost with the next push.
    repo.push("third", &[("a", &[5, 20, 35])]);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(list(&ws).1.elsewhere.names, ["b.txt"]);
}

#[test]
fn a_mark_taken_back_can_be_made_again_and_reopens_the_head() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5])]);
    let ws = repo.open(RangePart::All);
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    mark(&ws, "b.txt", ReviewStatus::Reviewed);
    let second = repo.push("second", &[("a", &[5, 35])]);
    let since = repo.open(RangePart::SinceReview);
    let finished = || {
        let heads = since.store.reviewed_heads(since.session.id).unwrap();
        let head = heads.into_iter().find(|h| h.oid == second);
        head.is_some_and(|h| h.finished_at.is_some())
    };
    for _ in 0..2 {
        let done = mark(&since, "a.txt", ReviewStatus::Reviewed);
        assert_eq!(done, MarkOutcome::Complete);
        assert!(finished());
        mark(&since, "a.txt", ReviewStatus::Unreviewed);
        assert!(!finished(), "the review of the head goes on");
        assert_eq!(entry(&since, "a.txt").status, DerivedStatus::Unreviewed);
    }

    // Marked at one more head, and changed again: the version the part starts from is still
    // the one that was reviewed there, whatever was marked since.
    repo.push("c", &[("c", &[5])]);
    let ws = repo.open(RangePart::SinceReview);
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    repo.push("again", &[("a", &[5, 20, 35])]);
    let ws = repo.open(RangePart::SinceReview);
    assert_eq!(paths(&ws), ["a.txt", "c.txt"]);
    assert_eq!(
        mark(&ws, "a.txt", ReviewStatus::Reviewed),
        MarkOutcome::Complete
    );
}

#[test]
fn what_is_marked_in_a_part_alone_can_be_taken_back() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5])]);
    publish(&repo.open(RangePart::All));
    repo.push("second", &[("a", &[5, 35])]);
    let ws = repo.open(RangePart::SinceReview);
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    assert!(entry(&ws, "a.txt").shown_reviewed);
    assert!(view(&ws, "a.txt").shown_reviewed);
    mark(&ws, "a.txt", ReviewStatus::Unreviewed);
    assert!(!entry(&ws, "a.txt").shown_reviewed);
    assert_eq!(
        view(&ws, "a.txt").hunk_statuses,
        [DerivedStatus::Unreviewed]
    );
}

#[test]
fn a_hunk_taken_back_opens_its_file_again_in_every_part() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5])]);
    let ws = repo.open(RangePart::All);
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    mark(&ws, "b.txt", ReviewStatus::Reviewed);
    repo.push("second", &[("a", &[5, 35])]);
    for part in [RangePart::SinceReview, RangePart::All] {
        let ws = repo.open(part.clone());
        mark(&ws, "a.txt", ReviewStatus::Reviewed);
        let a = view(&ws, "a.txt");
        ws.mark_shown_hunk(&a.change(), 0, ReviewStatus::Unreviewed)
            .unwrap();
        let (_, summary) = list(&ws);
        assert_eq!(summary.reviewed_files, 1, "{part:?}");
        let a = view(&ws, "a.txt");
        assert_eq!(a.file_status, DerivedStatus::Unreviewed, "{part:?}");
        assert_eq!(a.hunk_statuses[0], DerivedStatus::Unreviewed, "{part:?}");
        assert!(
            a.hunk_statuses[1..]
                .iter()
                .all(|s| *s == DerivedStatus::Reviewed),
            "{part:?}: the others stay marked"
        );
    }
}

#[test]
fn a_file_the_pull_request_no_longer_has_takes_no_line_comment_and_old_ones_go_into_the_summary() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5]), ("b", &[5])]);
    let ws = repo.open(RangePart::All);
    comment(&ws, "a.txt");
    comment(&ws, "b.txt");
    assert!(list(&ws).1.commented_outside.is_empty());
    publish(&ws);

    repo.push("a is taken back", &[("a", &[])]);
    for part in [RangePart::All, RangePart::SinceReview] {
        let ws = repo.open(part.clone());
        let (entries, summary) = list(&ws);
        let outside: Vec<&str> = summary
            .commented_outside
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(outside, ["a.txt"], "{part:?}");
        if part == RangePart::SinceReview {
            let row = &entries[0].stat;
            assert_eq!(row.path, "a.txt");
            let head = ws.context.head_oid.as_deref();
            let refused = |row| {
                let part = &ws.context.part;
                part.new_line_comment_refusal(DiffSide::New, head, row)
            };
            assert!(refused(Some(row)).unwrap().contains("no line of it"));
            assert_eq!(refused(None), None);
        }
        let comments = ws.store.list_comments(ws.session.id, None).unwrap();
        let request = build_publish_request_from_comments(
            1,
            ReviewVerdict::Comment,
            "In short",
            &comments,
            &LabelSet::system(),
            &summary.commented_outside,
        );
        let inline: Vec<&str> = request.comments.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            inline,
            ["b.txt"],
            "a host refuses a review with a line it does not have"
        );
        assert!(
            request.summary_body.contains("- `a.txt:5`: about a.txt"),
            "{}",
            request.summary_body
        );
        assert_eq!(request.published.len(), 2, "both are sent");
        let said = outside_sentence(&comments, &summary.commented_outside).unwrap();
        assert!(said.contains("a.txt:5"), "{said}");
    }
}

#[test]
fn a_comment_on_a_file_that_is_not_committed_goes_into_the_summary() {
    let repo = Repo::new();
    repo.push("first", &[("a", &[5])]);
    std::fs::write(repo.path.join("b.txt"), "only on this disk\n").unwrap();
    let ws =
        ReviewWorkspace::open(&repo.path, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    for path in ["a.txt", "b.txt"] {
        comment(&ws, path);
    }
    let outside: Vec<String> = list(&ws).1.commented_outside.into_iter().collect();
    assert_eq!(outside, ["b.txt"]);
}
