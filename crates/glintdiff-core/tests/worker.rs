//! The background worker both frontends run their repository work on
//! (`glintdiff_core::worker`): one answer per request and in order, the frontend's own syntax
//! and job, what a failed request says, and the wake-up after each answer.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use glintdiff_core::autolinks::Autolink;
use glintdiff_core::config::IssueLinksConfig;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::file_versions::{FileVersion, LineIn};
use glintdiff_core::git::{DiffTarget, FileChangeKind, FileChangeStat};
use glintdiff_core::providers::ExternalReviewContext;
use glintdiff_core::pull_request::PullRequestKey;
use glintdiff_core::search::{SearchEvent, SearchQuery, SearchRequest};
use glintdiff_core::shown_file::ShownFile;
use glintdiff_core::store::{DerivedStatus, DiffSide, ReviewStatus};
use glintdiff_core::worker::{
    WorkerFrontend, WorkerHandle, WorkerRecvError, WorkerReq, WorkerResp, WorkerTask,
};
use glintdiff_core::{FocusedFileView, ReviewWorkspace, ReviewedFileEntry};

/// A job that takes long enough to still be running when the test looks.
const SLOW_JOB: u32 = u32::MAX;
/// A job that panics on the worker thread.
const FAILING_JOB: u32 = u32::MAX - 1;

/// A frontend whose "syntax" is the number of lines it was given, and whose job doubles.
#[derive(Debug)]
enum Probe {}

impl WorkerFrontend for Probe {
    type Syntax = usize;
    type Job = u32;
    type JobDone = u32;

    const THREAD_NAME: &'static str = "glintdiff-test-worker";
    const PEEK_CONTEXT: (u32, u32) = (1, 2);

    fn highlight(_path: &str, text: &str) -> usize {
        text.lines().count()
    }

    fn run(job: u32) -> u32 {
        match job {
            SLOW_JOB => std::thread::sleep(Duration::from_secs(3)),
            FAILING_JOB => panic!("the job failed"),
            _ => {}
        }
        job.wrapping_mul(2)
    }
}

type Worker = WorkerHandle<Probe>;
type Resp = WorkerResp<Probe>;

fn git(dir: &Path, args: &[&str]) {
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
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `main` with one file, and a branch that changes it and adds a binary file.
fn repo() -> tempfile::TempDir {
    repo_on_branch("feat/two")
}

fn repo_on_branch(branch: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("lib.rs"), "pub fn one() -> i32 {\n    1\n}\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);
    git(repo, &["checkout", "-b", branch]);
    std::fs::write(
        repo.join("lib.rs"),
        "pub fn one() -> i32 {\n    1\n}\n\npub fn two() -> i32 {\n    one() + 1\n}\n",
    )
    .unwrap();
    std::fs::write(repo.join("blob.bin"), [0u8, 159, 146, 150, 0, 1, 2, 3]).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "add two"]);
    dir
}

fn spawn(repo: &Path) -> Worker {
    Worker::spawn(
        repo.to_path_buf(),
        None,
        DiffTarget::BranchAndWorkingTree,
        Default::default(),
    )
}

fn next(worker: &Worker) -> Resp {
    worker
        .recv_timeout(Duration::from_secs(60))
        .expect("the worker answers")
}

#[test]
fn every_request_is_answered_once_and_in_order_with_the_frontends_syntax() {
    let dir = repo();
    let worker = spawn(dir.path());
    let target = DiffTarget::BranchAndWorkingTree;

    worker.send(WorkerReq::RefreshEntries {
        seq: 7,
        target: target.clone(),
    });
    let Resp::Reloaded {
        seq,
        context,
        session,
        entries,
        summary,
        ..
    } = next(&worker)
    else {
        panic!("the change list");
    };
    assert_eq!(seq, 7);
    assert_eq!(context.branch_name, "feat/two");
    assert!(session.id > 0);
    assert_eq!(summary.total_files, 2);
    let stat = |path: &str| {
        entries
            .iter()
            .find(|e| e.stat.path == path)
            .unwrap_or_else(|| panic!("{path} is changed"))
            .stat
            .clone()
    };

    // Sent together: the answers come back in the order of the requests, each with its
    // sequence number.
    worker.send(WorkerReq::LoadFile {
        seq: 1,
        stat: Box::new(stat("lib.rs")),
        target: target.clone(),
        diff_opts: DiffOptions::default(),
        allow_large: false,
        shown: None,
    });
    worker.send(WorkerReq::Job(21));
    worker.send(WorkerReq::LoadFile {
        seq: 2,
        stat: Box::new(stat("blob.bin")),
        target: target.clone(),
        diff_opts: DiffOptions::default(),
        allow_large: false,
        shown: None,
    });
    worker.send(WorkerReq::LoadSource {
        seq: 3,
        path: "lib.rs".to_string(),
        target: target.clone(),
        allow_large: false,
        rev: None,
        changed: None,
        gutter: false,
        diff_opts: DiffOptions::default(),
        shown: None,
    });
    worker.send(WorkerReq::ListRepoFiles {
        seq: 4,
        target: target.clone(),
    });
    worker.send(WorkerReq::LoadOverview { seq: 5 });

    let Resp::FileLoaded {
        seq,
        focused,
        old_syntax,
        new_syntax,
        behind: false,
    } = next(&worker)
    else {
        panic!("the diff of lib.rs");
    };
    assert_eq!((seq, focused.stat.path.as_str()), (1, "lib.rs"));
    // Both sides were highlighted whole, by the frontend's own function.
    assert_eq!((old_syntax, new_syntax), (3, 7));

    assert!(matches!(next(&worker), Resp::JobDone(42)));

    let Resp::FileLoaded {
        seq,
        focused,
        old_syntax,
        new_syntax,
        behind: false,
    } = next(&worker)
    else {
        panic!("the diff of blob.bin");
    };
    assert_eq!((seq, focused.stat.path.as_str()), (2, "blob.bin"));
    assert!(focused.blobs.is_binary);
    // A binary file is not highlighted: the frontend gets its empty syntax.
    assert_eq!((old_syntax, new_syntax), (0, 0));

    let Resp::SourceLoaded {
        seq,
        source,
        syntax,
        gutter: _,
        behind: false,
    } = next(&worker)
    else {
        panic!("the source of lib.rs");
    };
    assert_eq!((seq, source.path.as_str(), syntax), (3, "lib.rs", 7));

    let Resp::RepoFilesLoaded {
        seq,
        files,
        truncated: _,
    } = next(&worker)
    else {
        panic!("the file list");
    };
    assert_eq!(seq, 4);
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, vec!["blob.bin", "lib.rs"]);
    let lib = files.iter().find(|file| file.path == "lib.rs").unwrap();
    assert_eq!(lib.language, Some("Rust"));
    assert!(!lib.generated);

    let Resp::OverviewLoaded { seq, facts } = next(&worker) else {
        panic!("what the overview needs");
    };
    assert_eq!((seq, facts.has_host), (5, false));

    // Nothing more arrives than was asked for.
    assert_eq!(
        worker.recv_timeout(Duration::from_millis(50)).err(),
        Some(WorkerRecvError::Timeout)
    );
    assert!(worker.try_recv().is_none());
}

