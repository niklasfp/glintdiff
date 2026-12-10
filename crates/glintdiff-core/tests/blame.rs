//! The blame gutter of a scratch repository: the commit of each line, renames and
//! `.mailmap`, the working tree's uncommitted edits, a parent commit, and the bounds.
//!
//! Every repository is made in a temporary directory and read through the public API only.

use std::path::Path;
use std::process::Command;

use glintdiff_core::MAX_FILE_BYTES;
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::blame::{
    BlameAge, BlameJob, BlameRequest, BlameRun, MAX_BLAME_LINES, blame_file,
};
use glintdiff_core::git::DiffTarget;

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

fn commit(repo: &Path, message: &str, name: &str, email: &str, date: &str) {
    git(repo, &["add", "."]);
    git_as(repo, &["commit", "-m", message], name, email, date);
}

/// A repository whose file was written by two people, the second through an address the
/// `.mailmap` folds into their proper one.
fn two_authors() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "src/lib.rs", "one\ntwo\nthree\nfour\n");
    commit(
        repo,
        "Start the file",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    write(repo, "src/lib.rs", "one\nTWO\nthree\nfour\n");
    commit(
        repo,
        "Change the second line (#7)",
        "Old Name",
        "old@example.com",
        "2024-01-02T10:00:00Z",
    );
    write(
        repo,
        ".mailmap",
        "Grace Hopper <grace@example.com> <old@example.com>\n",
    );
    commit(
        repo,
        "Add a mailmap",
        "Tester",
        "tester@example.com",
        "2024-01-03T10:00:00Z",
    );
    dir
}

fn open(dir: &Path) -> ReviewWorkspace {
    ReviewWorkspace::open(dir, None, DiffTarget::BranchAndWorkingTree).unwrap()
}

fn now() -> i64 {
    // Well after every commit above, so the age buckets are deterministic.
    1_800_000_000
}

fn blame(repo: &ReviewWorkspace, request: &BlameRequest) -> glintdiff_core::blame::BlameFile {
    blame_file(&repo.git, &repo.context, &repo.target, request, now()).unwrap()
}

#[test]
fn each_line_names_the_commit_and_author_that_wrote_it() {
    let dir = two_authors();
    let repo = open(dir.path());
    let file = blame(&repo, &BlameRequest::around("src/lib.rs", 1));
    assert!(file.working_tree);
    assert_eq!(file.first_line, 1);
    let first = file.at(1).unwrap().commit.as_ref().unwrap();
    assert_eq!(first.author_name, "Ada");
    assert_eq!(first.subject, "Start the file");
    assert_eq!(first.age, BlameAge::Older);
    let second = file.at(2).unwrap().commit.as_ref().unwrap();
    assert_eq!(second.author_name, "Grace Hopper");
    assert_eq!(second.author_email, "grace@example.com");
    assert_eq!(second.subject, "Change the second line (#7)");
    // Adjacent lines of one commit are one run.
    assert!(file.starts_run(1));
    assert!(file.starts_run(2));
    assert!(file.starts_run(3));
    assert!(!file.starts_run(4));
    assert_eq!(file.at(3).unwrap().author(), "Ada");
    assert_eq!(file.at(4).unwrap().author(), "Ada");
}

