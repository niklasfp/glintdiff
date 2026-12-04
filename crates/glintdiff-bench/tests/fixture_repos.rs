//! Builds the generated repositories and checks, through `glintdiff-core`, that each one
//! contains the inputs the benchmarks rely on.
//!
//! These are correctness tests for the fixtures, not benchmarks: nothing here is timed. Only the
//! `small` repository is built in a normal `cargo test`. The larger repositories take seconds
//! to minutes to build and diff in a debug build, and the file-watch check waits on the
//! operating system's change notifications, so those are `#[ignore]`d; run them with
//! `cargo test -p glintdiff-bench -- --ignored`.
#![forbid(unsafe_code)]

use glintdiff_bench::fixtures::{
    BASE_BRANCH, CHANGE_BRANCH, MANY_FILES_ADDED, MANY_FILES_DELETED, MANY_FILES_MODIFIED,
    MANY_FILES_RENAMED, MANY_FILES_TOTAL, RepoKind, ensure_repo,
};
use glintdiff_bench::scenario::{ScenarioArgs, core_startup, core_watch, first_visible_entry};
use glintdiff_core::classify::TriageBucket;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::{DiffTarget, FileChangeKind};
use glintdiff_core::{MAX_FILE_BYTES, ReviewWorkspace, ReviewedFileEntry};

fn open(kind: RepoKind, root: &std::path::Path, target: DiffTarget) -> ReviewWorkspace {
    let repo = ensure_repo(kind, root).expect("build fixture");
    ReviewWorkspace::open(&repo.path, Some(BASE_BRANCH), target).expect("open fixture")
}

fn entry<'a>(entries: &'a [ReviewedFileEntry], path: &str) -> &'a ReviewedFileEntry {
    entries
        .iter()
        .find(|e| e.stat.path == path)
        .unwrap_or_else(|| panic!("{path} is not a changed file"))
}

#[test]
fn small_fixture_has_committed_and_uncommitted_changes() {
    let root = tempfile::tempdir().unwrap();
    let ws = open(
        RepoKind::Small,
        root.path(),
        DiffTarget::BranchAndWorkingTree,
    );
    assert_eq!(ws.context.branch_name, CHANGE_BRANCH);
    assert_eq!(ws.context.base_ref, BASE_BRANCH);

    let (entries, summary) = ws.load_file_entries().unwrap();
    // Three modified and one added on the branch, one modified and one untracked on top.
    assert_eq!(entries.len(), 6);
    assert!(summary.total_additions > 0 && summary.total_deletions > 0);
    assert!(entry(&entries, "src/untracked.rs").stat.is_untracked);
    assert_eq!(
        entry(&entries, "src/added.rs").stat.kind,
        FileChangeKind::Added
    );

    let committed = open(RepoKind::Small, root.path(), DiffTarget::CommittedOnly);
    assert_eq!(committed.load_file_entries().unwrap().0.len(), 4);
}

#[test]
fn building_a_fixture_twice_reuses_it_and_gives_the_same_commits() {
    let first_root = tempfile::tempdir().unwrap();
    let second_root = tempfile::tempdir().unwrap();
    let first = open(
        RepoKind::Small,
        first_root.path(),
        DiffTarget::CommittedOnly,
    );
    let second = open(
        RepoKind::Small,
        second_root.path(),
        DiffTarget::CommittedOnly,
    );
    // Same content, identity and dates on any machine: the commit ids match.
    assert!(first.context.head_oid.is_some());
    assert_eq!(first.context.head_oid, second.context.head_oid);
    assert_eq!(first.context.merge_base_oid, second.context.merge_base_oid);

    // A second `ensure_repo` on the same root leaves the repository alone.
    let marker = first_root.path().join("small/.git/bench-marker");
    std::fs::write(&marker, b"kept").unwrap();
    ensure_repo(RepoKind::Small, first_root.path()).unwrap();
    assert!(marker.exists(), "the fixture was rebuilt instead of reused");
}

