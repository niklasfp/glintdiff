//! The live history of a scratch repository: the commit log and its filters and pages, one
//! commit in full, a file's history across a rename, and the dossier of a file.
//!
//! Every repository is made in a temporary directory and read through the public API only.

use std::path::Path;
use std::process::Command;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::classify::TriageBucket;
use glintdiff_core::git::{DiffTarget, FileChangeKind};
use glintdiff_core::history::{
    CommitLog, CommitLogQuery, CommitScope, HistoryCursor, clip_bytes, commit_log_capped,
    file_history_capped, language_label, parse_trailers,
};
use glintdiff_core::providers::github::GitHubRepoRef;
use glintdiff_core::references::LinkResolver;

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

fn git_as(dir: &Path, args: &[&str], name: &str, email: &str, date: &str) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", name)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_COMMITTER_NAME", name)
        .env("GIT_COMMITTER_EMAIL", email)
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(repo: &Path, path: &str, content: impl AsRef<[u8]>) {
    let full = repo.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, content).unwrap();
}

fn init(dir: &Path) {
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Tester"]);
    git(dir, &["config", "user.email", "tester@example.com"]);
}

/// A commit at a fixed minute after a fixed start, so the walk's order never depends on when
/// the test runs.
fn git_at(dir: &Path, step: usize, message: &str) {
    let date = format!(
        "2024-05-01T{:02}:{:02}:{:02}Z",
        10 + step / 3600,
        (step / 60) % 60,
        step % 60
    );
    git_as(
        dir,
        &["commit", "-m", message],
        "Tester",
        "tester@example.com",
        &date,
    );
}

/// A repository whose history forks and merges: side branches merged back with `--no-ff`,
/// many commits on `main`, and one file renamed after 120 commits so its history crosses the
/// rename and fills more than two pages. Every commit has its own second.
fn forked_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "src/tracked.rs", "0\n");
    write(repo, "README.md", "# Demo\n");
    git(repo, &["add", "."]);
    git_at(repo, 0, "base");
    let mut step = 1;
    for side in 0..8 {
        let branch = format!("side{side}");
        git(repo, &["checkout", "-b", &branch, "main"]);
        for i in 0..3 {
            write(
                repo,
                &format!("src/side{side}_{i}.rs"),
                format!("{side}-{i}\n"),
            );
            git(repo, &["add", "."]);
            git_at(repo, step, &format!("side {side} {i}"));
            step += 1;
        }
        git(repo, &["checkout", "main"]);
        let out = Command::new("git")
            .args([
                "merge",
                "--no-ff",
                "-m",
                &format!("Merge side{side}"),
                &branch,
            ])
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .env(
                "GIT_AUTHOR_DATE",
                format!(
                    "2024-05-01T{:02}:{:02}:{:02}Z",
                    10 + step / 3600,
                    (step / 60) % 60,
                    step % 60
                ),
            )
            .env(
                "GIT_COMMITTER_DATE",
                format!(
                    "2024-05-01T{:02}:{:02}:{:02}Z",
                    10 + step / 3600,
                    (step / 60) % 60,
                    step % 60
                ),
            )
            .output()
            .expect("git merge");
        assert!(
            out.status.success(),
            "git merge failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        step += 1;
    }
    for i in 0..120 {
        write(repo, "src/tracked.rs", format!("touch {i}\n"));
        git(repo, &["add", "."]);
        git_at(repo, step, &format!("Touch {i}"));
        step += 1;
    }
    git(repo, &["mv", "src/tracked.rs", "src/renamed.rs"]);
    git_at(repo, step, "Rename the tracked file");
    step += 1;
    for i in 0..60 {
        write(repo, "src/renamed.rs", format!("renamed {i}\n"));
        git(repo, &["add", "."]);
        git_at(repo, step, &format!("Touch renamed {i}"));
        step += 1;
    }
    dir
}