#[test]
fn uncommitted_edits_do_not_misattribute_the_lines_they_shift() {
    let dir = two_authors();
    let repo = open(dir.path());
    // Two lines inserted above, the blamed second line edited, and the last line removed.
    write(
        dir.path(),
        "src/lib.rs",
        "new above\nanother new\none\nTWO again\nthree\nfour\nfive\n",
    );
    let changed = blame(&repo, &BlameRequest::around("src/lib.rs", 1));
    assert_eq!(changed.lines.len(), 7);
    assert!(changed.at(1).unwrap().uncommitted);
    assert!(changed.at(2).unwrap().uncommitted);
    // The unchanged line keeps the commit that wrote it, although it moved down two lines.
    assert_eq!(changed.at(3).unwrap().author(), "Ada");
    assert_eq!(
        changed.at(3).unwrap().commit.as_ref().unwrap().subject,
        "Start the file"
    );
    // The edited second line is the working tree's own, and so is the line appended below.
    assert!(changed.at(4).unwrap().uncommitted);
    assert_eq!(changed.at(5).unwrap().author(), "Ada");
    assert_eq!(changed.at(6).unwrap().author(), "Ada");
    assert!(changed.at(7).unwrap().uncommitted);

    // Only an insertion above: every line below it keeps its blame.
    write(dir.path(), "src/lib.rs", "a\nb\none\nTWO\nthree\nfour\n");
    let inserted = blame(&repo, &BlameRequest::around("src/lib.rs", 1));
    assert!(inserted.at(1).unwrap().uncommitted);
    assert!(inserted.at(2).unwrap().uncommitted);
    assert_eq!(inserted.at(3).unwrap().author(), "Ada");
    assert_eq!(inserted.at(4).unwrap().author(), "Grace Hopper");
    assert_eq!(inserted.at(5).unwrap().author(), "Ada");
    assert!(!inserted.starts_run(6));
}

#[test]
fn a_deletion_above_keeps_the_blame_of_the_lines_below() {
    let dir = two_authors();
    let repo = open(dir.path());
    write(dir.path(), "src/lib.rs", "TWO\nthree\n");
    let file = blame(&repo, &BlameRequest::around("src/lib.rs", 1));
    assert_eq!(file.at(1).unwrap().author(), "Grace Hopper");
    assert_eq!(file.at(2).unwrap().author(), "Ada");
}

#[test]
fn a_rename_keeps_the_commits_of_the_old_path_and_peels_back_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "src/old_name.rs", "alpha\nbeta\ngamma\n");
    commit(
        repo,
        "Start it",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::rename(repo.join("src/old_name.rs"), repo.join("src/new_name.rs")).unwrap();
    // The rename commit changes a line too, so that line's own commit is the rename.
    write(repo, "src/new_name.rs", "alpha\nBETA\ngamma\n");
    commit(
        repo,
        "Rename the file",
        "Tester",
        "tester@example.com",
        "2024-01-02T10:00:00Z",
    );
    write(repo, "src/new_name.rs", "alpha\nBETA\ngamma\ndelta\n");
    commit(
        repo,
        "Add a line",
        "Tester",
        "tester@example.com",
        "2024-01-03T10:00:00Z",
    );

    let workspace = open(repo);
    let file = blame(&workspace, &BlameRequest::around("src/new_name.rs", 1));
    assert_eq!(file.at(1).unwrap().author(), "Ada");
    assert_eq!(
        file.at(1)
            .unwrap()
            .commit
            .as_ref()
            .unwrap()
            .path_at_commit
            .as_deref(),
        Some("src/old_name.rs"),
        "the line is credited at the path it had then"
    );
    // The line the rename commit changed has the parent's old name, so `gp` finds it.
    assert_eq!(
        file.at(2).unwrap().commit.as_ref().unwrap().subject,
        "Rename the file"
    );
    assert_eq!(
        file.at(2)
            .unwrap()
            .commit
            .as_ref()
            .unwrap()
            .path_at_commit
            .as_deref(),
        Some("src/old_name.rs")
    );
    assert_eq!(
        file.at(4).unwrap().commit.as_ref().unwrap().subject,
        "Add a line"
    );
    assert_eq!(
        file.at(4).unwrap().commit.as_ref().unwrap().path_at_commit,
        None
    );

    // Blaming the parent commit at the path the file had there shows the older version.
    let target = file.parent_target(2).unwrap();
    assert_eq!(target.path, "src/old_name.rs");
    let parent = blame(
        &workspace,
        &BlameRequest::at_rev(target.path, target.rev, 1),
    );
    assert_eq!(parent.lines.len(), 3);
    assert_eq!(parent.at(1).unwrap().author(), "Ada");
    assert_eq!(parent.at(4), None);
}