/// The change list, then the diff of `lib.rs`, held to `shown`.
#[test]
fn a_change_of_the_issue_links_is_what_every_later_answer_goes_by() {
    let dir = repo_on_branch("feature/PROJ-12-links");
    let worker = spawn(dir.path());
    let mut config = IssueLinksConfig::default();
    let link = Autolink {
        key_prefix: "PROJ-".into(),
        url_template: "https://tracker.example/<num>".into(),
        is_alphanumeric: false,
    };
    config.store(&link).unwrap();
    worker.send(WorkerReq::UseIssueLinks {
        config: Box::new(config),
    });
    worker.send(WorkerReq::RefreshEntries {
        seq: 1,
        target: DiffTarget::BranchAndWorkingTree,
    });
    let url = |context: &ExternalReviewContext| {
        let found = context.references.iter().find(|r| r.key == "PROJ-12");
        found.and_then(|r| r.url.clone())
    };
    let expected = Some("https://tracker.example/12");
    let Resp::LinksLoaded { external } = next(&worker) else {
        panic!("the links are answered first");
    };
    assert_eq!(url(&external).as_deref(), expected);
    let Resp::Reloaded { external, .. } = next(&worker) else {
        panic!("then the list");
    };
    assert_eq!(url(&external).as_deref(), expected);
}

fn load_lib(
    worker: &Worker,
    target: &DiffTarget,
    shown: Option<ShownFile>,
) -> (FocusedFileView, bool) {
    worker.send(WorkerReq::Reload {
        seq: 1,
        cli_base: None,
        target: target.clone(),
    });
    let Resp::Reloaded { entries, .. } = next(worker) else {
        panic!("the change list");
    };
    let stat = entries
        .iter()
        .find(|e| e.stat.path == "lib.rs")
        .map(|e| e.stat.clone())
        .or_else(|| match &shown {
            Some(ShownFile::Diff { stat, .. }) => Some((**stat).clone()),
            _ => None,
        })
        .expect("lib.rs is changed or shown");
    worker.send(WorkerReq::LoadFile {
        seq: 2,
        stat: Box::new(stat),
        target: target.clone(),
        diff_opts: DiffOptions::default(),
        allow_large: false,
        shown,
    });
    match next(worker) {
        Resp::FileLoaded {
            focused, behind, ..
        } => (*focused, behind),
        other => panic!("the diff of lib.rs: {other:?}"),
    }
}

fn changed(worker: &Worker, target: &DiffTarget, shown: &ShownFile) -> bool {
    worker.send(WorkerReq::CompareShown {
        seq: 9,
        target: target.clone(),
        shown: shown.clone(),
        agent: Some("opencode"),
    });
    match next(worker) {
        Resp::ShownCompared {
            seq: 9,
            path,
            changed,
            agent: Some("opencode"),
        } => {
            assert_eq!(path, "lib.rs");
            changed
        }
        other => panic!("the comparison: {other:?}"),
    }
}

