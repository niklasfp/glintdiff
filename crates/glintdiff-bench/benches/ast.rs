//! Tree-sitter work in isolation: symbol outlines, changed symbols, syntax tokenization,
//! identifiers and imports, for three languages at a small and a near-cap size.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench ast
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{
    TextKind, python_source, rust_source, text_pair, typescript_source,
};
use glintdiff_core::MAX_SYNTAX_HIGHLIGHT_BYTES;
use glintdiff_core::ast::{
    extract_changed_symbols, extract_imports, extract_line_identifiers, extract_symbols,
    tokenize_lines,
};
use glintdiff_core::diff::{DiffOptions, compute_file_diff};

struct Source {
    name: String,
    path: &'static str,
    text: String,
}

/// Each language at 16 KiB and just under the highlighting cap, plus one Rust file over the
/// cap to show what skipping costs.
fn sources() -> Vec<Source> {
    let near_cap = MAX_SYNTAX_HIGHLIGHT_BYTES - 16 * 1024;
    let mut out = Vec::new();
    for (lang, path, generate) in [
        (
            "rust",
            "src/lib.rs",
            rust_source as fn(u64, usize) -> String,
        ),
        ("typescript", "src/app.ts", typescript_source),
        ("python", "pkg/app.py", python_source),
    ] {
        for (size_name, bytes) in [("16KiB", 16 * 1024), ("240KiB", near_cap)] {
            let mut text = generate(7, bytes);
            // The generators overshoot by up to one item; stay under the cap on purpose.
            if text.len() > MAX_SYNTAX_HIGHLIGHT_BYTES {
                let cut = text[..MAX_SYNTAX_HIGHLIGHT_BYTES].rfind('\n').unwrap_or(0);
                text.truncate(cut + 1);
            }
            out.push(Source {
                name: format!("{lang}/{size_name}"),
                path,
                text,
            });
        }
    }
    out.push(Source {
        name: "rust/1MiB_over_cap".to_string(),
        path: "src/big.rs",
        text: rust_source(9, 1024 * 1024),
    });
    out
}

fn per_source(c: &mut Criterion) {
    let sources = sources();
    type Op = (&'static str, fn(&str, &str));
    let ops: [Op; 4] = [
        ("ast/symbols", |path, text| {
            black_box(extract_symbols(path, text));
        }),
        ("ast/tokenize_lines", |path, text| {
            black_box(tokenize_lines(path, text));
        }),
        ("ast/line_identifiers", |path, text| {
            black_box(extract_line_identifiers(path, text));
        }),
        ("ast/imports", |path, text| {
            black_box(extract_imports(path, text));
        }),
    ];
    for (group_name, op) in ops {
        let mut group = c.benchmark_group(group_name);
        group
            .sample_size(20)
            .measurement_time(Duration::from_secs(5));
        for source in &sources {
            group.throughput(Throughput::Bytes(source.text.len() as u64));
            group.bench_with_input(BenchmarkId::from_parameter(&source.name), source, |b, s| {
                b.iter(|| op(black_box(s.path), black_box(&s.text)));
            });
        }
        group.finish();
    }
}

fn changed_symbols(c: &mut Criterion) {
    let mut group = c.benchmark_group("ast/changed_symbols");
    group
        .sample_size(20)
        .measurement_time(Duration::from_secs(5));
    for kind in [TextKind::Small, TextKind::Medium] {
        let pair = text_pair(kind);
        let diff = compute_file_diff(
            pair.path,
            None,
            &pair.old,
            &pair.new,
            &DiffOptions::default(),
        );
        let (old_lines, new_lines) = diff.changed_line_sets();
        group.throughput(Throughput::Bytes(pair.new.len() as u64));
        group.bench_function(BenchmarkId::from_parameter(kind.name()), |b| {
            b.iter(|| {
                extract_changed_symbols(
                    black_box(pair.path),
                    black_box(&pair.old),
                    black_box(&pair.new),
                    &old_lines,
                    &new_lines,
                )
            });
        });
    }
    group.finish();
}

criterion_group!(benches, per_source, changed_symbols);
criterion_main!(benches);