/// A repository with a commit that has a body and trailers, a squash commit, and a merge
/// commit whose subject names its pull request.
fn history_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "src/lib.rs", "pub fn alpha() -> i32 {\n    1\n}\n");
    write(repo, "README.md", "# Demo\n");
    git(repo, &["add", "."]);
    git_as(
        repo,
        &[
            "commit",
            "-m",
            "Start the crate\n\nA body that says what it does.\n\nFixes: PROJ-1\nReviewed-by: Ada <ada@example.com>\nCo-authored-by: Ada <ada@example.com>\nCo-authored-by: Grace <grace@example.com>\n",
        ],
        "Tester",
        "tester@example.com",
        "2024-01-01T10:00:00Z",
    );
    git(repo, &["checkout", "-b", "feature"]);
    write(
        repo,
        "src/lib.rs",
        "pub fn alpha() -> i32 {\n    2\n}\n\npub fn beta() -> i32 {\n    3\n}\n",
    );
    git(repo, &["add", "."]);
    git_as(
        repo,
        &["commit", "-m", "Add beta (#42)"],
        "Other Dev",
        "old@example.com",
        "2024-01-02T10:00:00Z",
    );
    git(repo, &["checkout", "main"]);
    write(repo, "src/extra.rs", "pub fn extra() {}\n");
    git(repo, &["add", "."]);
    git_as(
        repo,
        &["commit", "-m", "Main side"],
        "Tester",
        "tester@example.com",
        "2024-01-03T10:00:00Z",
    );
    git_as(
        repo,
        &[
            "merge",
            "--no-ff",
            "feature",
            "-m",
            "Merge pull request #42 from acme/feature",
        ],
        "Tester",
        "tester@example.com",
        "2024-01-04T10:00:00Z",
    );
    // The mailmap folds the second author's old address into their proper one.
    write(
        repo,
        ".mailmap",
        "Other Dev <dev@example.com> <old@example.com>\n",
    );
    git(repo, &["add", ".mailmap"]);
    git_as(
        repo,
        &["commit", "-m", "Add a mailmap"],
        "Tester",
        "tester@example.com",
        "2024-01-05T10:00:00Z",
    );
    dir
}

fn links() -> LinkResolver {
    LinkResolver::new(
        Vec::new(),
        Some(GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "platform".into(),
        }),
    )
}

#[test]
fn the_commit_log_lists_the_head_newest_first_with_decorations_and_pull_requests() {
    let dir = history_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let page = ws
        .commit_log(&CommitLogQuery::default(), None, &links())
        .unwrap();
    assert!(!page.truncated);
    assert!(page.next.is_none());
    let subjects: Vec<&str> = page.entries.iter().map(|e| e.subject.as_str()).collect();
    assert_eq!(
        subjects,
        [
            "Add a mailmap",
            "Merge pull request #42 from acme/feature",
            "Main side",
            "Add beta (#42)",
            "Start the crate",
        ]
    );
    // The head branch is decorated, and the merge commit is a merge.
    assert!(
        page.entries[0]
            .refs
            .iter()
            .any(|r| r.kind == glintdiff_core::history::RefKind::Head && r.name.contains("main"))
    );
    assert!(page.entries[1].is_merge());
    // The squash commit and the merge commit name their pull request, with its link.
    let squash = &page.entries[3];
    assert_eq!(squash.pull_request.as_ref().unwrap().key, "#42");
    assert_eq!(
        squash.pull_request.as_ref().unwrap().url.as_deref(),
        Some("https://github.com/acme/platform/issues/42")
    );
    let merge = &page.entries[1];
    assert_eq!(merge.pull_request.as_ref().unwrap().key, "#42");
    // The mailmap canonicalizes the author of the squash commit.
    assert_eq!(squash.author_name, "Other Dev");
    assert_eq!(squash.author_email, "dev@example.com");
    assert_eq!(page.entries[4].author_email, "tester@example.com");
}

#[test]
fn the_log_filters_by_text_and_hides_merges() {
    let dir = history_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let query = CommitLogQuery {
        text: "beta".into(),
        ..CommitLogQuery::default()
    };
    let page = ws.commit_log(&query, None, &links()).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].subject, "Add beta (#42)");

    // The author filter reads the canonicalized mailmap address.
    let query = CommitLogQuery {
        text: "dev@example.com".into(),
        ..CommitLogQuery::default()
    };
    let page = ws.commit_log(&query, None, &links()).unwrap();
    assert_eq!(page.entries.len(), 1);

    // The body is part of the message filter.
    let query = CommitLogQuery {
        text: "what it does".into(),
        ..CommitLogQuery::default()
    };
    let page = ws.commit_log(&query, None, &links()).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].subject, "Start the crate");

    let query = CommitLogQuery {
        hide_merges: true,
        ..CommitLogQuery::default()
    };
    let page = ws.commit_log(&query, None, &links()).unwrap();
    assert!(page.entries.iter().all(|entry| !entry.is_merge()));
    assert_eq!(page.entries.len(), 4);
}