#[test]
fn a_file_on_screen_stays_as_it_was_read_until_it_is_reread() {
    let dir = repo();
    let worker = spawn(dir.path());
    let target = DiffTarget::BranchAndWorkingTree;
    let (read, behind) = load_lib(&worker, &target, None);
    assert!(!behind);
    let shown = ShownFile::of_diff(&read).unwrap();
    assert!(!changed(&worker, &target, &shown));
    // Not changed: loaded as ever.
    assert!(!load_lib(&worker, &target, Some(shown.clone())).1);

    // Another program changes the file, and the reviewer marks and comments on what they read.
    std::fs::write(dir.path().join("lib.rs"), "pub fn three() {}\n").unwrap();
    assert!(changed(&worker, &target, &shown));
    let ws = ReviewWorkspace::open(dir.path(), None, target.clone()).unwrap();
    ws.mark_shown_file(&read.change(), ReviewStatus::Reviewed)
        .unwrap();
    let (kept, behind) = load_lib(&worker, &target, Some(shown.clone()));
    assert!(behind);
    assert_eq!(kept.blobs.new_text, read.blobs.new_text);
    assert_eq!(kept.stat.net_diff_hash, read.stat.net_diff_hash);
    // The mark belongs to the version that was read, and shows on it.
    assert_eq!(kept.file_status, DerivedStatus::Reviewed);
    assert!(
        kept.hunk_statuses
            .iter()
            .all(|s| *s == DerivedStatus::Reviewed)
    );

    // Reread, the change shows, and the mark is of an older version.
    let (now, behind) = load_lib(&worker, &target, None);
    assert!(!behind);
    assert_eq!(now.blobs.new_text, "pub fn three() {}\n");
    assert_eq!(now.file_status, DerivedStatus::Stale);

    // Also when the change is gone from the list, or the file from the disk.
    git(dir.path(), &["checkout", "main", "--", "lib.rs"]);
    let (kept, behind) = load_lib(&worker, &target, Some(shown.clone()));
    assert!(behind);
    assert_eq!(kept.blobs.new_text, read.blobs.new_text);
    std::fs::remove_file(dir.path().join("lib.rs")).unwrap();
    assert!(changed(&worker, &target, &shown));
    let (kept, behind) = load_lib(&worker, &target, Some(shown.clone()));
    assert!(behind);
    assert_eq!(kept.blobs.new_text, read.blobs.new_text);

    // A review of commits alone does not show the file on disk.
    assert!(!changed(&worker, &DiffTarget::CommittedOnly, &shown));
}

#[test]
fn the_version_on_screen_goes_along_between_the_diff_and_the_source() {
    let dir = repo();
    let worker = spawn(dir.path());
    let target = DiffTarget::BranchAndWorkingTree;
    let (read, _) = load_lib(&worker, &target, None);
    std::fs::write(dir.path().join("lib.rs"), "pub fn three() {}\n").unwrap();

    let source = |shown: Option<ShownFile>| {
        worker.send(WorkerReq::LoadSource {
            seq: 3,
            path: "lib.rs".to_string(),
            target: target.clone(),
            allow_large: false,
            rev: None,
            changed: Some(Box::new(read.stat.clone())),
            gutter: true,
            diff_opts: DiffOptions::default(),
            shown,
        });
        match next(&worker) {
            Resp::SourceLoaded {
                source,
                gutter,
                behind,
                ..
            } => (
                *source,
                gutter.expect("a changed file has a gutter"),
                behind,
            ),
            other => panic!("the source: {other:?}"),
        }
    };
    let (kept, gutter, behind) = source(ShownFile::of_diff(&read));
    assert!(behind);
    assert_eq!(kept.blob.text, read.blobs.new_text);
    let (now, other_gutter, behind) = source(None);
    assert!(!behind);
    assert_eq!(now.blob.text, "pub fn three() {}\n");
    // The gutter marks the lines of the text it is beside.
    assert_ne!(gutter, other_gutter);
    // And a mark is of that text.
    let hash = |view: &glintdiff_core::SourceFileView| {
        view.change().expect("a change").stat.net_diff_hash.clone()
    };
    assert_eq!(hash(&kept), read.stat.net_diff_hash);
    assert_ne!(hash(&now), read.stat.net_diff_hash);

    // And back: the diff is of the text in the Source view, with stats of its own.
    let shown = ShownFile::of_source(&kept).unwrap();
    assert!(changed(&worker, &target, &shown));
    let (back, behind) = load_lib(&worker, &target, Some(shown));
    assert!(behind);
    assert_eq!(back.blobs.new_text, read.blobs.new_text);
    assert_eq!(back.stat.net_diff_hash, read.stat.net_diff_hash);
    assert_eq!(
        (back.stat.additions, back.stat.deletions),
        (read.stat.additions, read.stat.deletions)
    );
}

#[test]
fn since_the_last_review_a_mark_moves_the_old_side_and_the_file_stays() {
    let dir = repo();
    let worker = spawn(dir.path());
    let target = DiffTarget::SinceLastReview;
    let (read, _) = load_lib(&worker, &target, None);
    let shown = ShownFile::of_diff(&read).unwrap();
    std::fs::write(dir.path().join("lib.rs"), "pub fn three() {}\n").unwrap();
    let ws = ReviewWorkspace::open(dir.path(), None, target.clone()).unwrap();
    ws.mark_shown_file(&read.change(), ReviewStatus::Reviewed)
        .unwrap();
    // Reviewed as it was read: nothing is left to review in that version.
    let (kept, behind) = load_lib(&worker, &target, Some(shown));
    assert!(behind);
    assert_eq!(kept.blobs.new_text, read.blobs.new_text);
    assert!(kept.diff.hunks.is_empty());
    // What came after it is there on a reread.
    let (now, _) = load_lib(&worker, &target, None);
    assert_eq!(now.diff.hunks.len(), 1);
}

