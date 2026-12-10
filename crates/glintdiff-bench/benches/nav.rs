//! Code navigation in isolation: the directory tree behind the file navigator, and
//! go-to-definition against the lazy repository symbol index (cold and warm).
//!
//! The index benchmarks open the generated `many-files` repository, which is built on first
//! use under the fixtures directory and reused afterwards.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench nav
//! ```
#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::hint::black_box;
use std::time::Duration;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{BASE_BRANCH, RepoKind, default_root, ensure_repo};
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::ast::extract_symbols;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::{
    DiffTarget, FileChangeStat, build_directory_tree, flatten_directory_tree,
};
use glintdiff_core::store::DiffSide;

/// Paths laid out like a large repository: `width` top-level areas, three levels deep.
fn tree_paths(count: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            format!(
                "area{}/pkg{}/src/mod{}/file{i}.rs",
                i % 40,
                (i / 40) % 60,
                (i / 2400) % 12
            )
        })
        .collect()
}

fn directory_tree(c: &mut Criterion) {
    let mut group = c.benchmark_group("nav/directory_tree");
    group
        .sample_size(20)
        .measurement_time(Duration::from_secs(5));
    for count in [5_000usize, 100_000] {
        let owned = tree_paths(count);
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();
        let changed: HashSet<&str> = paths.iter().step_by(3).copied().collect();
        let none_collapsed = HashSet::new();
        group.throughput(Throughput::Elements(count as u64));
        group.bench_with_input(BenchmarkId::new("build", count), &paths, |b, paths| {
            b.iter(|| build_directory_tree(black_box(paths)));
        });
        group.bench_with_input(
            BenchmarkId::new("flatten_expanded", count),
            &paths,
            |b, paths| {
                b.iter(|| {
                    flatten_directory_tree(black_box(paths), &none_collapsed, &changed, true)
                });
            },
        );
    }
    group.finish();
}

fn definitions(c: &mut Criterion) {
    let repo = ensure_repo(RepoKind::ManyFiles, &default_root()).expect("many-files fixture");
    let ws = ReviewWorkspace::open(
        &repo.path,
        Some(BASE_BRANCH),
        DiffTarget::BranchAndWorkingTree,
    )
    .expect("open many-files fixture");
    let (entries, _) = ws.load_file_entries().expect("list changes");
    let stats: Vec<FileChangeStat> = entries.iter().map(|e| e.stat.clone()).collect();
    let focused_stat = stats
        .iter()
        .find(|s| s.path.ends_with(".rs") && !s.is_binary && s.new_size > 0)
        .expect("a changed Rust file");
    let focused = ws
        .load_focused_file(focused_stat, &DiffOptions::default(), false)
        .expect("load focused file");

    // A name defined in the focused file, so the query always has an answer; names repeat
    // across the generated files, which makes the index rank many candidates.
    let name = extract_symbols(&focused.stat.path, &focused.blobs.new_text)
        .into_iter()
        .map(|s| s.name)
        .next()
        .expect("a symbol in the focused file");

    let mut group = c.benchmark_group("nav/definitions_by_name");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(10));
    group.bench_function("cold_index", |b| {
        b.iter_batched(
            || ws.symbol_cache.clear(),
            |()| {
                ws.resolve_definitions_by_name(
                    glintdiff_core::nav::NavSource::Focused(&focused),
                    &stats,
                    black_box(&name),
                    DiffSide::New,
                )
                .expect("resolve")
            },
            BatchSize::PerIteration,
        );
    });
    // Leave the index filled by one query, then measure repeats.
    let warm = ws
        .resolve_definitions_by_name(
            glintdiff_core::nav::NavSource::Focused(&focused),
            &stats,
            &name,
            DiffSide::New,
        )
        .expect("resolve");
    assert!(!warm.is_empty(), "the benchmark query found no definition");
    group.bench_function("warm_index", |b| {
        b.iter(|| {
            ws.resolve_definitions_by_name(
                glintdiff_core::nav::NavSource::Focused(&focused),
                &stats,
                black_box(&name),
                DiffSide::New,
            )
            .expect("resolve")
        });
    });
    group.finish();
}

fn repo_file_listing(c: &mut Criterion) {
    let repo = ensure_repo(RepoKind::ManyFiles, &default_root()).expect("many-files fixture");
    let ws = ReviewWorkspace::open(
        &repo.path,
        Some(BASE_BRANCH),
        DiffTarget::BranchAndWorkingTree,
    )
    .expect("open many-files fixture");
    // The listing is bounded per Core Invariant #3: Repo View never holds more paths than a
    // frontend can draw.
    let listing = ws.list_repo_files_bounded().expect("list repository files");
    assert!(!listing.paths.is_empty());
    let mut group = c.benchmark_group("nav/repo_file_listing");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(5));
    group.bench_function("bounded_listing", |b| {
        b.iter(|| ws.list_repo_files_bounded().expect("list repository files"));
    });
    group.finish();
}

criterion_group!(benches, directory_tree, definitions, repo_file_listing);
criterion_main!(benches);
