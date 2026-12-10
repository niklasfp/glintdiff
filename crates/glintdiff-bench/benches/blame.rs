//! Repo View's blame in isolation: the lines of a viewport and the whole file, on a generated
//! repository whose file 300 commits each touched.
//!
//! The repository is built on first use under the fixtures directory and reused afterwards.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench blame
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use glintdiff_bench::fixtures::{RepoKind, default_root, ensure_repo};
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::blame::{BlameRequest, blame_file};
use glintdiff_core::git::DiffTarget;

/// The clock the ages are read against; fixed, so a run on another day measures the same work.
const NOW: i64 = 1_796_600_000;
/// The file of the fixture, and where a viewport sits in it.
const PATH: &str = "src/history.rs";

fn blame(c: &mut Criterion) {
    let root = default_root();
    let fixture = match ensure_repo(RepoKind::History, &root) {
        Ok(fixture) => fixture,
        Err(error) => {
            eprintln!("blame bench: cannot build {}: {error}", root.display());
            return;
        }
    };
    let workspace =
        match ReviewWorkspace::open(&fixture.path, None, DiffTarget::BranchAndWorkingTree) {
            Ok(workspace) => workspace,
            Err(error) => {
                eprintln!(
                    "blame bench: cannot open {}: {error}",
                    fixture.path.display()
                );
                return;
            }
        };
    let mut group = c.benchmark_group("blame");
    group
        .sample_size(10)
        .measurement_time(Duration::from_secs(5));

    // A viewport's lines plus the margin a frontend asks for: what `B` costs.
    // A viewport inside the file, whose first window is shorter than the whole file.
    let viewport = BlameRequest::around(PATH, 750);
    group.bench_function("viewport", |b| {
        b.iter(|| {
            blame_file(
                &workspace.git,
                &workspace.context,
                &workspace.target,
                black_box(&viewport),
                NOW,
            )
        });
    });

    // The whole file, which a reader who scrolls to its end asks for.
    let whole = BlameRequest {
        path: PATH.to_string(),
        rev: None,
        range: 1..=u32::MAX / 2,
    };
    group.bench_function("whole_file", |b| {
        b.iter(|| {
            blame_file(
                &workspace.git,
                &workspace.context,
                &workspace.target,
                black_box(&whole),
                NOW,
            )
        });
    });

    // A file the commits do not have in the working tree: the commit's own lines only.
    let clean = BlameRequest::around(PATH, 24);
    group.bench_function("small_viewport", |b| {
        b.iter(|| {
            blame_file(
                &workspace.git,
                &workspace.context,
                &workspace.target,
                black_box(&clean),
                NOW,
            )
        });
    });
    group.finish();
}

criterion_group!(benches, blame);
criterion_main!(benches);