#[test]
fn all_branches_lists_both_tips_and_a_selected_ref_its_own_history() {
    let dir = history_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let page = ws
        .commit_log(
            &CommitLogQuery::first(CommitScope::AllBranches),
            None,
            &links(),
        )
        .unwrap();
    // The feature branch's squash commit is reachable from the merge anyway, and the branch
    // itself is decorated.
    assert!(
        page.entries
            .iter()
            .any(|entry| entry.subject == "Add beta (#42)"
                && entry.refs.iter().any(|r| r.name.contains("feature")))
    );
    let page = ws
        .commit_log(
            &CommitLogQuery::first(CommitScope::Ref("refs/heads/feature".into())),
            None,
            &links(),
        )
        .unwrap();
    let subjects: Vec<&str> = page.entries.iter().map(|e| e.subject.as_str()).collect();
    assert_eq!(subjects, ["Add beta (#42)", "Start the crate"]);
}

#[test]
fn the_commit_log_pages_with_a_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    for i in 0..205 {
        write(repo, "file.txt", format!("{i}\n"));
        git(repo, &["add", "."]);
        git_as(
            repo,
            &["commit", "-m", &format!("Commit {i}")],
            "Tester",
            "tester@example.com",
            &format!("2024-02-01T10:{:02}:{:02}Z", i / 60, i % 60),
        );
    }
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let first = ws
        .commit_log(&CommitLogQuery::default(), None, &links())
        .unwrap();
    assert_eq!(first.entries.len(), 200);
    let cursor = first.next.unwrap();
    let second = ws
        .commit_log(
            &CommitLogQuery {
                cursor: Some(cursor),
                ..CommitLogQuery::default()
            },
            None,
            &links(),
        )
        .unwrap();
    assert_eq!(second.entries.len(), 5);
    assert!(second.next.is_none());
    assert_eq!(second.entries[0].subject, "Commit 4");
    // No commit appears on both pages.
    let first_oids: std::collections::HashSet<&str> =
        first.entries.iter().map(|e| e.oid.as_str()).collect();
    assert!(
        second
            .entries
            .iter()
            .all(|entry| !first_oids.contains(entry.oid.as_str()))
    );
}

#[test]
fn a_commit_detail_has_its_message_trailers_parents_and_files() {
    let dir = history_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let log = ws
        .commit_log(
            &CommitLogQuery::first(CommitScope::AllBranches),
            None,
            &links(),
        )
        .unwrap();
    let oid = log
        .entries
        .iter()
        .find(|entry| entry.subject.starts_with("Start the crate"))
        .unwrap()
        .oid
        .clone();
    let detail = ws.commit_detail(&oid, &links()).unwrap();
    assert!(detail.subject.starts_with("Start the crate"));
    assert!(detail.message.contains("A body that says what it does."));
    assert_eq!(detail.trailers.len(), 4);
    assert_eq!(detail.trailers[0].token, "Fixes");
    assert_eq!(detail.trailers[0].value, "PROJ-1");
    assert_eq!(detail.trailers[1].token, "Reviewed-by");
    assert_eq!(detail.trailers[2].token, "Co-authored-by");
    assert_eq!(detail.trailers[3].token, "Co-authored-by");
    assert!(detail.parents.is_empty());
    let mut paths: Vec<&str> = detail.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["README.md", "src/lib.rs"]);
    assert!(detail.files.iter().all(|f| !f.stats_pending));
    let lib = detail
        .files
        .iter()
        .find(|f| f.path == "src/lib.rs")
        .unwrap();
    assert_eq!(lib.kind, FileChangeKind::Added);
    assert_eq!(lib.additions, 3);

    // The merge commit has two parents and diffs against its first.
    let merge = log
        .entries
        .iter()
        .find(|entry| entry.subject.starts_with("Merge pull request"))
        .unwrap()
        .oid
        .clone();
    let detail = ws.commit_detail(&merge, &links()).unwrap();
    assert_eq!(detail.parents.len(), 2);
    assert_eq!(detail.pull_request.as_ref().unwrap().key, "#42");
}