#[test]
fn a_file_a_commit_created_has_no_parent_version_to_blame() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "other.rs", "other\n");
    write(repo, "first.rs", "one\ntwo\n");
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    write(repo, "created.rs", "new\n");
    commit(
        repo,
        "Add a file",
        "Tester",
        "tester@example.com",
        "2024-01-02T10:00:00Z",
    );
    let workspace = open(repo);
    let file = blame(&workspace, &BlameRequest::around("created.rs", 1));
    let commit = file.at(1).unwrap().commit.as_ref().unwrap();
    assert_eq!(commit.subject, "Add a file");
    assert!(commit.parent.is_some());
    assert!(!commit.parent_has_file);
    assert_eq!(file.parent_target(1), None, "the parent has no such file");
    assert_eq!(file.at(1).unwrap().author(), "Tester");
}

#[test]
fn an_earlier_version_refuses_a_path_the_commit_does_not_have() {
    let dir = two_authors();
    let workspace = open(dir.path());
    let rev = workspace.context.head_oid.clone().unwrap();
    let error = workspace
        .load_source_file_at_rev("nope.rs", &rev, false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not in"), "{error}");
}

#[test]
fn a_viewport_over_a_large_uncommitted_deletion_blames_both_sides_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    let lines = |start: u32, end: u32| -> String {
        (start..=end).map(|line| format!("line {line}\n")).collect()
    };
    write(repo, "lib.rs", lines(1, 3000));
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let mut text: Vec<String> = (1..=3000).map(|line| format!("line {line}")).collect();
    text[449] = "line 450, changed".to_string();
    text[1549] = "line 1550, changed".to_string();
    write(repo, "lib.rs", format!("{}\n", text.join("\n")));
    commit(
        repo,
        "Change two lines",
        "Tester",
        "tester@example.com",
        "2024-01-02T10:00:00Z",
    );
    // The working tree drops 1,001 lines in the middle, between the two changed lines.
    let mut disk: Vec<String> = (1..=3000)
        .filter(|line| *line < 500 || *line > 1500)
        .map(|line| format!("line {line}"))
        .collect();
    disk[449] = "line 450, changed".to_string();
    disk[548] = "line 1550, changed".to_string();
    write(repo, "lib.rs", format!("{}\n", disk.join("\n")));

    let workspace = open(repo);
    let file = blame(&workspace, &BlameRequest::around("lib.rs", 550));
    assert_eq!(
        file.at(400).unwrap().commit.as_ref().unwrap().subject,
        "Start"
    );
    // The first line after the hole is line 1501 of the commit, unchanged by the second one.
    assert_eq!(
        file.at(500).unwrap().commit.as_ref().unwrap().subject,
        "Start"
    );
    assert_eq!(
        file.at(549).unwrap().commit.as_ref().unwrap().subject,
        "Change two lines"
    );
}

#[test]
fn line_endings_alone_mark_no_line_uncommitted() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "lib.rs", "one\ntwo\nthree\n");
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let workspace = open(repo);

    // CRLF in the working tree is the same content to the diff, and so is a file without its
    // final newline: every line keeps the commit that wrote it.
    for disk in [
        "one\r\ntwo\r\nthree\r\n",
        "one\ntwo\nthree",
        "one\r\ntwo\r\nthree",
    ] {
        write(repo, "lib.rs", disk);
        let file = blame(&workspace, &BlameRequest::around("lib.rs", 1));
        assert_eq!(file.lines.len(), 3, "{disk:?}");
        assert!(
            file.lines.iter().all(|line| !line.uncommitted),
            "{disk:?} is not a change: {file:?}"
        );
        assert!(file.lines.iter().all(|line| line.author() == "Ada"));
    }
}

