//! Reading the front matter of a Markdown file: finding the block and turning it into the
//! rows of the preview. It runs once when a preview opens, not per frame, so what matters is
//! that it stays linear up to the size cap, for YAML and TOML alike.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench front_matter
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_core::front_matter::{MAX_FRONT_MATTER_ROWS, split_front_matter};
use glintdiff_core::markdown::parse_markdown_file;

const BODY: &str = "\n# Title\n\nA paragraph of the document under the block.\n";

/// A file whose block has `keys` top-level keys: scalars, a folded description, a list and a
/// nested map, as agent skills and static-site pages have them.
fn yaml_file(keys: usize) -> String {
    let mut out = String::from("---\n");
    for n in 0..keys {
        match n % 4 {
            0 => out.push_str(&format!(
                "title{n}: Reviewing change {n} without a checkout\n"
            )),
            1 => out.push_str(&format!(
                "description{n}: >\n  Use when the work is ready to be committed and\n  \
                 published, or when asked to ship change {n}.\n"
            )),
            2 => out.push_str(&format!("tags{n}: [review, git, \"change {n}\"]\n")),
            _ => out.push_str(&format!(
                "author{n}:\n  name: Jane Doe\n  url: https://example.com/people/{n}\n"
            )),
        }
    }
    out.push_str("---\n");
    out.push_str(BODY);
    out
}

fn toml_file(keys: usize) -> String {
    let mut out = String::from("+++\n");
    for n in 0..keys {
        match n % 3 {
            0 => out.push_str(&format!(
                "title{n} = \"Reviewing change {n} without a checkout\"\n"
            )),
            1 => out.push_str(&format!(
                "tags{n} = [\"review\", \"git\", \"change {n}\"]\n"
            )),
            _ => out.push_str(&format!("weight{n} = {n}\n")),
        }
    }
    out.push_str("+++\n");
    out.push_str(BODY);
    out
}

fn read(c: &mut Criterion) {
    let mut group = c.benchmark_group("front_matter");
    // A skill file's two keys, a long page, and as many rows as a block is shown with.
    for keys in [2usize, 16, MAX_FRONT_MATTER_ROWS / 2] {
        for (format, file) in [("yaml", yaml_file(keys)), ("toml", toml_file(keys))] {
            assert!(
                split_front_matter(&file).is_some_and(|f| !f.properties.is_empty()),
                "{format} with {keys} keys is read into rows"
            );
            group.throughput(Throughput::Bytes(file.len() as u64));
            group.bench_with_input(BenchmarkId::new(format, keys), &file, |b, file| {
                b.iter(|| split_front_matter(black_box(file)));
            });
        }
    }
    // What a preview does when it opens: the block and the document after it.
    let file = yaml_file(16);
    group.throughput(Throughput::Bytes(file.len() as u64));
    group.bench_with_input(
        BenchmarkId::new("parse_markdown_file", 16),
        &file,
        |b, file| {
            b.iter(|| parse_markdown_file(black_box(file)));
        },
    );
    group.finish();
}

criterion_group!(benches, read);
criterion_main!(benches);
