//! Repo View's branches and tags in isolation: listing the refs of the generated `history`
//! fixture, and one bounded ahead/behind walk against its default branch.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench refs
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{RepoKind, default_root, ensure_repo};
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::history::{CommitLogQuery, CommitScope};
use glintdiff_core::refs::{AheadBehindTip, ahead_behind, list_refs};

fn refs(c: &mut Criterion) {
    let root = default_root();
    let repo = ensure_repo(RepoKind::History, &root).expect("the history fixture");
    let ws = ReviewWorkspace::open(&repo.path, None, DiffTarget::BranchAndWorkingTree)
        .expect("open the fixture");
    let links = ws.link_resolver(None, None).expect("the resolver");
    let now = 1_796_600_000;
    // An older commit on the same branch: one side of a bounded ahead/behind walk.
    let older = ws
        .commit_log(&CommitLogQuery::first(CommitScope::Head), None, &links)
        .expect("the first page")
        .entries
        .get(20)
        .map(|entry| entry.oid.clone())
        .expect("a commit deep enough for the walk");
    let tips = vec![AheadBehindTip {
        key: "refs/heads/main".to_string(),
        oid: older,
    }];

    let mut group = c.benchmark_group("refs");
    group
        .sample_size(30)
        .measurement_time(Duration::from_secs(10))
        .bench_function("list_refs", |b| {
            b.iter(|| list_refs(black_box(&ws.git), now).expect("the refs"))
        })
        .bench_function("ahead_behind", |b| {
            b.iter(|| {
                ahead_behind(black_box(&ws.git), "main", black_box(&tips)).expect("the counts")
            })
        });
    group.finish();
}

criterion_group!(benches, refs);
criterion_main!(benches);
