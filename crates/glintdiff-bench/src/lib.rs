//! Benchmark support for GlintDiff: deterministic fixtures, timing and memory measurement,
//! the result model, and the frontend-neutral scenarios.
//!
//! Nothing in this crate runs as part of `cargo test` except its own unit tests. The pieces:
//!
//! - [`fixtures`]: generated source text and scratch Git repositories (no network).
//! - [`measure`]: percentiles over timing samples, peak and current resident set size.
//! - [`report`]: the JSON result model, the Markdown summary, and run-to-run comparison.
//! - [`scenario`]: arguments shared by every benchmark process, and the scenarios that need
//!   only `glintdiff-core` (startup phase breakdown, file watching).
//!
//! The criterion targets live in `benches/`. The TUI and GUI scenarios live next to their
//! frontends (`crates/glintdiff-tui/benches/bench_tui.rs` and
//! `crates/glintdiff-gui/benches/bench_gui.rs`) and use this crate for everything shared.
#![forbid(unsafe_code)]

pub mod fixtures;
pub mod measure;
pub mod report;
pub mod scenario;