#[test]
fn since_the_last_review_a_row_with_pending_stats_gets_those_of_the_list() {
    let dir = repo();
    let target = DiffTarget::SinceLastReview;
    let ws = ReviewWorkspace::open(dir.path(), None, target.clone()).unwrap();
    let row = |ws: &ReviewWorkspace| {
        let (entries, _) = ws.load_file_entries().unwrap();
        entries.into_iter().find(|e| e.stat.path == "lib.rs")
    };
    let read = ws
        .load_focused_file(&row(&ws).unwrap().stat, &DiffOptions::default(), false)
        .unwrap();
    ws.mark_shown_file(&read.change(), ReviewStatus::Reviewed)
        .unwrap();
    std::fs::write(
        dir.path().join("lib.rs"),
        format!("{}\npub fn three() {{}}\n", read.blobs.new_text),
    )
    .unwrap();

    // What a frontend sends while its list is behind the files.
    let listed = row(&ws).unwrap().stat;
    let mut pending = listed.clone();
    pending.stats_pending = true;
    let view = ws
        .load_focused_file(&pending, &DiffOptions::default(), false)
        .unwrap();
    assert!(!view.stat.stats_pending);
    assert_eq!(
        (view.stat.additions, view.stat.deletions),
        (listed.additions, listed.deletions)
    );
    assert_eq!(view.stat.net_diff_hash, listed.net_diff_hash);
    assert_eq!(view.stat.old_size, listed.old_size);
    assert_eq!(view.file_status, DerivedStatus::Stale);

    // Also when the file is gone.
    std::fs::remove_file(dir.path().join("lib.rs")).unwrap();
    let listed = row(&ws).unwrap().stat;
    let mut pending = listed.clone();
    pending.stats_pending = true;
    let view = ws
        .load_focused_file(&pending, &DiffOptions::default(), false)
        .unwrap();
    assert_eq!(view.stat.net_diff_hash, listed.net_diff_hash);
}

/// Every way a frontend loads the diff of a file that is on screen as `view`: again as it is,
/// after the Source view, and with nothing held.
fn load_in_every_way(
    ws: &ReviewWorkspace,
    row: &FileChangeStat,
    view: &FocusedFileView,
) -> Vec<(&'static str, FocusedFileView)> {
    let opts = DiffOptions::default();
    let wide = DiffOptions {
        context_lines: 50,
        ..DiffOptions::default()
    };
    let diff = ShownFile::of_diff(view).unwrap();
    let (source, _) = ws.load_shown_source("lib.rs", false, Some(&diff)).unwrap();
    let source = ShownFile::of_source(&source).unwrap();
    let load = |opts: &DiffOptions, whole: bool, shown: Option<&ShownFile>| {
        ws.load_shown_file(row, opts, whole, shown).unwrap().0
    };
    vec![
        ("again", load(&opts, false, Some(&diff))),
        ("with more context", load(&wide, false, Some(&diff))),
        ("whole", load(&opts, true, Some(&diff))),
        ("after the Source view", load(&opts, false, Some(&source))),
        ("with nothing held", load(&opts, false, None)),
    ]
}

/// The row of `lib.rs` as `ws` lists it now.
fn listed_lib(ws: &ReviewWorkspace) -> Option<ReviewedFileEntry> {
    let (entries, _) = ws.load_file_entries().unwrap();
    entries.into_iter().find(|e| e.stat.path == "lib.rs")
}

fn mark_reviewed(ws: &ReviewWorkspace, view: &FocusedFileView) {
    ws.mark_shown_file(&view.change(), ReviewStatus::Reviewed)
        .unwrap();
}

#[test]
fn a_mark_is_of_the_content_shown_however_old_the_row_it_was_loaded_with() {
    const BEFORE: &str = "pub fn before() {}\n";
    const AFTER: &str = "pub fn after() {}\npub fn more() {}\n";
    for target in [
        DiffTarget::BranchAndWorkingTree,
        DiffTarget::UncommittedOnly,
        DiffTarget::SinceLastReview,
    ] {
        let mut way = 0;
        loop {
            let dir = repo();
            let path = dir.path().join("lib.rs");
            std::fs::write(&path, BEFORE).unwrap();
            let ws = ReviewWorkspace::open(dir.path(), None, target.clone()).unwrap();
            let old_row = listed_lib(&ws).unwrap().stat;

            // The file changes after it was listed, and is opened with the row of the list.
            std::fs::write(&path, AFTER).unwrap();
            let first = ws
                .load_focused_file(&old_row, &DiffOptions::default(), false)
                .unwrap();
            let mut ways = load_in_every_way(&ws, &old_row, &first);
            let count = ways.len();
            let (name, view) = ways.swap_remove(way);
            assert_eq!(view.blobs.new_text, AFTER, "{name}, {target:?}");
            let now = listed_lib(&ws).unwrap().stat;
            assert_eq!(
                (&view.stat.net_diff_hash, view.stat.additions),
                (&now.net_diff_hash, now.additions),
                "{name}, {target:?}"
            );

            // Marked, it is reviewed at once, however it is loaded again, and in the list.
            mark_reviewed(&ws, &view);
            for (again, view) in load_in_every_way(&ws, &old_row, &view) {
                assert_eq!(
                    view.file_status,
                    DerivedStatus::Reviewed,
                    "{name}, then {again}, {target:?}"
                );
            }
            match listed_lib(&ws) {
                Some(entry) => {
                    assert_eq!(entry.status, DerivedStatus::Reviewed, "{name}, {target:?}");
                }
                None => assert_eq!(target, DiffTarget::SinceLastReview, "{name}"),
            }

            // What it was before was never read: it must not count as reviewed.
            std::fs::write(&path, BEFORE).unwrap();
            let entry = listed_lib(&ws).expect("changed since it was reviewed");
            assert_eq!(entry.status, DerivedStatus::Stale, "{name}, {target:?}");
            let view = ws
                .load_focused_file(&entry.stat, &DiffOptions::default(), false)
                .unwrap();
            assert_eq!(view.file_status, DerivedStatus::Stale, "{name}, {target:?}");

            way += 1;
            if way == count {
                break;
            }
        }
    }
}

