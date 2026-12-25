//! Repo View's branches and tags in isolation: listing the refs of the generated `refs`
//! fixture, the bounded ahead/behind counts of a divergence, a merged branch and a branch past
//! the cap, and the first page of the commits such a branch adds and of the 50,000 it builds on.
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
    let repo = ensure_repo(RepoKind::Refs, &root).expect("the refs fixture");
    let ws = ReviewWorkspace::open(&repo.path, None, DiffTarget::BranchAndWorkingTree)
        .expect("open the fixture");
    let now = 1_796_600_000;
    let list = list_refs(&ws.git, now).expect("the refs");
    let tips: Vec<AheadBehindTip> = ["bench/diverged", "bench/merged", "bench/cap"]
        .into_iter()
        .filter_map(|name| {
            list.of_kind(glintdiff_core::refs::RefKind::LocalBranch)
                .find(|row| row.short_name == name)
                .and_then(AheadBehindTip::of)
        })
        .collect();
    assert_eq!(tips.len(), 3, "the fixture has its branches");
    let counts = ahead_behind(&ws.git, "main", &tips).expect("the counts");
    assert!(
        counts.iter().any(|(_, count)| count.ahead_capped),
        "the cap branch reaches the cap"
    );

    let links = ws
        .link_resolver(&Default::default(), None, None)
        .expect("the resolver");
    let (head, base) = ("refs/heads/bench/cap", "refs/heads/main");
    let (head, base) = (head.to_string(), base.to_string());
    let added = CommitLogQuery::first(CommitScope::Added {
        head: head.clone(),
        base: base.clone(),
    });
    let shared = CommitLogQuery::first(CommitScope::Shared { head, base });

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
        })
        .bench_function("commits_added_page", |b| {
            b.iter(|| {
                ws.commit_log(black_box(&added), None, black_box(&links))
                    .expect("a page")
            })
        })
        .bench_function("commits_shared_page", |b| {
            b.iter(|| {
                ws.commit_log(black_box(&shared), None, black_box(&links))
                    .expect("a page")
            })
        });
    group.finish();
}

criterion_group!(benches, refs);
criterion_main!(benches);
