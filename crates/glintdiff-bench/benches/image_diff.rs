//! Comparing the two versions of a changed image pixel by pixel, and fitting the difference
//! image to a terminal. Both run once per comparison on a background thread, so what matters
//! is that they stay linear in the pixels: an image may have 24 million of them.
//!
//! ```bash
//! cargo bench -p glintdiff-bench --bench image_diff
//! ```
#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use glintdiff_core::image_diff::difference_image;
use glintdiff_core::preview::DecodedImage;

/// A picture of `width` × `height` pixels: a gradient, with a block of `changed` × `changed`
/// pixels in another colour, as a screenshot with a moved control has.
fn picture(width: u32, height: u32, changed: u32) -> DecodedImage {
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let inside = x < changed && y < changed;
            rgba.extend_from_slice(&[
                (x % 256) as u8,
                (y % 256) as u8,
                if inside { 255 } else { 40 },
                255,
            ]);
        }
    }
    DecodedImage {
        width,
        height,
        rgba,
        source_width: width,
        source_height: height,
    }
}

fn compare(c: &mut Criterion) {
    let mut group = c.benchmark_group("image_diff/compare");
    group.sample_size(20);
    for (width, height) in [(640u32, 480u32), (1920, 1080), (4000, 3000)] {
        let old = picture(width, height, 0);
        let new = picture(width, height, 64);
        group.throughput(Throughput::Elements(u64::from(width) * u64::from(height)));
        group.bench_with_input(
            BenchmarkId::from_parameter(format!("{width}x{height}")),
            &(old, new),
            |b, (old, new)| b.iter(|| black_box(difference_image(old, new))),
        );
    }
    // A changed size: every pixel only one image covers is a difference.
    let (old, new) = (picture(1920, 1080, 0), picture(1600, 1200, 0));
    group.throughput(Throughput::Elements(1920 * 1200));
    group.bench_function("1920x1080-to-1600x1200", |b| {
        b.iter(|| black_box(difference_image(&old, &new)))
    });
    group.finish();
}

fn fit(c: &mut Criterion) {
    let mut group = c.benchmark_group("image_diff/fit");
    group.sample_size(20);
    let difference = difference_image(&picture(4000, 3000, 0), &picture(4000, 3000, 64));
    group.throughput(Throughput::Elements(4000 * 3000));
    // The pixels of a terminal pane.
    group.bench_function("4000x3000-into-1200x800", |b| {
        b.iter(|| black_box(difference.fitted(1200, 800)))
    });
    group.finish();
}

criterion_group!(benches, compare, fit);
criterion_main!(benches);