#[test]
fn a_version_over_the_load_limit_hashes_as_the_list_hashes_it() {
    let dir = repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let path = dir.path().join("lib.rs");
    std::fs::write(&path, "// a line of a long file\n".repeat(100_000)).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let listed = entries
        .into_iter()
        .find(|e| e.stat.path == "lib.rs")
        .unwrap()
        .stat;
    assert!(listed.truncated);

    // Loaded whole in the Source view, changed on disk, then shown as a diff.
    let source = ws.load_source_file("lib.rs", true).unwrap();
    let shown = ShownFile::of_source(&source).unwrap();
    std::fs::write(&path, "pub fn three() {}\n").unwrap();
    let (view, behind) = ws
        .load_shown_file(&listed, &DiffOptions::default(), true, Some(&shown))
        .unwrap();
    assert!(behind);
    assert_eq!(view.blobs.new_text, source.blob.text);
    assert_eq!(view.stat.net_diff_hash, listed.net_diff_hash);
    assert_eq!(
        (view.stat.truncated, view.stat.is_binary, view.stat.new_size),
        (listed.truncated, listed.is_binary, listed.new_size)
    );
}

#[test]
fn a_mark_in_the_source_view_is_of_its_text_also_when_the_file_changed_right_after_it_was_read() {
    let dir = repo();
    let path = dir.path().join("lib.rs");
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let old_row = listed_lib(&ws).unwrap().stat;
    let read = "pub fn read() {}\n";
    std::fs::write(&path, read).unwrap();
    let mut source = ws.load_source_file("lib.rs", false).unwrap();
    assert!(source.change().is_none(), "nothing to mark yet");
    std::fs::write(&path, "pub fn later() {}\n").unwrap();
    ws.compare_source(&mut source, &old_row, &DiffOptions::default(), false)
        .unwrap();
    let change = source.change().unwrap();
    assert_eq!(change.content, Some(read.as_bytes()));
    assert_eq!(change.status, DerivedStatus::Unreviewed);
    ws.mark_shown_file(&change, ReviewStatus::Reviewed).unwrap();
    assert_eq!(listed_lib(&ws).unwrap().status, DerivedStatus::Stale);
    std::fs::write(&path, read).unwrap();
    assert_eq!(listed_lib(&ws).unwrap().status, DerivedStatus::Reviewed);
}

#[test]
fn a_file_deleted_under_its_source_is_a_change_though_the_commit_still_has_it() {
    let dir = repo();
    let target = DiffTarget::BranchAndWorkingTree;
    let ws = ReviewWorkspace::open(dir.path(), None, target).unwrap();
    // `HEAD` has exactly the text on screen.
    let read = ws.load_source_file("lib.rs", false).unwrap();
    let shown = ShownFile::of_source(&read).unwrap();
    assert!(!ws.shown_file_changed(&shown));
    std::fs::remove_file(dir.path().join("lib.rs")).unwrap();
    assert!(ws.shown_file_changed(&shown));
    let (kept, behind) = ws.load_shown_source("lib.rs", false, Some(&shown)).unwrap();
    assert!(behind);
    assert_eq!(kept.blob.text, read.blob.text);
    // It goes on being so for as long as the text stays.
    let still = ShownFile::of_source(&kept).unwrap();
    assert!(ws.shown_file_changed(&still));

    // Its diff is of the text that is being read, too, not yet of a deleted file.
    let (entries, _) = ws.load_file_entries().unwrap();
    let row = entries.iter().find(|e| e.stat.path == "lib.rs").unwrap();
    assert_eq!(row.stat.kind, FileChangeKind::Deleted);
    let (diff, behind) = ws
        .load_shown_file(&row.stat, &DiffOptions::default(), false, Some(&shown))
        .unwrap();
    assert!(behind);
    assert_eq!(diff.blobs.new_text, read.blob.text);
    assert_eq!(diff.stat.kind, FileChangeKind::Modified);
    // From the diff to the source it is the same.
    let shown = ShownFile::of_diff(&diff).unwrap();
    assert!(
        ws.load_shown_source("lib.rs", false, Some(&shown))
            .unwrap()
            .1
    );

    // Reread, the Source view shows the last version the commit has, and that is no change.
    let (now, behind) = ws.load_shown_source("lib.rs", false, None).unwrap();
    assert!(!behind);
    let shown = ShownFile::of_source(&now).unwrap();
    assert!(!ws.shown_file_changed(&shown));
    assert!(
        !ws.load_shown_source("lib.rs", false, Some(&shown))
            .unwrap()
            .1
    );
    let (diff, behind) = ws
        .load_shown_file(&row.stat, &DiffOptions::default(), false, Some(&shown))
        .unwrap();
    assert!(!behind);
    assert_eq!(diff.stat.kind, FileChangeKind::Deleted);

    // A review of commits alone never looks at the disk.
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::CommittedOnly).unwrap();
    let read = ws.load_source_file("lib.rs", false).unwrap();
    let shown = ShownFile::of_source(&read).unwrap();
    assert!(!ws.shown_file_changed(&shown));
    assert!(
        !ws.load_shown_source("lib.rs", false, Some(&shown))
            .unwrap()
            .1
    );
}