/// The refs of the repository are read once for the commits that are opened one after another,
/// and again when the review is.
#[test]
fn the_names_at_a_commit_are_the_ones_of_when_the_review_was_read() {
    let dir = history_repo();
    let target = DiffTarget::BranchAndWorkingTree;
    let mut ws = ReviewWorkspace::open(dir.path(), None, target).unwrap();
    let query = CommitLogQuery::default();
    let page = ws.commit_log(&query, None, &links()).unwrap();
    let oid = page.entries[0].oid.clone();
    git(dir.path(), &["branch", "made-later", &oid]);
    let named = |ws: &ReviewWorkspace| {
        let detail = ws.commit_detail(&oid, &links()).unwrap();
        let page = ws.commit_log(&query, None, &links()).unwrap();
        let of = |refs: &[glintdiff_core::history::RefDecoration]| {
            refs.iter().any(|name| name.name == "made-later")
        };
        (of(&detail.refs), of(&page.entries[0].refs))
    };
    assert_eq!(named(&ws), (false, false));
    ws.reload(None).unwrap();
    assert_eq!(named(&ws), (true, true));
}

#[test]
fn a_file_history_follows_a_rename_and_pages() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(
        repo,
        "src/old_name.rs",
        "pub fn alpha() -> i32 {\n    1\n}\n",
    );
    git(repo, &["add", "."]);
    git_as(
        repo,
        &["commit", "-m", "Add the module"],
        "Tester",
        "tester@example.com",
        "2024-03-01T10:00:00Z",
    );
    // Rename it, editing a little so the rename is paired by similarity rather than identity.
    std::fs::rename(repo.join("src/old_name.rs"), repo.join("src/new_name.rs")).unwrap();
    write(
        repo,
        "src/new_name.rs",
        "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n",
    );
    git(repo, &["add", "-A"]);
    git_as(
        repo,
        &["commit", "-m", "Rename the module"],
        "Tester",
        "tester@example.com",
        "2024-03-02T10:00:00Z",
    );
    write(
        repo,
        "src/new_name.rs",
        "pub fn alpha() -> i32 {\n    9\n}\n",
    );
    git(repo, &["add", "-A"]);
    git_as(
        repo,
        &["commit", "-m", "Change the module"],
        "Tester",
        "tester@example.com",
        "2024-03-03T10:00:00Z",
    );
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let page = ws
        .file_history("src/new_name.rs", None, None, &links())
        .unwrap();
    let subjects: Vec<&str> = page.entries.iter().map(|e| e.subject.as_str()).collect();
    assert_eq!(
        subjects,
        ["Change the module", "Rename the module", "Add the module"]
    );
    match &page.entries[1].kind {
        FileChangeKind::Renamed { from, .. } => assert_eq!(from, "src/old_name.rs"),
        other => panic!("the rename is listed as {other:?}"),
    }
    assert_eq!(page.entries[1].old_path.as_deref(), Some("src/old_name.rs"));
    assert_eq!(page.entries[2].path, "src/old_name.rs");
    assert_eq!(page.entries[2].kind, FileChangeKind::Added);
}

#[test]
fn a_cut_file_history_can_be_continued() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    for i in 0..55 {
        write(repo, "file.txt", format!("{i}\n"));
        git(repo, &["add", "."]);
        git_as(
            repo,
            &["commit", "-m", &format!("Touch {i}")],
            "Tester",
            "tester@example.com",
            &format!("2024-04-01T10:{:02}:{:02}Z", i / 60, i % 60),
        );
    }
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let mut cursor = None;
    let mut total = 0usize;
    let mut pages = 0usize;
    loop {
        let page = file_history_capped(
            &ws.git,
            ws.context.head_oid.as_deref(),
            "file.txt",
            cursor,
            &links(),
            10,
        )
        .unwrap();
        total += page.entries.len();
        pages += 1;
        if let Some(next) = page.next {
            cursor = Some(next);
            assert!(
                !page.entries.is_empty(),
                "a cut page before the file begins"
            );
        } else {
            assert!(!page.truncated);
            break;
        }
        assert!(pages < 20, "the walk does not continue");
    }
    assert_eq!(total, 55);
}