#[test]
#[ignore = "builds and diffs megabyte-sized files in a debug build; run with --ignored"]
fn pathological_fixture_covers_long_lines_lockfiles_generated_and_binary_files() {
    let root = tempfile::tempdir().unwrap();
    let ws = open(
        RepoKind::Pathological,
        root.path(),
        DiffTarget::CommittedOnly,
    );
    let (entries, _) = ws.load_file_entries().unwrap();

    // Binary files: changed, added and deleted.
    for path in ["assets/logo.png", "assets/new.bin", "assets/removed.bin"] {
        assert!(
            entry(&entries, path).stat.is_binary,
            "{path} should be binary"
        );
    }
    assert_eq!(
        entry(&entries, "assets/new.bin").stat.kind,
        FileChangeKind::Added
    );
    assert_eq!(
        entry(&entries, "assets/removed.bin").stat.kind,
        FileChangeKind::Deleted
    );
    let binary = ws
        .load_focused_file(
            &entry(&entries, "assets/logo.png").stat,
            &DiffOptions::default(),
            false,
        )
        .unwrap();
    assert!(binary.diff.is_binary && binary.diff.hunks.is_empty());
    // A binary file over the load cap is never read, so it is reported as truncated instead.
    let big_binary = &entry(&entries, "assets/data.bin").stat;
    assert!(big_binary.truncated && big_binary.new_size as usize > MAX_FILE_BYTES);

    // Very long lines: one file that is a single line, one with lines of tens of kilobytes.
    let one_line = ws
        .load_focused_file(
            &entry(&entries, "dist/app.min.js").stat,
            &DiffOptions::default(),
            false,
        )
        .unwrap();
    assert_eq!(one_line.diff.total_new_lines, 1);
    assert!(one_line.blobs.new_text.len() > 1024 * 1024);
    assert_eq!((one_line.diff.additions, one_line.diff.deletions), (1, 1));
    let vendor = ws
        .load_focused_file(
            &entry(&entries, "dist/vendor.min.js").stat,
            &DiffOptions::default(),
            false,
        )
        .unwrap();
    let longest = vendor.blobs.new_text.lines().map(str::len).max().unwrap();
    assert!(longest >= 25_000, "longest line is {longest} bytes");
    assert!(vendor.diff.additions > 0);

    // Lockfiles and the generated file change, and triage puts them out of the way.
    for path in ["Cargo.lock", "package-lock.json", "gen/schema.generated.rs"] {
        let e = entry(&entries, path);
        assert!(
            e.stat.additions > 100,
            "{path}: {} additions",
            e.stat.additions
        );
        assert_ne!(
            e.base_bucket,
            TriageBucket::Source,
            "{path} is noise, not source"
        );
    }
    assert_eq!(
        entry(&entries, "src/main.rs").base_bucket,
        TriageBucket::Source
    );
    // `Cargo.lock` sorts first by path, but the frontends open the first file of the first
    // triage group that is not collapsed, and so does the startup breakdown. Here that is the
    // binary over the load cap: it is never read, so it is not recognised as binary and stays
    // in the source group.
    assert_eq!(entries[0].stat.path, "Cargo.lock");
    let first = first_visible_entry(&entries).unwrap();
    assert_eq!(first.stat.path, "assets/data.bin");
    assert_eq!(first.effective_bucket, TriageBucket::Source);
}

fn scenario_args(repo: &std::path::Path, scenario: &str) -> ScenarioArgs {
    ScenarioArgs {
        repo: repo.to_path_buf(),
        base: Some(BASE_BRANCH.to_string()),
        target: DiffTarget::BranchAndWorkingTree,
        label: "small".to_string(),
        scenario: scenario.to_string(),
        watch_touch: true,
    }
}

#[test]
fn core_startup_runs_against_a_fixture() {
    let root = tempfile::tempdir().unwrap();
    let repo = ensure_repo(RepoKind::Small, root.path()).unwrap();

    let startup = core_startup(&scenario_args(&repo.path, "startup")).unwrap();
    let phases: Vec<&str> = startup.phases.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        phases,
        [
            "config_load",
            "theme_load",
            "repo_open",
            "store_open",
            "gitattributes",
            "resolve_context",
            "ensure_session",
            "list_changes",
            "first_diff",
            "first_syntax"
        ]
    );
    assert_eq!(startup.counters["changed_files"], 6);
    // The review database went into the scratch repository, nowhere else.
    assert!(repo.path.join(".git/glintdiff.db").exists());
}