#[test]
fn a_reload_that_does_not_resolve_says_so_and_the_review_stays_usable() {
    let dir = repo();
    let worker = spawn(dir.path());
    let target = DiffTarget::BranchAndWorkingTree;

    // A pull request that was never fetched: its refs do not exist.
    let missing = PullRequestKey::new("origin", 99).unwrap().target();
    worker.send(WorkerReq::Reload {
        seq: 4,
        cli_base: None,
        target: missing,
    });
    let Resp::Error { seq, task, message } = next(&worker) else {
        panic!("the reload fails");
    };
    assert_eq!((seq, task), (4, WorkerTask::Reload));
    assert!(message.contains("PR #99"), "{message}");

    // The review that was resolved before is still the one the worker answers for.
    worker.send(WorkerReq::RefreshEntries {
        seq: 5,
        target: target.clone(),
    });
    let Resp::Reloaded {
        seq,
        context,
        entries,
        ..
    } = next(&worker)
    else {
        panic!("the change list of the branch");
    };
    assert_eq!((seq, context.branch_name.as_str()), (5, "feat/two"));
    assert_eq!(entries.len(), 2);

    worker.send(WorkerReq::LoadSource {
        seq: 6,
        path: "lib.rs".to_string(),
        target: target.clone(),
        allow_large: false,
        rev: None,
        changed: None,
        gutter: false,
        diff_opts: DiffOptions::default(),
        shown: None,
    });
    assert!(matches!(next(&worker), Resp::SourceLoaded { seq: 6, .. }));

    // And a reload of a target that resolves works after a failed one.
    worker.send(WorkerReq::Reload {
        seq: 8,
        cli_base: None,
        target: DiffTarget::CommittedOnly,
    });
    assert!(matches!(next(&worker), Resp::Reloaded { seq: 8, .. }));
}

