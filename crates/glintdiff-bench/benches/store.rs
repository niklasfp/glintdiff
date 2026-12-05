//! SQLite review store in isolation: opening and migrating, sessions, file and hunk review
//! state, snapshots, comments, and stored diff stats, at the sizes a large review reaches.
//!
//! Every database lives in a temporary directory that is removed afterwards.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench store
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use glintdiff_bench::fixtures::rust_source;
use glintdiff_core::git::{FileStats, StatsKey};
use glintdiff_core::store::{AnchorKind, DiffSide, NewComment, ReviewStatus, ReviewStore};

const REVIEWED_FILES: usize = 3000;
const COMMENTS: usize = 1000;

fn comment(session_id: i64, idx: usize) -> NewComment {
    NewComment {
        session_id,
        path: Some(format!(
            "crates/pkg{:02}/src/file{}.rs",
            idx % 50,
            idx % 200
        )),
        anchor_kind: AnchorKind::Line,
        side: DiffSide::New,
        start_line: Some((idx % 400) as u32 + 1),
        end_line: Some((idx % 400) as u32 + 1),
        hunk_hash: None,
        label: "change".into(),
        blocking: false,
        body: format!("Review note {idx}: consider tightening this bound."),
        snippet: Some("let total = total.wrapping_add(value);".to_string()),
    }
}

/// A store holding a large review: 3,000 reviewed files, 20 hunks on one file, 1,000 comments.
fn populated(dir: &std::path::Path) -> (ReviewStore, i64) {
    let store = ReviewStore::open(&dir.join("glintdiff.db")).expect("open store");
    let session = store
        .ensure_session("bench/changes", Some("base"), Some("head"))
        .expect("session");
    for i in 0..REVIEWED_FILES {
        store
            .set_file_review(
                session.id,
                &format!("crates/pkg{:02}/src/file{i}.rs", i % 50),
                ReviewStatus::Reviewed,
                &format!("hash{i}"),
                None,
                None,
            )
            .expect("file review");
    }
    for i in 0..20 {
        store
            .set_hunk_review(
                session.id,
                "crates/pkg00/src/file0.rs",
                &format!("hunk{i}"),
                ReviewStatus::Reviewed,
            )
            .expect("hunk review");
    }
    for i in 0..COMMENTS {
        store.add_comment(&comment(session.id, i)).expect("comment");
    }
    (store, session.id)
}

fn open(c: &mut Criterion) {
    let mut group = c.benchmark_group("store/open");
    group
        .sample_size(30)
        .measurement_time(Duration::from_secs(5));

    group.bench_function("new_database", |b| {
        b.iter_batched(
            || tempfile::tempdir().expect("tempdir"),
            |dir| {
                let store = ReviewStore::open(&dir.path().join("glintdiff.db")).expect("open");
                black_box(&store);
                dir
            },
            BatchSize::PerIteration,
        );
    });

    let dir = tempfile::tempdir().expect("tempdir");
    drop(populated(dir.path()));
    let path = dir.path().join("glintdiff.db");
    group.bench_function("existing_database", |b| {
        b.iter(|| ReviewStore::open(black_box(&path)).expect("open"));
    });
    group.finish();
}

fn reads(c: &mut Criterion) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, session_id) = populated(dir.path());
    let snapshot = rust_source(5, 64 * 1024);
    store
        .set_file_review(
            session_id,
            "src/snapshot.rs",
            ReviewStatus::Reviewed,
            "hash",
            None,
            Some(snapshot.as_bytes()),
        )
        .expect("snapshot");

    let mut group = c.benchmark_group("store/read");
    group.bench_function("ensure_session", |b| {
        b.iter(|| {
            store
                .ensure_session("bench/changes", Some("base"), Some("head"))
                .expect("session")
        });
    });
    group.bench_function(BenchmarkId::new("list_file_reviews", REVIEWED_FILES), |b| {
        b.iter(|| store.list_file_reviews(session_id).expect("list"));
    });
    group.bench_function("list_hunk_reviews", |b| {
        b.iter(|| {
            store
                .list_hunk_reviews(session_id, "crates/pkg00/src/file0.rs")
                .expect("list")
        });
    });
    group.bench_function(BenchmarkId::new("list_comments_all", COMMENTS), |b| {
        b.iter(|| store.list_comments(session_id, None).expect("list"));
    });
    group.bench_function("list_comments_one_path", |b| {
        b.iter(|| {
            store
                .list_comments(session_id, Some("crates/pkg00/src/file0.rs"))
                .expect("list")
        });
    });
    group.bench_function("load_snapshot_64KiB", |b| {
        b.iter(|| {
            store
                .load_file_snapshot(session_id, "src/snapshot.rs")
                .expect("load")
        });
    });
    group.finish();
}

