//! Repository access and the `ReviewWorkspace` facade against the generated repositories:
//! discovery, base resolution, listing changes (the rows alone, with stats computed, and with
//! stats read back from the review database), listing the whole tree, and loading the focused file (blobs, diff, changed symbols) for each kind of input.
//!
//! The repositories are built on first use under the fixtures directory and reused afterwards.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench workspace
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::path::Path;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{BASE_BRANCH, RepoKind, default_root, ensure_repo};
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::{DiffTarget, GitRepository};

fn open(path: &Path, target: DiffTarget) -> ReviewWorkspace {
    ReviewWorkspace::open(path, Some(BASE_BRANCH), target).expect("open fixture repository")
}

fn opening(c: &mut Criterion) {
    let root = default_root();
    let mut group = c.benchmark_group("workspace/open");
    group
        .sample_size(30)
        .measurement_time(Duration::from_secs(5));
    for kind in [RepoKind::Small, RepoKind::ManyFiles] {
        let repo = ensure_repo(kind, &root).expect("fixture");
        group.bench_function(BenchmarkId::new("git_discover", kind.name()), |b| {
            b.iter(|| GitRepository::discover(black_box(&repo.path)).expect("discover"));
        });
        let git = GitRepository::discover(&repo.path).expect("discover");
        group.bench_function(BenchmarkId::new("resolve_context", kind.name()), |b| {
            b.iter(|| {
                git.resolve_context(Some(BASE_BRANCH), None, None)
                    .expect("context")
            });
        });
        group.bench_function(
            BenchmarkId::new("review_workspace_open", kind.name()),
            |b| {
                b.iter(|| open(black_box(&repo.path), DiffTarget::BranchAndWorkingTree));
            },
        );
    }
    group.finish();
}

fn listing(c: &mut Criterion) {
    let root = default_root();
    let mut group = c.benchmark_group("workspace/list");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(10));
    // Not `huge-file`: listing it is dominated by the stats of its 1.5 MiB files, which the
    // `diff` target measures directly.
    for kind in [RepoKind::Small, RepoKind::ManyFiles, RepoKind::Pathological] {
        let repo = ensure_repo(kind, &root).expect("fixture");
        for (mode, target) in [
            ("branch_and_working_tree", DiffTarget::BranchAndWorkingTree),
            ("committed_only", DiffTarget::CommittedOnly),
        ] {
            let ws = open(&repo.path, target);
            // The rows alone, no stats: what a list shown before its stats waits for.
            group.bench_function(BenchmarkId::new(format!("rows/{mode}"), kind.name()), |b| {
                b.iter(|| {
                    ws.git
                        .list_change_rows(&ws.context, &ws.target, None)
                        .expect("list rows")
                });
            });
            // Rows and the stats of every file, computed: the first listing of a change set.
            group.bench_function(
                BenchmarkId::new(format!("computed/{mode}"), kind.name()),
                |b| {
                    b.iter(|| {
                        ws.git
                            .list_changes(&ws.context, &ws.target, None)
                            .expect("list changes")
                    });
                },
            );
            // What the frontends call. The first iteration stores the stats in the review
            // database, so this measures every listing after the first.
            group.bench_function(
                BenchmarkId::new(format!("changes/{mode}"), kind.name()),
                |b| b.iter(|| ws.load_file_entries().expect("list changes")),
            );
        }
        let ws = open(&repo.path, DiffTarget::BranchAndWorkingTree);
        group.bench_function(BenchmarkId::new("repo_files", kind.name()), |b| {
            b.iter(|| ws.list_repo_files().expect("list files"));
        });
    }
    group.finish();
}

fn focused_file(c: &mut Criterion) {
    let root = default_root();
    // The 1.5 MiB files of `huge-file` are left out: loading them is the display diff the
    // `diff` target already measures.
    let cases: [(RepoKind, &[&str]); 4] = [
        (RepoKind::Small, &["src/module_0.rs"]),
        (RepoKind::ManyFiles, &["crates/pkg00/src/mod0/file0.rs"]),
        // `oversize.rs` is over the load cap, so it is not read: what the cap saves. (Loading
        // it anyway is timed by the end-to-end scenarios.)
        (RepoKind::HugeFile, &["src/medium.rs", "src/oversize.rs"]),
        (
            RepoKind::Pathological,
            &[
                "dist/app.min.js",
                "dist/vendor.min.js",
                "src/long_strings.rs",
                "gen/schema.generated.rs",
                "Cargo.lock",
                "package-lock.json",
                "assets/logo.png",
                "assets/data.bin",
            ],
        ),
    ];
    let mut group = c.benchmark_group("workspace/load_focused_file");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(8));
    for (kind, paths) in cases {
        let repo = ensure_repo(kind, &root).expect("fixture");
        let ws = open(&repo.path, DiffTarget::CommittedOnly);
        let (entries, _) = ws.load_file_entries().expect("list changes");
        for path in paths {
            let stat = entries
                .iter()
                .map(|e| &e.stat)
                .find(|s| s.path == *path)
                .unwrap_or_else(|| panic!("{path} is not a changed file in {}", kind.name()));
            let id = format!("{}:{path}", kind.name());
            group.bench_function(BenchmarkId::from_parameter(id), |b| {
                b.iter(|| {
                    ws.load_focused_file(black_box(stat), &DiffOptions::default(), false)
                        .expect("load focused file")
                });
            });
        }
    }
    group.finish();

    let mut group = c.benchmark_group("workspace/load_source_file");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(8));
    for (kind, path) in [
        (RepoKind::Small, "src/module_7.rs"),
        (RepoKind::HugeFile, "src/medium.rs"),
        (RepoKind::HugeFile, "src/huge.rs"),
    ] {
        let repo = ensure_repo(kind, &root).expect("fixture");
        let ws = open(&repo.path, DiffTarget::BranchAndWorkingTree);
        group.bench_function(
            BenchmarkId::from_parameter(format!("{}:{path}", kind.name())),
            |b| {
                b.iter(|| {
                    ws.load_source_file(black_box(path), false)
                        .expect("load source")
                })
            },
        );
    }
    group.finish();
}

criterion_group!(benches, opening, listing, focused_file);
criterion_main!(benches);