#[test]
#[cfg(unix)]
fn a_symbolic_link_is_refused_and_no_target_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init(&repo);
    // A file larger than the load limit outside the repository, and a tracked link to it.
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "x\n".repeat(MAX_FILE_BYTES / 2 + 10)).unwrap();
    write(&repo, "other.rs", "other\n");
    std::os::unix::fs::symlink(&outside, repo.join("link.rs")).unwrap();
    git(&repo, &["add", "."]);
    commit(
        &repo,
        "Add a link",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let workspace = open(&repo);
    let error = blame_file(
        &workspace.git,
        &workspace.context,
        &workspace.target,
        &BlameRequest::around("link.rs", 1),
        now(),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("symbolic link"), "{error}");
}

#[test]
#[cfg(unix)]
fn a_regular_file_replaced_by_a_link_is_refused_like_the_link_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init(&repo);
    write(&repo, "lib.rs", "one\ntwo\n");
    commit(
        &repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "elsewhere\n").unwrap();
    std::fs::remove_file(repo.join("lib.rs")).unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("lib.rs")).unwrap();
    let workspace = open(&repo);
    let error = blame_file(
        &workspace.git,
        &workspace.context,
        &workspace.target,
        &BlameRequest::around("lib.rs", 1),
        now(),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("symbolic link"), "{error}");
}

#[test]
fn blame_parent_walks_a_chain_of_two_renames() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "a.rs", "one\ntwo\nthree\n");
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    std::fs::rename(repo.join("a.rs"), repo.join("b.rs")).unwrap();
    write(repo, "b.rs", "one\nTWO\nthree\n");
    commit(
        repo,
        "Rename a to b",
        "Tester",
        "tester@example.com",
        "2024-01-02T10:00:00Z",
    );
    std::fs::rename(repo.join("b.rs"), repo.join("c.rs")).unwrap();
    write(repo, "c.rs", "one\nTWO\nTHREE\n");
    commit(
        repo,
        "Rename b to c",
        "Tester",
        "tester@example.com",
        "2024-01-03T10:00:00Z",
    );

    let workspace = open(repo);
    let file = blame(&workspace, &BlameRequest::around("c.rs", 1));
    // Line 2 was changed by the a -> b commit: the parent it peels back to has `a.rs`.
    let first = file.parent_target(2).expect("a parent of line 2");
    assert_eq!(first.path, "a.rs", "{first:?}");
    let parent = blame(&workspace, &BlameRequest::at_rev(first.path, first.rev, 2));
    assert_eq!(parent.at(2).unwrap().author(), "Ada");

    // Line 3 was changed by the b -> c commit: it peels back to `b.rs`, and from there to
    // `a.rs` again.
    let second = file.parent_target(3).expect("a parent of line 3");
    assert_eq!(second.path, "b.rs", "{second:?}");
    let b_version = blame(
        &workspace,
        &BlameRequest::at_rev(second.path, second.rev, 2),
    );
    // Line 2 at `b.rs` was changed by the a -> b commit, whose parent has `a.rs`.
    let third = b_version.parent_target(2).expect("a parent of line 2 at b");
    assert_eq!(third.path, "a.rs", "{third:?}");
    let a_version = blame(&workspace, &BlameRequest::at_rev(third.path, third.rev, 1));
    assert_eq!(a_version.lines.len(), 3);
    assert_eq!(a_version.at(1).unwrap().author(), "Ada");
}

#[test]
fn a_request_never_returns_more_than_the_line_cap() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    let text: String = (1..=20_500).map(|line| format!("line {line}\n")).collect();
    write(repo, "big.rs", text);
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let workspace = open(repo);
    let file = blame(
        &workspace,
        &BlameRequest {
            path: "big.rs".into(),
            rev: None,
            range: 1..=u32::MAX / 2,
        },
    );
    assert_eq!(file.lines.len(), MAX_BLAME_LINES as usize);
    assert_eq!(file.first_line, 1);
    assert_eq!(file.last_line(), MAX_BLAME_LINES);
    let late = blame(
        &workspace,
        &BlameRequest {
            path: "big.rs".into(),
            rev: None,
            range: 20_000..=u32::MAX / 2,
        },
    );
    assert_eq!(late.first_line, 20_000);
    assert_eq!(late.last_line(), 20_500, "the rest of a shorter file");
}

