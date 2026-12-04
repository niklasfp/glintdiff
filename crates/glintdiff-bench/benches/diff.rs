//! Diff engine in isolation: hunk computation, up-front stats, content hashes, the full
//! display diff (unified lines, side-by-side rows and word-level spans), and interdiffs.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench diff
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{TextKind, TextPair, text_pair};
use glintdiff_core::diff::{
    DiffOptions, compute_diff_stats, compute_file_diff, compute_interdiff, compute_intraline_spans,
    compute_net_diff_hash,
};

/// Fixtures measured with a small sample: the 1.5 MiB ones and the ones with very long lines.
fn is_heavy(kind: TextKind) -> bool {
    matches!(
        kind,
        TextKind::Huge | TextKind::SparseLarge | TextKind::MinifiedOneLine | TextKind::LongLines
    )
}

fn pairs() -> Vec<(TextKind, TextPair)> {
    TextKind::ALL
        .into_iter()
        .map(|k| (k, text_pair(k)))
        .collect()
}

fn file_diff(c: &mut Criterion) {
    let pairs = pairs();
    let variants = [
        ("default", DiffOptions::default()),
        (
            "ignore_whitespace",
            DiffOptions {
                ignore_whitespace: true,
                ..DiffOptions::default()
            },
        ),
        (
            "full_context",
            DiffOptions {
                expand_all_context: true,
                ..DiffOptions::default()
            },
        ),
    ];
    for (variant, opts) in &variants {
        let mut group = c.benchmark_group(format!("diff/file_diff/{variant}"));
        for (kind, pair) in &pairs {
            group.throughput(Throughput::Bytes(pair.new.len() as u64));
            if is_heavy(*kind) {
                group
                    .sample_size(10)
                    .measurement_time(Duration::from_secs(8));
            } else {
                group
                    .sample_size(50)
                    .measurement_time(Duration::from_secs(5));
            }
            group.bench_with_input(BenchmarkId::from_parameter(kind.name()), pair, |b, pair| {
                b.iter(|| {
                    compute_file_diff(
                        black_box(pair.path),
                        None,
                        black_box(&pair.old),
                        black_box(&pair.new),
                        opts,
                    )
                });
            });
        }
        group.finish();
    }
}

fn stats_and_hashes(c: &mut Criterion) {
    let pairs = pairs();
    let mut group = c.benchmark_group("diff/stats");
    for (kind, pair) in &pairs {
        group.throughput(Throughput::Bytes(pair.new.len() as u64));
        if is_heavy(*kind) {
            group
                .sample_size(10)
                .measurement_time(Duration::from_secs(8));
        } else {
            group
                .sample_size(50)
                .measurement_time(Duration::from_secs(5));
        }
        group.bench_with_input(BenchmarkId::from_parameter(kind.name()), pair, |b, pair| {
            b.iter(|| compute_diff_stats(pair.path, black_box(&pair.old), black_box(&pair.new)));
        });
    }
    group.finish();

    let mut group = c.benchmark_group("diff/net_hash");
    for (kind, pair) in &pairs {
        group.throughput(Throughput::Bytes(pair.new.len() as u64));
        if is_heavy(*kind) {
            group
                .sample_size(10)
                .measurement_time(Duration::from_secs(8));
        } else {
            group
                .sample_size(50)
                .measurement_time(Duration::from_secs(5));
        }
        group.bench_with_input(BenchmarkId::from_parameter(kind.name()), pair, |b, pair| {
            b.iter(|| compute_net_diff_hash(pair.path, black_box(&pair.old), black_box(&pair.new)));
        });
    }
    group.finish();
}

fn interdiff(c: &mut Criterion) {
    let mut group = c.benchmark_group("diff/interdiff");
    for kind in [TextKind::Small, TextKind::Medium] {
        let pair = text_pair(kind);
        group.throughput(Throughput::Bytes(pair.new.len() as u64));
        group.bench_with_input(
            BenchmarkId::from_parameter(kind.name()),
            &pair,
            |b, pair| {
                b.iter(|| {
                    compute_interdiff(
                        pair.path,
                        black_box(&pair.old),
                        black_box(&pair.new),
                        &DiffOptions::default(),
                    )
                });
            },
        );
    }
    group.finish();
}

fn intraline(c: &mut Criterion) {
    // One changed line of each length. The longest is past the word-diff length cap, so it
    // measures the early return that keeps minified lines cheap.
    let line = |words: usize, salt: usize| -> String {
        (0..words)
            .map(|i| format!("token{} value_{} ", i, (i * 7 + salt) % 13))
            .collect()
    };
    let cases = [
        ("80_bytes", 5),
        ("400_bytes", 25),
        ("1900_bytes", 118),
        ("8000_bytes", 500),
    ];
    let mut group = c.benchmark_group("diff/intraline_spans");
    for (name, words) in cases {
        let old = line(words, 0);
        let new = line(words, 3);
        group.throughput(Throughput::Bytes(new.len() as u64));
        group.bench_with_input(
            BenchmarkId::from_parameter(name),
            &(old, new),
            |b, (old, new)| {
                b.iter(|| compute_intraline_spans(black_box(old), black_box(new)));
            },
        );
    }
    group.finish();
}

criterion_group!(benches, file_diff, stats_and_hashes, interdiff, intraline);
criterion_main!(benches);
