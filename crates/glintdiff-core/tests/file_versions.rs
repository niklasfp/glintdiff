//! One file as different commits have it (`glintdiff_core::file_versions`): the lines a commit
//! changed in it, also when the commit renamed it, and the line of one version that a line of
//! another one is.

use std::path::Path;
use std::process::Command;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::file_versions::{FileVersion, LineIn};
use glintdiff_core::git::DiffTarget;
use glintdiff_core::shown_file::ShownFile;
use glintdiff_core::workspace_view::{SourceDiffGutter, SourceGutterChange};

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

fn commit(dir: &Path, message: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

const FIRST: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";

/// `old.txt`, then two lines on top of it, then the same file renamed with one line changed,
/// and last a line on top that only the working tree has. Gives the three commits.
fn repo(dir: &Path) -> [String; 3] {
    git(dir, &["init", "-b", "main"]);
    std::fs::write(dir.join("old.txt"), FIRST).unwrap();
    std::fs::write(dir.join("other.txt"), "other\n").unwrap();
    let first = commit(dir, "first");
    std::fs::write(dir.join("old.txt"), format!("top\nsecond\n{FIRST}")).unwrap();
    let second = commit(dir, "two lines on top");
    git(dir, &["mv", "old.txt", "new.txt"]);
    let renamed = format!("top\nsecond\n{FIRST}").replace("four", "FOUR");
    std::fs::write(dir.join("new.txt"), &renamed).unwrap();
    let third = commit(dir, "renamed");
    std::fs::write(dir.join("new.txt"), format!("not committed\n{renamed}")).unwrap();
    [first, second, third]
}

fn marked(gutter: &SourceDiffGutter) -> Vec<(u32, SourceGutterChange)> {
    (1..)
        .zip(&gutter.lines)
        .filter(|(_, line)| line.is_marked())
        .map(|(number, line)| (number, line.change))
        .collect()
}

#[test]
fn a_version_marks_what_its_commit_changed_also_across_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    let [first, second, third] = repo(dir.path());
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();

    let (source, gutter) = ws.load_file_version("new.txt", &third, false).unwrap();
    assert!(source.blob.text.contains("FOUR"));
    assert!(!source.blob.text.contains("not committed"));
    // The rename is followed: one line is changed, not the whole file added.
    assert_eq!(marked(&gutter), [(6, SourceGutterChange::Modified)]);

    let (_, gutter) = ws.load_file_version("old.txt", &second, false).unwrap();
    assert_eq!(
        marked(&gutter),
        [
            (1, SourceGutterChange::Added),
            (2, SourceGutterChange::Added)
        ]
    );

    // The first commit has nothing before it: all of the file is what it added.
    let (_, gutter) = ws.load_file_version("old.txt", &first, false).unwrap();
    assert_eq!(marked(&gutter).len(), 8);

    // A commit that left the file alone marks nothing.
    let (source, gutter) = ws.load_file_version("other.txt", &third, false).unwrap();
    assert_eq!(source.blob.text, "other\n");
    assert_eq!(marked(&gutter), []);

    assert!(ws.load_file_version("new.txt", &first, false).is_err());
}

#[test]
fn a_line_is_found_in_another_version_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let [first, _, third] = repo(dir.path());
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let target = DiffTarget::BranchAndWorkingTree;
    let now = FileVersion {
        path: "new.txt".to_string(),
        rev: None,
        target: target.clone(),
    };
    let at = |path: &str, rev: &str| FileVersion {
        path: path.to_string(),
        rev: Some(rev.to_string()),
        target: target.clone(),
    };
    let shown = |path: &str, rev: &str| {
        let source = ws.load_source_file_at_rev(path, rev, false).unwrap();
        ShownFile::of_source(&source).expect("text")
    };

    // `five` is line 5, 7 and, with the line only the working tree has, 8.
    let old = shown("old.txt", &first);
    assert_eq!(
        ws.line_in_version(
            &LineIn::Shown(old.clone()),
            5,
            &at("new.txt", &third),
            false
        )
        .unwrap(),
        7
    );
    assert_eq!(
        ws.line_in_version(&LineIn::Shown(old.clone()), 5, &now, false)
            .unwrap(),
        8
    );
    let renamed = shown("new.txt", &third);
    assert_eq!(
        ws.line_in_version(
            &LineIn::Shown(renamed.clone()),
            7,
            &at("old.txt", &first),
            false
        )
        .unwrap(),
        5
    );
    assert!(
        ws.line_in_version(
            &LineIn::Shown(renamed.clone()),
            7,
            &at("new.txt", &first),
            false
        )
        .is_err()
    );
    // A version that is not on screen any more is read again.
    let old = LineIn::Version(at("old.txt", &first));
    assert_eq!(ws.line_in_version(&old, 5, &now, false).unwrap(), 8);
}