#[test]
#[ignore = "waits on the operating system's file change notifications; run with --ignored"]
fn core_watch_reports_a_new_file_and_cleans_up() {
    let root = tempfile::tempdir().unwrap();
    let repo = ensure_repo(RepoKind::Small, root.path()).unwrap();
    // A scratch file an interrupted run left behind is removed, not counted as a change.
    let stale = repo.path.join("glintdiff-bench-touch-999999.txt");
    std::fs::write(&stale, b"left behind").unwrap();

    let watch = core_watch(&scenario_args(&repo.path, "watch")).unwrap();
    assert_eq!(watch.counters["dirty_while_idle"], 0);
    assert!(
        watch.phases.iter().any(|p| p.name == "change_to_dirty"),
        "the scratch file was not reported: {:?}",
        watch.notes
    );
    let leftovers: Vec<_> = std::fs::read_dir(&repo.path)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("glintdiff-bench-touch")
        })
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
#[ignore = "builds and diffs a 1.5 MiB file in a debug build; run with --ignored"]
fn huge_file_fixture_has_tens_of_thousands_of_changed_lines_and_a_file_over_the_cap() {
    let root = tempfile::tempdir().unwrap();
    let ws = open(RepoKind::HugeFile, root.path(), DiffTarget::CommittedOnly);
    let (entries, _) = ws.load_file_entries().unwrap();

    let huge = entry(&entries, "src/huge.rs");
    assert!(huge.stat.additions + huge.stat.deletions >= 20_000);
    assert!((huge.stat.new_size as usize) < MAX_FILE_BYTES);
    let view = ws
        .load_focused_file(&huge.stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(!view.diff.truncated);
    assert!(view.diff.hunks.len() > 100);

    let oversize = entry(&entries, "src/oversize.rs");
    assert!(oversize.stat.new_size as usize > MAX_FILE_BYTES);
    let capped = ws
        .load_focused_file(&oversize.stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(capped.diff.truncated && capped.diff.hunks.is_empty());
    let forced = ws
        .load_focused_file(&oversize.stat, &DiffOptions::default(), true)
        .unwrap();
    assert!(!forced.diff.truncated && !forced.diff.hunks.is_empty());

    let sparse = entry(&entries, "src/sparse.rs");
    assert!(
        (1..=40).contains(&sparse.stat.additions),
        "{}",
        sparse.stat.additions
    );
}

#[test]
#[ignore = "builds a 5,000-file repository and lists 3,000 changes in a debug build; run with --ignored"]
fn many_files_fixture_changes_thousands_of_files() {
    let root = tempfile::tempdir().unwrap();
    let ws = open(RepoKind::ManyFiles, root.path(), DiffTarget::CommittedOnly);
    let (entries, _) = ws.load_file_entries().unwrap();
    let count =
        |pred: fn(&FileChangeKind) -> bool| entries.iter().filter(|e| pred(&e.stat.kind)).count();
    let modified = count(|k| matches!(k, FileChangeKind::Modified));
    let added = count(|k| matches!(k, FileChangeKind::Added));
    let deleted = count(|k| matches!(k, FileChangeKind::Deleted));
    let renamed = count(|k| matches!(k, FileChangeKind::Renamed { .. }));
    assert_eq!(modified, MANY_FILES_MODIFIED);
    // The generated files resemble each other, so rename detection also pairs some deleted
    // files with added ones. Every such pair moves one deletion and one addition to a rename.
    assert!(renamed >= MANY_FILES_RENAMED, "{renamed} renames");
    assert_eq!(added + renamed, MANY_FILES_ADDED + MANY_FILES_RENAMED);
    assert_eq!(deleted + renamed, MANY_FILES_DELETED + MANY_FILES_RENAMED);
    assert_eq!(entries.len(), modified + added + deleted + renamed);
    assert!(entries.len() >= 2900, "{} changed files", entries.len());

    // The working-tree edits on top of the branch add modified and untracked files.
    let with_tree = open(
        RepoKind::ManyFiles,
        root.path(),
        DiffTarget::BranchAndWorkingTree,
    );
    let (tree_entries, _) = with_tree.load_file_entries().unwrap();
    // With this many deletions and additions the working-tree listing is past the bound of
    // its similarity pass, so the renames show as a deletion plus an addition there.
    assert!(tree_entries.len() >= entries.len() + 2 + 3);
    for idx in 0..3 {
        assert!(
            entry(&tree_entries, &format!("scratch/untracked_{idx}.rs"))
                .stat
                .is_untracked
        );
    }
    assert_eq!(
        with_tree.list_repo_files().unwrap().len(),
        MANY_FILES_TOTAL - MANY_FILES_DELETED + MANY_FILES_ADDED + 3
    );
}
