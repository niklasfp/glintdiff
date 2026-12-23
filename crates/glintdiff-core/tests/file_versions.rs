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
