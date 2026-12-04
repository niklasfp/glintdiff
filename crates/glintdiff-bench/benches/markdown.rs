//! Reading a Markdown text: into the block model the TUI lays out (`parse_markdown`), and cut
//! at its alerts into the pieces the desktop app draws (`alert_segments`). Both find the
//! alerts and replace emoji shortcodes on the way. A text is read when it is loaded, not per
//! frame, so what matters is that reading stays linear.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench markdown
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_core::markdown::{SAMPLE_ALERTS, alert_segments, parse_markdown};

fn read(c: &mut Criterion) {
    // The sample has every kind of alert; the line added to it has shortcodes and an address.
    let sample =
        format!("{SAMPLE_ALERTS}\n:rocket: Shipped, see https://example.com/notes :tada:\n\n");
    let mut group = c.benchmark_group("markdown");
    for copies in [1usize, 16, 128] {
        let text = sample.repeat(copies);
        group.throughput(Throughput::Bytes(text.len() as u64));
        group.bench_with_input(BenchmarkId::new("parse", text.len()), &text, |b, text| {
            b.iter(|| parse_markdown(black_box(text)));
        });
        group.bench_with_input(
            BenchmarkId::new("alert_segments", text.len()),
            &text,
            |b, text| b.iter(|| alert_segments(black_box(text))),
        );
    }
    group.finish();
}

criterion_group!(benches, read);
criterion_main!(benches);
