//! Triage classification in isolation: parsing `.gitattributes` and bucketing changed paths.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench classify
//! ```
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_core::classify::{GitAttributes, classify_path};

/// A `.gitattributes` with `rules` linguist rules, the size a large monorepo carries.
fn attributes_text(rules: usize) -> String {
    let mut out = String::from("* text=auto eol=lf\n*.png binary\n");
    for i in 0..rules {
        let attribute = match i % 3 {
            0 => "linguist-generated=true",
            1 => "linguist-vendored=true",
            _ => "linguist-documentation=true",
        };
        let _ = writeln!(out, "packages/area{i}/**/generated/** {attribute}");
    }
    out
}

/// Paths shaped like a real change set: sources, tests, docs, lockfiles, generated and binary.
fn paths(count: usize) -> Vec<String> {
    (0..count)
        .map(|i| match i % 8 {
            0 => format!("packages/area{}/src/module{i}.rs", i % 200),
            1 => format!("packages/area{}/tests/module{i}_test.rs", i % 200),
            2 => format!("packages/area{}/generated/schema{i}.rs", i % 200),
            3 => format!("docs/guides/topic{i}.md"),
            4 => format!("web/app/components/Widget{i}.tsx"),
            5 => format!("vendor/lib{}/dist/bundle{i}.min.js", i % 40),
            6 => format!("assets/images/icon{i}.png"),
            _ => format!("services/svc{}/Cargo.lock", i % 60),
        })
        .collect()
}

fn parse(c: &mut Criterion) {
    let mut group = c.benchmark_group("classify/parse_gitattributes");
    for rules in [10usize, 200] {
        let text = attributes_text(rules);
        group.throughput(Throughput::Elements(rules as u64));
        group.bench_with_input(BenchmarkId::from_parameter(rules), &text, |b, text| {
            b.iter(|| GitAttributes::parse(black_box(text)));
        });
    }
    group.finish();
}

fn classify(c: &mut Criterion) {
    let paths = paths(5000);
    let mut group = c.benchmark_group("classify/5000_paths");
    group.throughput(Throughput::Elements(paths.len() as u64));
    for rules in [0usize, 10, 200] {
        let attrs = GitAttributes::parse(&attributes_text(rules));
        group.bench_with_input(
            BenchmarkId::new("attribute_rules", rules),
            &attrs,
            |b, attrs| {
                b.iter(|| {
                    for (i, path) in paths.iter().enumerate() {
                        black_box(classify_path(black_box(path), i % 8 == 6, attrs));
                    }
                });
            },
        );
    }
    group.finish();
}

criterion_group!(benches, parse, classify);
criterion_main!(benches);