#[test]
fn the_worker_wakes_its_frontend_after_each_answer() {
    let dir = repo();
    let worker = spawn(dir.path());
    let woken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    worker.set_notify(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    // Only the first one counts.
    worker.set_notify(Arc::new(|| panic!("a second wake-up is ignored")));

    for job in 1..=3 {
        worker.send(WorkerReq::Job(job));
    }
    for job in 1..=3 {
        assert!(matches!(next(&worker), Resp::JobDone(done) if done == job * 2));
    }
    // The wake-up follows the answer, so give the last one a moment.
    let waited = std::time::Instant::now();
    while woken.load(Ordering::SeqCst) < 3 {
        assert!(
            waited.elapsed() < Duration::from_secs(30),
            "woken too few times"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(woken.load(Ordering::SeqCst), 3);
}

#[test]
fn a_worker_that_cannot_open_the_repository_says_so_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let worker = spawn(dir.path());
    let Resp::Error { seq, task, .. } = next(&worker) else {
        panic!("opening fails");
    };
    assert_eq!((seq, task), (0, WorkerTask::Open));

    // Whatever is asked afterwards is never answered, and waiting for it ends at once.
    worker.send(WorkerReq::Job(1));
    assert!(worker.recv().is_none());
    assert_eq!(
        worker.recv_timeout(Duration::from_secs(5)).err(),
        Some(WorkerRecvError::Stopped)
    );
}

#[test]
fn a_sync_after_a_reload_that_failed_is_of_the_review_that_is_still_open() {
    // The branch names an issue. A sync names no target: it works on the one the worker has.
    let dir = repo_on_branch("feat/proj-12-two");
    glintdiff_core::ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree)
        .unwrap()
        .store
        .upsert_autolink(&glintdiff_core::autolinks::Autolink {
            key_prefix: "PROJ-".into(),
            url_template: "https://issues.example.com/browse/PROJ-<num>".into(),
            is_alphanumeric: false,
        })
        .unwrap();
    let worker = spawn(dir.path());
    let branch_references = |worker: &Worker| {
        worker.send(WorkerReq::SyncExternal {
            config: Box::default(),
        });
        let Resp::ExternalSynced { report } = next(worker) else {
            panic!("the sync answers");
        };
        assert!(report.context.pull_request.is_none());
        report
            .context
            .references
            .iter()
            .map(|r| r.key.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(branch_references(&worker), vec!["PROJ-12"]);

    // A switch to a pull request that is not fetched fails. The worker is still on the
    // branch: a sync must not take the pull request for what is reviewed.
    worker.send(WorkerReq::Reload {
        seq: 1,
        cli_base: None,
        target: PullRequestKey::new("origin", 99).unwrap().target(),
    });
    assert!(matches!(
        next(&worker),
        Resp::Error {
            task: WorkerTask::Reload,
            ..
        }
    ));
    assert_eq!(branch_references(&worker), vec!["PROJ-12"]);
}

#[test]
fn a_detached_worker_does_not_hold_up_its_owner() {
    let dir = repo();
    let worker = spawn(dir.path());
    worker.send(WorkerReq::Job(SLOW_JOB));
    // Give the worker time to open the repository and start the job.
    std::thread::sleep(Duration::from_millis(300));
    assert!(!worker.has_stopped());
    let started = std::time::Instant::now();
    worker.detach();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "detaching waited for the job: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_worker_whose_thread_ends_is_seen_as_stopped() {
    let dir = repo();
    let worker = spawn(dir.path());
    worker.send(WorkerReq::Job(4));
    assert!(matches!(next(&worker), Resp::JobDone(8)));
    assert!(!worker.has_stopped());

    worker.send(WorkerReq::Job(FAILING_JOB));
    worker.send(WorkerReq::Job(5));
    // Neither is answered, and waiting ends instead of hanging.
    assert!(worker.recv().is_none());
    let waited = std::time::Instant::now();
    while !worker.has_stopped() {
        assert!(waited.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(worker.try_recv().is_none());
}

/// The change list comes back before the stats of its files, and the stats when the
/// frontend asks for them: the rows it names, in its order, under its sequence number.
#[test]
fn the_change_list_arrives_without_stats_and_they_are_computed_on_request() {
    let dir = repo();
    let worker = spawn(dir.path());
    worker.send(WorkerReq::RefreshEntries {
        seq: 1,
        target: DiffTarget::BranchAndWorkingTree,
    });
    let Resp::Reloaded {
        entries, summary, ..
    } = next(&worker)
    else {
        panic!("the change list");
    };
    assert_eq!(summary.total_files, 2);
    assert_eq!(summary.pending_stats, 2);
    assert_eq!((summary.total_additions, summary.total_deletions), (0, 0));
    assert!(entries.iter().all(|e| e.stat.stats_pending));
    // What decides where a row is in the list is there from the start: its kind, its triage
    // group (a binary file on disk is seen to be one) and its review status.
    let blob = entries.iter().find(|e| e.stat.path == "blob.bin").unwrap();
    assert!(blob.stat.is_binary);

    // One row first, then both: a row that has its stats comes back as it is.
    let lib = entries
        .iter()
        .find(|e| e.stat.path == "lib.rs")
        .unwrap()
        .stat
        .clone();
    worker.send(WorkerReq::CompleteStats {
        seq: 5,
        stats: vec![lib.clone()],
    });
    let Resp::StatsCompleted { seq, stats, error } = next(&worker) else {
        panic!("the stats");
    };
    assert_eq!((seq, error), (5, None));
    assert_eq!(stats.len(), 1);
    assert!(!stats[0].stats_pending);
    assert_eq!((stats[0].additions, stats[0].deletions), (4, 0));
    assert_eq!(stats[0].net_diff_hash.len(), 64);

    let done = stats[0].clone();
    worker.send(WorkerReq::CompleteStats {
        seq: 6,
        stats: vec![blob.stat.clone(), done.clone()],
    });
    let Resp::StatsCompleted { seq, stats, error } = next(&worker) else {
        panic!("the stats");
    };
    assert_eq!((seq, error), (6, None));
    assert_eq!(stats[0].path, "blob.bin");
    assert!(!stats[0].stats_pending && stats[0].is_binary);
    assert_eq!(stats[1], done);

    // A row whose file cannot be read stays pending, with the reason; the others are done.
    let mut missing = lib.clone();
    missing.old_oid = Some("3".repeat(40));
    worker.send(WorkerReq::CompleteStats {
        seq: 7,
        stats: vec![missing, lib],
    });
    let Resp::StatsCompleted { seq, stats, error } = next(&worker) else {
        panic!("the stats");
    };
    assert_eq!(seq, 7);
    assert!(error.is_some());
    assert!(stats[0].stats_pending);
    assert_eq!(stats[1], done);
}

#[test]
fn a_thread_action_is_checked_against_the_synced_thread_before_anything_is_sent() {
    use glintdiff_core::providers::{PrReviewThread, PullRequestInfo};
    use glintdiff_core::thread_actions::{ThreadAction, ThreadOutcome};

    let dir = repo();
    let worker = spawn(dir.path());
    let act = |thread_id: &str, action: ThreadAction| {
        worker.send(WorkerReq::ThreadAction {
            config: Box::default(),
            thread_id: thread_id.into(),
            action: action.clone(),
        });
        let Resp::ThreadActed {
            thread_id: answered,
            action: acted,
            outcome,
        } = next(&worker)
        else {
            panic!("the action answers");
        };
        assert_eq!((answered.as_str(), &acted), (thread_id, &action));
        match outcome {
            ThreadOutcome::Failed(why) => why,
            other => panic!("nothing could be sent, yet: {other:?}"),
        }
    };
    // The review has no pull request: nothing to act on.
    assert!(act("PRRT_1", ThreadAction::Resolve).contains("no pull request"));

    let ws =
        glintdiff_core::ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree)
            .unwrap();
    let pr = PullRequestInfo {
        number: 7,
        threads: vec![PrReviewThread {
            id: "PRRT_1".into(),
            path: "lib.rs".into(),
            line: Some(5),
            is_resolved: true,
            viewer_can_unresolve: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    ws.store.upsert_pr_cache(ws.session.id, &pr).unwrap();
    // Resolved since the app showed it open, or gone: refused where it is sent, offline.
    assert!(act("PRRT_1", ThreadAction::Resolve).contains("resolved already"));
    assert!(act("PRRT_9", ThreadAction::Reopen).contains("no longer on the pull request"));
    assert!(act("PRRT_1", ThreadAction::Reply(" ".into())).contains("empty"));
}

#[test]
fn a_search_polled_late_delivers_every_event_and_finishes() {
    let dir = repo();
    let target = DiffTarget::BranchAndWorkingTree;
    // Files the working tree holds and no commit does: the search reads the tree's listing.
    for index in 0..40 {
        std::fs::write(
            dir.path().join(format!("many{index:02}.txt")),
            format!("needle in file {index}\n"),
        )
        .unwrap();
    }
    let ws = ReviewWorkspace::open(dir.path(), None, target.clone()).unwrap();
    let worker = spawn(dir.path());
    worker.start_search(
        ws.git.clone(),
        ws.context.clone(),
        target,
        DiffSide::New,
        SearchRequest::Text(SearchQuery::new("needle")),
        11,
    );

    // The run is threaded: wait for its last event to be sent, then poll once and take the
    // whole run at once, as a window that was busy elsewhere would.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !worker.search_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "the search did not finish in time"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let events = worker.poll_search();

    assert!(
        events.iter().all(|(seq, _)| *seq == 11),
        "every event names its run: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|(_, event)| matches!(event, SearchEvent::Started { total } if *total >= 40)),
        "the listing size arrives before the matches: {events:?}"
    );
    let matches: Vec<&glintdiff_core::search::SearchMatch> = events
        .iter()
        .flat_map(|(_, event)| match event {
            SearchEvent::Batch { matches, .. } => matches.iter().collect(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(matches.len(), 40, "every matching file is in the list");
    assert!(matches!(
        events.last(),
        Some((_, SearchEvent::Finished { .. }))
    ));
    assert!(
        worker.poll_search().is_empty(),
        "the finished run is let go of"
    );
}

#[test]
fn a_version_of_a_file_and_the_line_in_it_are_answered_in_order() {
    let dir = repo();
    std::fs::write(dir.path().join("lib.rs"), "// top\npub fn one() {}\n").unwrap();
    let worker = spawn(dir.path());
    let target = DiffTarget::BranchAndWorkingTree;
    let version = |seq: u64, path: &str| WorkerReq::LoadFileVersion {
        seq,
        path: path.to_string(),
        rev: "HEAD".to_string(),
        target: target.clone(),
        allow_large: false,
    };
    worker.send(version(1, "lib.rs"));
    let Resp::SourceLoaded {
        seq: 1,
        source,
        gutter: Some(gutter),
        syntax: 7,
        behind: false,
    } = next(&worker)
    else {
        panic!("the version of the commit");
    };
    // The commit added the lines after the third one.
    let changed: Vec<usize> = (0..gutter.lines.len())
        .filter(|line| gutter.lines[*line].is_marked())
        .collect();
    assert_eq!(changed, [3, 4, 5, 6]);

    let find = |seq: u64, path: &str, other_name: Option<&str>| WorkerReq::FindLine {
        seq,
        from: Box::new(LineIn::Shown(ShownFile::of_source(&source).expect("text"))),
        line: 1,
        to: Box::new(FileVersion {
            path: path.to_string(),
            rev: None,
            target: target.clone(),
        }),
        other_name: other_name.map(str::to_string),
        allow_large: false,
    };
    worker.send(find(2, "lib.rs", Some("gone.rs")));
    worker.send(find(3, "gone.rs", None));
    // Only the other name of the file is there, or neither is.
    worker.send(find(5, "gone.rs", Some("lib.rs")));
    worker.send(find(6, "gone.rs", Some("gone-too.rs")));
    worker.send(version(4, "gone.rs"));
    let found = || match next(&worker) {
        Resp::LineFound { seq, path, line } => (seq, path, line),
        _ => panic!("no line was answered"),
    };
    let (seq, path, line) = found();
    assert_eq!((seq, path.as_str()), (2, "lib.rs"));
    assert!(matches!(line, Some(1 | 2)), "{line:?}");
    assert_eq!(found(), (3, "gone.rs".to_string(), None));
    assert_eq!(found(), (5, "lib.rs".to_string(), line));
    assert_eq!(found(), (6, "gone.rs".to_string(), None));
    assert!(matches!(
        next(&worker),
        Resp::Error {
            seq: 4,
            task: WorkerTask::Source,
            ..
        }
    ));
}

#[test]
fn the_diff_of_a_file_in_a_commit_leaves_the_review_as_it_is() {
    let dir = repo();
    std::fs::write(dir.path().join("lib.rs"), "// top\npub fn one() {}\n").unwrap();
    let worker = spawn(dir.path());
    let ask = |seq: u64, path: &str| WorkerReq::LoadCommitFile {
        seq,
        path: path.to_string(),
        rev: "HEAD".to_string(),
        row: None,
        diff_opts: DiffOptions::default(),
        allow_large: false,
    };
    worker.send(ask(1, "lib.rs"));
    let Resp::FileLoaded {
        seq: 1,
        focused,
        new_syntax: 7,
        behind: false,
        ..
    } = next(&worker)
    else {
        panic!("the diff of the commit");
    };
    // The commit added the lines after the third one; the line on top is not in it.
    assert_eq!((focused.stat.additions, focused.stat.deletions), (4, 0));
    assert!(!focused.blobs.new_text.contains("// top"));

    worker.send(ask(2, "gone.rs"));
    assert!(matches!(
        next(&worker),
        Resp::Error {
            seq: 2,
            task: WorkerTask::File,
            ..
        }
    ));

    // What is asked next is of the review again.
    worker.send(WorkerReq::ListRepoFiles {
        seq: 3,
        target: DiffTarget::BranchAndWorkingTree,
    });
    assert!(matches!(
        next(&worker),
        Resp::RepoFilesLoaded { seq: 3, .. }
    ));
}
