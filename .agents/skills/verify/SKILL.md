---
name: verify
description: Use when changes in the glintdiff repo need checking before a commit, a push, or marking a PR ready for review, or when asked to run the checks, lint, clippy, or tests locally the way CI does.
---

# Verify

Runs the fmt, clippy and test steps of `.github/workflows/ci.yml` locally and reports each one.
The commands and their meaning are defined in `AGENTS.md` ("Commands & Verification"); this skill
adds the order, the GUI gate and the report.

## Steps

Run everything from the repository root.

1. **List changed files** against `origin/main` (committed, uncommitted and untracked):

   ```bash
   git fetch origin main --quiet
   { git diff --name-only origin/main...HEAD; git diff --name-only HEAD; \
     git ls-files --others --exclude-standard; } | sort -u
   ```

2. **Root workspace: always.** Run all three even if an earlier one fails, so every step gets a
   result:

   ```bash
   cargo fmt --all -- --check
   cargo clippy --locked --workspace --all-targets -- -D warnings
   cargo test --locked --workspace
   ```

3. **Desktop (Rune) workspace: only if a changed path matches**
   `^(crates/glintdiff-(core|gui|bench)/|packaging/|\.github/workflows/ci\.yml)`. This is the rule the `changes`
   job in `ci.yml` uses for its `desktop` output. Also run it when asked for a full run.

   ```bash
   cargo fmt --manifest-path crates/glintdiff-gui/Cargo.toml --all -- --check
   cargo clippy --manifest-path crates/glintdiff-gui/Cargo.toml --locked --all-targets -- -D warnings
   cargo test --manifest-path crates/glintdiff-gui/Cargo.toml --locked
   ```

   On Linux this workspace needs `libxkbcommon-dev` to link.

## `--locked` is required

Keep `--locked` on every clippy and test command; CI uses it. If Cargo refuses to run because a
lockfile needs updating, that is a failed step: a dependency changed without its lockfile. Update
the right lockfile (see "Lockfiles" in `AGENTS.md`) and run again. Do not drop the flag.

## One target directory per worktree

Let each worktree build into its own `target/` and `crates/glintdiff-gui/target/`. Do not point
`CARGO_TARGET_DIR` at a directory shared between worktrees: cargo can then run an executable that
was built from another worktree's sources, and a test or benchmark result from it says nothing
about your change. This matters most for the benchmarks (`AGENTS.md`, "Benchmarks").

## Report

One line per step, in the order run:

| Step | Result |
| --- | --- |
| root fmt | pass / fail |
| root clippy | pass / fail |
| root test | pass / fail (counts) |
| gui fmt / clippy / test | pass / fail, or "skipped: no core, gui or ci.yml changes" |

For each failed step, paste the failing output itself: the compiler or clippy diagnostic, or the
failing test names with their assertion message. The result is green only if every step that ran
exited 0.