fn writes(c: &mut Criterion) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, session_id) = populated(dir.path());
    let snapshot = rust_source(5, 64 * 1024);

    let mut group = c.benchmark_group("store/write");
    group
        .sample_size(30)
        .measurement_time(Duration::from_secs(5));
    group.bench_function("set_file_review", |b| {
        b.iter(|| {
            store
                .set_file_review(
                    session_id,
                    "src/target.rs",
                    ReviewStatus::Reviewed,
                    "hash",
                    None,
                    None,
                )
                .expect("set")
        });
    });
    group.bench_function("set_file_review_with_64KiB_snapshot", |b| {
        b.iter(|| {
            store
                .set_file_review(
                    session_id,
                    "src/target.rs",
                    ReviewStatus::Reviewed,
                    "hash",
                    None,
                    Some(black_box(snapshot.as_bytes())),
                )
                .expect("set")
        });
    });
    group.bench_function("set_hunk_review", |b| {
        b.iter(|| {
            store
                .set_hunk_review(session_id, "src/target.rs", "hunk", ReviewStatus::Reviewed)
                .expect("set")
        });
    });
    let mut next = COMMENTS;
    group.bench_function("add_comment", |b| {
        b.iter(|| {
            next += 1;
            store.add_comment(&comment(session_id, next)).expect("add")
        });
    });
    group.finish();
}

/// Stored diff stats at the size of a large change set: reading all of them back is what a
/// listing after the first does instead of diffing, and writing them is what the first does.
fn diff_stats(c: &mut Criterion) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = ReviewStore::open(&dir.path().join("glintdiff.db")).expect("open store");
    let entries: Vec<(StatsKey, FileStats)> = (0..REVIEWED_FILES)
        .map(|idx| {
            let key = StatsKey {
                path: format!("crates/pkg{:02}/src/file{idx}.rs", idx % 50),
                old_oid: format!("{:040x}", idx * 2 + 1),
                new_oid: format!("{:040x}", idx * 2 + 2),
                exact_rename: false,
            };
            let stats = FileStats {
                additions: idx % 90,
                deletions: idx % 40,
                is_binary: false,
                truncated: false,
                old_size: 4096,
                new_size: 4200,
                file_hash: format!("{idx:064x}"),
            };
            (key, stats)
        })
        .collect();
    let keys: Vec<Option<StatsKey>> = entries.iter().map(|(key, _)| Some(key.clone())).collect();

    let mut group = c.benchmark_group("store/diff_stats");
    group
        .sample_size(20)
        .measurement_time(Duration::from_secs(5));
    group.bench_function(BenchmarkId::new("put", REVIEWED_FILES), |b| {
        b.iter(|| assert_eq!(store.put_diff_stats(black_box(&entries)), REVIEWED_FILES));
    });
    group.bench_function(BenchmarkId::new("get", REVIEWED_FILES), |b| {
        b.iter(|| store.get_diff_stats(black_box(&keys)));
    });
    let unknown: Vec<Option<StatsKey>> = entries
        .iter()
        .map(|(key, _)| {
            Some(StatsKey {
                path: format!("{}.new", key.path),
                ..key.clone()
            })
        })
        .collect();
    group.bench_function(BenchmarkId::new("get_none_stored", REVIEWED_FILES), |b| {
        b.iter(|| store.get_diff_stats(black_box(&unknown)));
    });
    group.finish();
}

criterion_group!(benches, open, reads, writes, diff_stats);
criterion_main!(benches);