/// Over the load limit only a file the reader asked to see whole is read for its lines.
#[test]
fn a_file_over_the_load_limit_is_not_read_to_find_a_line() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    let line = "0123456789012345678901234567890123456789\n";
    let large = line.repeat(glintdiff_core::MAX_FILE_BYTES / line.len() + 2);
    std::fs::write(dir.path().join("large.txt"), &large).unwrap();
    let first = commit(dir.path(), "large");
    std::fs::write(dir.path().join("large.txt"), format!("top\n{large}")).unwrap();
    let target = DiffTarget::BranchAndWorkingTree;
    let ws = ReviewWorkspace::open(dir.path(), None, target.clone()).unwrap();
    let version = |rev: Option<&str>| FileVersion {
        path: "large.txt".to_string(),
        rev: rev.map(str::to_string),
        target: target.clone(),
    };
    let (old, now) = (LineIn::Version(version(Some(&first))), version(None));
    assert!(ws.line_in_version(&old, 5, &now, false).is_err());
    assert_eq!(ws.line_in_version(&old, 5, &now, true).unwrap(), 6);
}

/// The lines of the diff of `view` that were removed and added.
fn changed_lines(view: &glintdiff_core::FocusedFileView) -> Vec<String> {
    use glintdiff_core::diff::DiffLineKind;
    let lines = view.diff.hunks.iter().flat_map(|hunk| &hunk.lines);
    lines
        .filter_map(|line| match line.kind {
            DiffLineKind::Added => Some(format!("+{}", line.content.trim_end())),
            DiffLineKind::Deleted => Some(format!("-{}", line.content.trim_end())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_commit_shows_what_it_changed_in_a_file_and_nothing_of_the_review() {
    let dir = tempfile::tempdir().unwrap();
    let [first, second, third] = repo(dir.path());
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let options = glintdiff_core::diff::DiffOptions::default();
    // The review has a mark and a comment on the same file.
    let (entries, _) = ws.load_file_entries().unwrap();
    let entry = entries.iter().find(|entry| entry.stat.path == "new.txt");
    let of_review = ws
        .load_focused_file(&entry.expect("changed").stat, &options, false)
        .unwrap();
    ws.mark_shown_file(
        &of_review.change(),
        glintdiff_core::store::ReviewStatus::Reviewed,
    )
    .unwrap();
    let load = |rev: &str, path: &str| ws.load_commit_file(rev, path, None, &options, false);

    // The rename is followed, and what only the working tree has is not there.
    let view = load(&third, "new.txt").unwrap();
    assert_eq!(view.stat.old_path.as_deref(), Some("old.txt"));
    assert_eq!(changed_lines(&view), ["-four", "+FOUR"]);
    assert_eq!((view.stat.additions, view.stat.deletions), (1, 1));
    assert_eq!(
        view.file_status,
        glintdiff_core::store::DerivedStatus::Unreviewed
    );
    assert_eq!(view.hunk_progress.reviewed_hunks, 0);
    assert_eq!(view.hunk_statuses.len(), view.diff.hunks.len());

    let view = load(&second, "old.txt").unwrap();
    assert_eq!(changed_lines(&view), ["+top", "+second"]);
    // The first commit has nothing before it.
    assert_eq!(changed_lines(&load(&first, "old.txt").unwrap()).len(), 8);

    // The row of the commit's list gives the same diff.
    let links = glintdiff_core::references::LinkResolver::default();
    let detail = ws.commit_detail(&third, &links).unwrap();
    let row = detail.files.iter().find(|row| row.path == "new.txt");
    let view = ws
        .load_commit_file(&third, "new.txt", row, &options, false)
        .unwrap();
    assert_eq!(changed_lines(&view), ["-four", "+FOUR"]);

    // A file the commit left alone has no diff to show.
    let refused = load(&third, "other.txt").unwrap_err().to_string();
    assert!(refused.contains("does not change `other.txt`"), "{refused}");
}