#[test]
fn a_file_history_pages_until_the_file_begins() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    for i in 0..55 {
        write(repo, "file.txt", format!("{i}\n"));
        git(repo, &["add", "."]);
        git_as(
            repo,
            &["commit", "-m", &format!("Touch {i}")],
            "Tester",
            "tester@example.com",
            &format!("2024-04-01T10:{:02}:{:02}Z", i / 60, i % 60),
        );
    }
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let first = ws.file_history("file.txt", None, None, &links()).unwrap();
    assert!(!first.truncated);
    assert_eq!(first.entries.len(), 50);
    let cursor = first.next.unwrap();
    let second = ws
        .file_history("file.txt", Some(cursor), None, &links())
        .unwrap();
    assert_eq!(second.entries.len(), 5);
    assert!(second.next.is_none());
}

#[test]
fn a_cut_log_says_so_and_has_no_cursor_for_a_page_it_did_not_read() {
    let dir = history_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let page = commit_log_capped(
        &ws.git,
        ws.context.head_oid.as_deref(),
        &CommitLogQuery::default(),
        &links(),
        2,
    )
    .unwrap();
    assert!(page.truncated);
    assert_eq!(page.entries.len(), 2);
    assert!(page.next.is_none());
}

#[test]
fn a_shallow_clone_reads_its_boundary_commit() {
    let source = tempfile::tempdir().unwrap();
    let repo = source.path();
    init(repo);
    write(repo, "file.txt", "one\n");
    git(repo, &["add", "."]);
    git_as(
        repo,
        &["commit", "-m", "First"],
        "Tester",
        "tester@example.com",
        "2024-05-01T10:00:00Z",
    );
    write(repo, "file.txt", "two\n");
    git(repo, &["add", "."]);
    git_as(
        repo,
        &["commit", "-m", "Second"],
        "Tester",
        "tester@example.com",
        "2024-05-02T10:00:00Z",
    );
    let shallow = tempfile::tempdir().unwrap();
    let clone = shallow.path().join("clone");
    let url = format!("file://{}", repo.display());
    let out = Command::new("git")
        .args(["clone", "--depth", "1", &url, clone.to_str().unwrap()])
        .output()
        .expect("git clone");
    assert!(
        out.status.success(),
        "git clone failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ws = ReviewWorkspace::open(&clone, None, DiffTarget::BranchAndWorkingTree).unwrap();
    // The boundary commit's parent is not in the clone: the file's row is its addition, and
    // the walk ends there instead of failing.
    let page = ws.file_history("file.txt", None, None, &links()).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].kind, FileChangeKind::Added);
    let dossier = ws.file_dossier("file.txt", None, &links()).unwrap();
    assert_eq!(dossier.commits.len(), 1);
    let oid = ws.context.head_oid.clone().unwrap();
    let detail = ws.commit_detail(&oid, &links()).unwrap();
    assert!(detail.files.iter().any(|file| file.path == "file.txt"));
}

#[test]
fn an_unborn_repository_has_no_history() {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path());
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    assert!(
        ws.commit_log(&CommitLogQuery::default(), None, &links())
            .unwrap()
            .entries
            .is_empty()
    );
    let page = ws.file_history("file.txt", None, None, &links()).unwrap();
    assert!(page.entries.is_empty());
}

