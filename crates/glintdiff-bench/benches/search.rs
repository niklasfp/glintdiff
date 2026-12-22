//! Repository search in isolation: the bounded parallel scanner that powers `g/` and `gr`,
//! in-file find over a loaded text, and the per-listing classification the Repo View tree's
//! filters read.
//!
//! The scanner benchmarks open the generated `many-files` repository, which is built on first
//! use under the fixtures directory and reused afterwards.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench search
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{BASE_BRANCH, RepoKind, default_root, ensure_repo};
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::ast::AstLanguage;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::search::{
    InFileFind, ScanRequest, SearchQuery, SearchRequest, find_in_text, scan_snapshot,
};
use glintdiff_core::store::DiffSide;
use glintdiff_core::workspace_view::RepoFileInfo;

fn scan(ws: &ReviewWorkspace, request: &SearchRequest) -> usize {
    let matcher = request.compile().expect("compile");
    let stop = AtomicBool::new(false);
    let mut found = 0usize;
    let summary = scan_snapshot(
        ScanRequest {
            repo: &ws.git,
            context: &ws.context,
            target: &ws.target,
            side: DiffSide::New,
            request,
            matcher: matcher.as_ref(),
            limits: request.limits(),
            skip_path: None,
        },
        &stop,
        |_| {},
        |matches, _| found += matches.len(),
    )
    .expect("scan the fixture");
    black_box(summary);
    found
}

fn repository_search(c: &mut Criterion) {
    let repo = ensure_repo(RepoKind::ManyFiles, &default_root()).expect("many-files fixture");
    let ws = ReviewWorkspace::open(
        &repo.path,
        Some(BASE_BRANCH),
        DiffTarget::BranchAndWorkingTree,
    )
    .expect("open many-files fixture");
    let listing = ws.list_repo_files_bounded().expect("list repository files");
    let files = listing.paths.len() as u64;

    // A name the generated Rust modules all carry.
    let literal = SearchRequest::Text(SearchQuery::new("HashMap"));
    let mut regex_query = SearchQuery::new(r"fn\s+\w+");
    regex_query.options.regex = true;
    let regex = SearchRequest::Text(regex_query);
    let references = SearchRequest::References {
        name: "HashMap".to_string(),
        language: Some(AstLanguage::Rust),
    };

    let mut group = c.benchmark_group("search/repository");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(10));
    group.throughput(Throughput::Elements(files));
    let found = scan(&ws, &literal);
    assert!(found > 0, "the benchmark query found nothing");
    group.bench_function("literal_case_insensitive", |b| {
        b.iter(|| {
            assert!(scan(black_box(&ws), black_box(&literal)) > 0);
        });
    });
    group.bench_function("regex", |b| {
        b.iter(|| {
            assert!(scan(black_box(&ws), black_box(&regex)) > 0);
        });
    });
    group.bench_function("references_same_language", |b| {
        b.iter(|| {
            assert!(scan(black_box(&ws), black_box(&references)) > 0);
        });
    });
    group.finish();

    // The classification Repo View's tree filters read, once per listing.
    let attrs = ws.attrs.clone();
    let mut group = c.benchmark_group("search/repo_file_classification");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(5))
        .throughput(Throughput::Elements(files));
    group.bench_function("classify_listing", |b| {
        b.iter(|| {
            let info = RepoFileInfo::classify(black_box(listing.paths.clone()), &attrs);
            assert!(!info.is_empty());
        });
    });
    group.finish();
}

fn in_file_find(c: &mut Criterion) {
    let repo = ensure_repo(RepoKind::ManyFiles, &default_root()).expect("many-files fixture");
    let ws = ReviewWorkspace::open(
        &repo.path,
        Some(BASE_BRANCH),
        DiffTarget::BranchAndWorkingTree,
    )
    .expect("open many-files fixture");
    // The largest text the Source view reads whole, as in-file find sees it.
    let text = ws
        .list_repo_files_bounded()
        .expect("list repository files")
        .paths
        .iter()
        .filter_map(|path| ws.load_source_file(path, false).ok())
        .filter(|source| !source.blob.is_binary && !source.blob.truncated)
        .max_by_key(|source| source.blob.text.len())
        .map(|source| source.blob.text.clone())
        .expect("a readable file");
    let matcher = SearchQuery::new("HashMap").matcher().expect("matcher");

    let mut group = c.benchmark_group("search/in_file_find");
    group
        .sample_size(20)
        .measurement_time(Duration::from_secs(5))
        .throughput(Throughput::Bytes(text.len() as u64));
    group.bench_function("find_all_matches", |b| {
        b.iter(|| {
            let (matches, _) = find_in_text(black_box(&text), black_box(&matcher));
            assert!(!matches.is_empty());
        });
    });
    group.bench_function("query_changed", |b| {
        b.iter(|| InFileFind::new(black_box(&text), SearchQuery::new("HashMap")));
    });
    group.finish();
}

criterion_group!(benches, repository_search, in_file_find);
criterion_main!(benches);