#[test]
fn a_single_commit_target_blames_that_commits_version() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "lib.rs", "one\ntwo\nthree\n");
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let first = workspace_head(repo);
    write(repo, "lib.rs", "one\ntwo\nthree\nfour\nfive\n");
    commit(
        repo,
        "More",
        "Tester",
        "tester@example.com",
        "2024-01-02T10:00:00Z",
    );
    let workspace =
        ReviewWorkspace::open(repo, None, DiffTarget::SingleCommit { rev: first.clone() }).unwrap();
    let file = blame(&workspace, &BlameRequest::around("lib.rs", 1));
    assert_eq!(file.rev, first, "the target's commit, not HEAD");
    assert_eq!(file.lines.len(), 3);
    assert_eq!(file.at(1).unwrap().author(), "Ada");
}

fn workspace_head(repo: &Path) -> String {
    ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree)
        .unwrap()
        .context
        .head_oid
        .unwrap()
}

#[test]
fn a_root_commit_has_no_parent_to_peel_back_to() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "lib.rs", "only\n");
    commit(
        repo,
        "The first commit",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let workspace = open(repo);
    let file = blame(&workspace, &BlameRequest::around("lib.rs", 1));
    let commit = file.at(1).unwrap().commit.as_ref().unwrap();
    assert_eq!(commit.subject, "The first commit");
    assert_eq!(commit.parent, None);
    assert_eq!(file.parent_target(1), None);
}

#[test]
fn a_file_that_is_not_committed_yet_is_all_the_readers_own() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "lib.rs", "committed\n");
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    write(repo, "fresh.rs", "one\ntwo\n");
    let workspace = open(repo);
    let file = blame(&workspace, &BlameRequest::around("fresh.rs", 1));
    assert!(file.working_tree);
    assert_eq!(file.lines.len(), 2);
    assert!(file.lines.iter().all(|line| line.uncommitted));
    assert_eq!(file.cursor_summary(1), None);
    assert_eq!(file.parent_target(1), None);
}

#[test]
fn a_file_over_the_load_limit_is_refused_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init(repo);
    write(repo, "big.rs", "x\n".repeat(MAX_FILE_BYTES / 2 + 1));
    commit(
        repo,
        "Start",
        "Ada",
        "ada@example.com",
        "2024-01-01T10:00:00Z",
    );
    let workspace = open(repo);
    let error = blame_file(
        &workspace.git,
        &workspace.context,
        &workspace.target,
        &BlameRequest::around("big.rs", 1),
        now(),
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("larger than") && message.contains("MiB"),
        "{message}"
    );
}

#[test]
fn a_range_is_clamped_to_the_file_and_says_it_is_partial() {
    let dir = two_authors();
    let repo = open(dir.path());
    let file = blame(
        &repo,
        &BlameRequest {
            path: "src/lib.rs".into(),
            rev: None,
            range: 2..=2,
        },
    );
    assert_eq!(file.first_line, 2);
    assert_eq!(file.last_line(), 2);
    assert!(file.partial);
    let wide = blame(&repo, &BlameRequest::around("src/lib.rs", 1));
    assert!(!wide.partial);
    assert_eq!(wide.lines.len(), 4);
}

#[test]
fn a_background_run_answers_with_the_sequence_number_it_was_given() {
    let dir = two_authors();
    let repo = open(dir.path());
    let run = BlameRun::start(None);
    run.request(BlameJob {
        seq: 7,
        git: repo.git.clone(),
        context: repo.context.clone(),
        target: repo.target.clone(),
        request: BlameRequest::around("src/lib.rs", 1),
        now: now(),
    });
    let answer = run.wait();
    assert_eq!(answer.seq, 7);
    let file = answer.result.unwrap();
    assert_eq!(file.at(1).unwrap().author(), "Ada");
}