#[test]
fn a_file_history_matches_git_follow_through_a_side_branch_rename() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "src/old.rs", "pub fn alpha() -> i32 {\n    1\n}\n");
    git(repo, &["add", "."]);
    git_as(
        repo,
        &["commit", "-m", "Add the module"],
        "Tester",
        "tester@example.com",
        "2024-06-01T10:00:00Z",
    );
    git(repo, &["checkout", "-b", "side"]);
    std::fs::rename(repo.join("src/old.rs"), repo.join("src/new.rs")).unwrap();
    write(
        repo,
        "src/new.rs",
        "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n",
    );
    git(repo, &["add", "-A"]);
    git_as(
        repo,
        &["commit", "-m", "Rename and edit the module"],
        "Other Dev",
        "other@example.com",
        "2024-06-02T10:00:00Z",
    );
    git(repo, &["checkout", "main"]);
    write(repo, "README.md", "# Demo\n");
    git(repo, &["add", "."]);
    git_as(
        repo,
        &["commit", "-m", "Main side change"],
        "Tester",
        "tester@example.com",
        "2024-06-03T10:00:00Z",
    );
    git_as(
        repo,
        &["merge", "--no-ff", "side", "-m", "Merge side"],
        "Merger",
        "merger@example.com",
        "2024-06-04T10:00:00Z",
    );
    let expected = Command::new("git")
        .args(["log", "--follow", "--format=%s", "--", "src/new.rs"])
        .current_dir(repo)
        .output()
        .expect("git log --follow");
    assert!(expected.status.success());
    let expected_text = String::from_utf8_lossy(&expected.stdout);
    let expected: Vec<&str> = expected_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let page = ws.file_history("src/new.rs", None, None, &links()).unwrap();
    let subjects: Vec<&str> = page.entries.iter().map(|e| e.subject.as_str()).collect();
    assert_eq!(subjects, expected);
    // The merge left the file as the side branch had it: the merger is no contributor.
    let dossier = ws.file_dossier("src/new.rs", None, &links()).unwrap();
    assert!(
        dossier
            .contributors
            .iter()
            .all(|contributor| contributor.name != "Merger")
    );
}

#[test]
fn a_history_can_be_read_at_another_revision() {
    let dir = history_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let log = ws
        .commit_log(
            &CommitLogQuery::first(CommitScope::AllBranches),
            None,
            &links(),
        )
        .unwrap();
    let first = log
        .entries
        .iter()
        .find(|entry| entry.subject.starts_with("Start the crate"))
        .expect("the first commit")
        .oid
        .clone();
    // The log at that revision holds that commit and nothing after it.
    let page = ws
        .commit_log(&CommitLogQuery::default(), Some(&first), &links())
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].subject, "Start the crate");
    let history = ws
        .file_history("src/lib.rs", None, Some(&first), &links())
        .unwrap();
    let subjects: Vec<&str> = history.entries.iter().map(|e| e.subject.as_str()).collect();
    assert_eq!(subjects, ["Start the crate"]);
}

#[test]
fn the_dossier_names_what_the_file_is_and_who_wrote_it() {
    let dir = history_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let dossier = ws.file_dossier("src/lib.rs", None, &links()).unwrap();
    assert_eq!(dossier.language.as_deref(), Some("Rust"));
    assert!(!dossier.binary);
    assert_eq!(dossier.lines, Some(7));
    assert_eq!(dossier.bucket, TriageBucket::Source);
    let subjects: Vec<&str> = dossier.commits.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, ["Add beta (#42)", "Start the crate"]);
    assert!(dossier.contributors.iter().any(|c| c.name == "Tester"));
    assert!(dossier.contributors.iter().any(|c| c.name == "Other Dev"));
    // The co-author of the first commit is a contributor too.
    assert!(dossier.contributors.iter().any(|c| c.name == "Ada"));
    // Every `Co-authored-by` counts, not only the first.
    assert!(dossier.contributors.iter().any(|c| c.name == "Grace"));
}

#[test]
fn a_dossier_of_an_older_commit_is_of_the_file_as_it_was_there() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "old.txt", "one\ntwo\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "Add it"]);
    write(repo, "old.txt", "one\n");
    git(repo, &["commit", "-am", "Shorten it"]);
    git(repo, &["mv", "old.txt", "new.txt"]);
    git(repo, &["commit", "-m", "Rename it"]);
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    // The working tree has no file of that name any more.
    for (rev, lines, commits) in [("HEAD~1", 1, 2), ("HEAD~2", 2, 1)] {
        let dossier = ws.file_dossier("old.txt", Some(rev), &links()).unwrap();
        assert_eq!(dossier.lines, Some(lines), "{rev}");
        assert_eq!(dossier.commits.len(), commits, "{rev}");
    }
}

