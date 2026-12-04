//! Preparing a pull request description for display: the one pass over the host's Markdown
//! that removes HTML, unlinks what is not a web address and links references. It runs when
//! the review's context changes, not per frame, so what matters is that it stays linear.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench description
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_core::description::{Description, parse_prepared};
use glintdiff_core::providers::sample_description_context;

fn prepare(c: &mut Criterion) {
    let context = sample_description_context();
    let sample = context
        .pull_request
        .as_ref()
        .map(|pr| pr.body.clone())
        .unwrap_or_default();
    let mut group = c.benchmark_group("description");
    for copies in [1usize, 16, 128] {
        let body = sample.repeat(copies);
        group.throughput(Throughput::Bytes(body.len() as u64));
        group.bench_with_input(BenchmarkId::new("prepare", body.len()), &body, |b, body| {
            b.iter(|| Description::prepare(black_box(body), &context.links));
        });
        // What the TUI does with the result once; the GUI's component parses it itself.
        if let Description::Markdown(markdown) = Description::prepare(&body, &context.links) {
            group.bench_with_input(
                BenchmarkId::new("parse_prepared", body.len()),
                &markdown,
                |b, markdown| b.iter(|| parse_prepared(black_box(markdown))),
            );
        }
    }
    group.finish();
}

criterion_group!(benches, prepare);
criterion_main!(benches);
