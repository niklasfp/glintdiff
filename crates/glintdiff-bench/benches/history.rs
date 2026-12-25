//! Repo View's history in isolation: a page of the commit log, the page after it, one file's
//! history and its next page, and the dossier on the generated `history` fixture (300 commits
//! touching one file).
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench history
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{RepoKind, default_root, ensure_repo};
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::history::{CommitLogQuery, CommitScope};

fn history(c: &mut Criterion) {
    let root = default_root();
    let repo = ensure_repo(RepoKind::History, &root).expect("the history fixture");
    let ws = ReviewWorkspace::open(&repo.path, None, DiffTarget::BranchAndWorkingTree)
        .expect("open the fixture");
    let links = ws
        .link_resolver(&Default::default(), None, None)
        .expect("the resolver");
    let query = CommitLogQuery::first(CommitScope::Head);

    // The page a "Load more" press asks for: it continues the walk from its saved frontier
    // instead of reading the history again.
    let next_log = ws
        .commit_log(&query, None, &links)
        .expect("the first page")
        .next
        .expect("a second page");
    let next_file = ws
        .file_history("src/history.rs", None, None, &links)
        .expect("the file's first page")
        .next
        .expect("a second page");
    let mut group = c.benchmark_group("history");
    group
        .sample_size(30)
        .measurement_time(Duration::from_secs(10))
        .bench_function("commit_log_page", |b| {
            b.iter(|| {
                ws.commit_log(black_box(&query), None, black_box(&links))
                    .expect("a page")
            })
        })
        .bench_function("commit_log_next_page", |b| {
            b.iter(|| {
                let query = CommitLogQuery {
                    cursor: Some(black_box(next_log.clone())),
                    ..query.clone()
                };
                ws.commit_log(black_box(&query), None, black_box(&links))
                    .expect("a page")
            })
        })
        .bench_function("file_history", |b| {
            b.iter(|| {
                ws.file_history("src/history.rs", None, None, black_box(&links))
                    .expect("the file's history")
            })
        })
        .bench_function("file_history_next_page", |b| {
            b.iter(|| {
                ws.file_history(
                    "src/history.rs",
                    Some(black_box(next_file.clone())),
                    None,
                    black_box(&links),
                )
                .expect("the file's history")
            })
        })
        .bench_function("file_dossier", |b| {
            b.iter(|| {
                ws.file_dossier("src/history.rs", None, black_box(&links))
                    .expect("the dossier")
            })
        });
    group.finish();
}

criterion_group!(benches, history);
criterion_main!(benches);