#[test]
fn a_detached_head_decorates_the_commit_it_points_at() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "file.txt", "one\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "Only commit"]);
    let oid = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .unwrap();
    let oid = String::from_utf8_lossy(&oid.stdout).trim().to_string();
    git(repo, &["checkout", "--detach", &oid]);
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let page = ws
        .commit_log(
            &CommitLogQuery::first(CommitScope::AllBranches),
            None,
            &links(),
        )
        .unwrap();
    let head = page
        .entries
        .iter()
        .find(|entry| entry.oid == oid)
        .expect("the head commit");
    assert!(
        head.refs
            .iter()
            .any(|r| r.kind == glintdiff_core::history::RefKind::Head && r.name == "HEAD")
    );
}

#[test]
fn a_bare_url_is_not_a_trailer() {
    assert!(parse_trailers("Subject\n\nhttps://example.com/issue-7").is_empty());
    assert!(parse_trailers("Subject\n\nSee https://example.com/issue-7").is_empty());
}

#[test]
fn a_merge_request_without_a_remote_is_not_linked() {
    let resolver = LinkResolver::default();
    assert!(resolver.merge_request_reference("Title (#12)").is_none());
}

#[test]
fn an_author_who_is_also_a_co_author_counts_once() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "file.txt", "one\n");
    git(repo, &["add", "."]);
    git_as(
        repo,
        &[
            "commit",
            "-m",
            "The change\n\nCo-authored-by: Tester <tester@example.com>",
        ],
        "Tester",
        "tester@example.com",
        "2024-07-01T10:00:00Z",
    );
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let dossier = ws.file_dossier("file.txt", None, &links()).unwrap();
    let tester = dossier
        .contributors
        .iter()
        .find(|contributor| contributor.name == "Tester")
        .expect("the author");
    assert_eq!(tester.commits, 1);
}

#[test]
fn a_dossier_of_a_markdown_file_names_its_language() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "README.md", "# Demo\n\nSome text.\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "Add a readme"]);
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let dossier = ws.file_dossier("README.md", None, &links()).unwrap();
    assert_eq!(dossier.language.as_deref(), Some("Markdown"));
    assert_eq!(dossier.lines, Some(3));
    assert_eq!(dossier.bucket, TriageBucket::Docs);
}

#[test]
fn a_merge_and_a_body_are_not_mistaken_for_a_pull_request_in_text() {
    let resolver = links();
    assert!(
        resolver
            .merge_request_reference("Mention #12 in prose")
            .is_none()
    );
    assert_eq!(
        resolver.merge_request_reference("Title (#12)").unwrap().key,
        "#12"
    );
}

#[test]
fn the_public_helpers_agree_with_the_module() {
    assert_eq!(language_label("x.py"), Some("Python"));
    assert_eq!(clip_bytes("a b c", 4), "a b");
    assert_eq!(parse_trailers("S\n\nCloses: #1\n")[0].token, "Closes");
    let _ = HistoryCursor::default();
    let mut log = CommitLog::new(CommitScope::Head);
    log.next = Some(HistoryCursor {
        skip: 3,
        ..HistoryCursor::default()
    });
    log.loading = true;
    assert!(log.more().is_none());
    log.loading = false;
    assert!(log.more().is_some());
}

/// The oids the log lists when it is read page by page. With `resume`, each page continues the
/// saved walk; without it, the cursor's frontier is dropped and every page re-walks from the
/// tips, skipping the rows shown (which is one unbounded walk cut at page boundaries).
fn log_through_pages(ws: &ReviewWorkspace, resume: bool) -> Vec<String> {
    let mut cursor = None;
    let mut oids = Vec::new();
    let mut pages = 0;
    loop {
        let query = CommitLogQuery {
            cursor: cursor.clone(),
            ..CommitLogQuery::default()
        };
        let page = ws.commit_log(&query, None, &links()).unwrap();
        oids.extend(page.entries.iter().map(|entry| entry.oid.clone()));
        pages += 1;
        assert!(pages < 20, "the log does not end");
        match page.next {
            Some(next) => {
                cursor = Some(if resume {
                    next
                } else {
                    HistoryCursor {
                        frontier: Vec::new(),
                        start: None,
                        ..next
                    }
                });
            }
            None => break,
        }
    }
    assert!(pages > 1, "more than one page");
    oids
}

#[test]
fn a_resumed_log_walks_the_same_commits_as_one_unbounded_walk() {
    let dir = forked_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let resumed = log_through_pages(&ws, true);
    let rewritten = log_through_pages(&ws, false);
    assert_eq!(resumed, rewritten);
    assert!(resumed.len() > 200, "{} commits", resumed.len());

    // The cursor really continues the walk: it lists the queued commits, not a row count.
    let first = ws
        .commit_log(&CommitLogQuery::default(), None, &links())
        .unwrap();
    let next = first.next.expect("a second page");
    assert!(!next.frontier.is_empty(), "{next:?}");
    assert!(next.start.is_some(), "{next:?}");
}

/// The oids of a file's history, page by page, with or without the saved walk.
fn file_through_pages(ws: &ReviewWorkspace, path: &str, resume: bool) -> Vec<(String, String)> {
    let mut cursor = None;
    let mut rows = Vec::new();
    let mut pages = 0;
    loop {
        let page = ws
            .file_history(path, cursor.clone(), None, &links())
            .unwrap();
        rows.extend(
            page.entries
                .iter()
                .map(|entry| (entry.oid.clone(), entry.kind.badge().to_string())),
        );
        pages += 1;
        assert!(pages < 20, "the history does not end");
        match page.next {
            Some(next) => {
                cursor = Some(if resume {
                    next
                } else {
                    HistoryCursor {
                        frontier: Vec::new(),
                        start: None,
                        ..next
                    }
                });
            }
            None => break,
        }
    }
    assert!(pages > 1, "more than one page");
    rows
}

#[test]
fn a_resumed_file_history_walks_the_same_commits_across_a_rename() {
    let dir = forked_repo();
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let resumed = file_through_pages(&ws, "src/renamed.rs", true);
    let rewritten = file_through_pages(&ws, "src/renamed.rs", false);
    assert_eq!(resumed, rewritten);
    assert!(resumed.len() > 50, "{} rows", resumed.len());
    // The walk crossed the rename: the old name is listed as the file's change before it.
    let first = ws
        .file_history("src/renamed.rs", None, None, &links())
        .unwrap();
    assert!(
        first
            .entries
            .iter()
            .chain(
                ws.file_history("src/renamed.rs", first.next, None, &links())
                    .unwrap()
                    .entries
                    .iter()
            )
            .any(|entry| matches!(&entry.kind, FileChangeKind::Renamed { from, .. } if from == "src/tracked.rs"))
    );
}

#[test]
fn one_file_history_press_reaches_a_file_touched_long_ago() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "file.txt", "0\n");
    git(repo, &["add", "."]);
    git_at(repo, 0, "Add the file");
    for i in 1..40 {
        write(repo, "other.txt", format!("{i}\n"));
        git(repo, &["add", "."]);
        git_at(repo, i, &format!("Other {i}"));
    }
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let head = ws.context.head_oid.as_deref();
    // One press reads until it has a row, however far back the file was touched.
    let page = file_history_capped(&ws.git, head, "file.txt", None, &links(), 40).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert!(page.next.is_none());
    assert!(!page.truncated);
    // A budget that runs out before the file is not the end: the cursor continues the walk.
    let first = file_history_capped(&ws.git, head, "file.txt", None, &links(), 30).unwrap();
    assert!(first.entries.is_empty());
    assert!(first.truncated);
    let second = file_history_capped(&ws.git, head, "file.txt", first.next, &links(), 30).unwrap();
    assert_eq!(second.entries.len(), 1);
}

#[test]
fn a_detached_head_is_decorated_on_a_commit_no_branch_points_at() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "a.txt", "one\n");
    git(repo, &["add", "."]);
    git_at(repo, 0, "First");
    write(repo, "a.txt", "two\n");
    git(repo, &["add", "."]);
    git_at(repo, 1, "Second");
    git(repo, &["checkout", "--detach", "HEAD~1"]);
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let page = ws
        .commit_log(&CommitLogQuery::default(), None, &links())
        .unwrap();
    let first = page.entries.first().expect("the detached commit");
    assert_eq!(first.subject, "First");
    assert!(
        first
            .refs
            .iter()
            .any(|decoration| decoration.kind == glintdiff_core::history::RefKind::Head)
    );
}
