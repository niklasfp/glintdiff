# Baseline: macOS on Apple silicon

First recorded baseline of the benchmarks described in [README.md](README.md). No budgets are
set; this is what GlintDiff does today, and a list of where the time and memory go.

## Conditions

| | |
| --- | --- |
| Machine | Apple M2 Pro, 12 logical cores, 32 GiB memory, AC power |
| System | macOS 27.2.1, `rustc` 1.99.1, release profile |
| Code | `fe84bb8` on `main` plus the benchmark commits (the JSON says `0.1.0 (95eefaf)`). Later commits on `main` were not re-measured |
| Date | 2 December 2026 |
| Settings | Built-in defaults. The user's configuration file is not applied |

The machine was not quiet. A virtual machine and other Rust builds ran on it at times, and the
load average was about 4 when the fixture run started (7.5 when it ended) and 2 to 7 during
the large-repository run, which shared the machine with the criterion run. Every benchmark
process is single-threaded apart from the TUI worker, so each still had a core, but treat
differences of 10 to 20% as noise. The GUI numbers at several gigabytes of memory are the
least stable: an earlier trial run of the `huge-file` GUI scenario, before the final harness
and on an older commit, measured about half the times recorded here.

How it was recorded:

```bash
tools/bench/run.sh --out <DIR>                         # fixtures: 37 minutes
tools/bench/large-repos.sh --out <DIR> -- --timeout 3600   # large repositories: 2 hours
cargo bench -p glintdiff-bench -- --save-baseline macos-arm64   # 32 minutes
```

Peak memory in these files was read inside each process with `getrusage`. The harness has
since dropped the dependency that needed and takes the peak on macOS from `/usr/bin/time -l`
instead. Both report the same quantity: a re-run of the `small` and `pathological` fixtures
with the new method gave the same startup peaks within 1 MiB (for example 17.5 against 17.1
MiB for the TUI and 35.7 against 35.1 for the GUI) and scenario peaks within the run-to-run
spread (GUI `pathological` interactions 1,270 against 1,259 MiB). The peak at each checkpoint,
which the JSON also holds, is no longer recorded on macOS.

The results are [baseline-macos-arm64.json](baseline-macos-arm64.json) (fixtures) and
[baseline-macos-arm64-large-repos.json](baseline-macos-arm64-large-repos.json). Every table
below is a selection; `glintdiff-bench summary <file>` prints all rows. No measurement failed
or timed out. The criterion baseline lives in `target/criterion` and is not committed; its
medians are listed under [Core micro-benchmarks](#core-micro-benchmarks).

The user's configuration file appeared on the machine during the large-repository run. The
scenario processes never apply it, but the real executable behind the `gui-app` rows did for
`llvm-releases`, `runtime` and `runtime-releases` (an open inspector panel). That is noise
against the minutes the two release change sets spend listing changes; for `runtime` a
re-check with the settings pinned, as the runner now always does, gave 334 ms against the
342 ms recorded.

## Worst offenders

Ranked by how much of a review session they cost.

1. **Diffing one file is quadratic in its length when lines repeat.** A 15-line change in a
   1.5 MiB real Rust file takes 3.9 s to diff, and the same change in a file whose lines are
   all different takes 2.9 ms. The 1.5 MiB fixture file costs 8.8 s with five small edits and
   11.3 s with 18,500 changed lines; a 1,200-package `Cargo.lock` 234 ms; a 600 KiB generated
   file 1.4 s. Every other item on this list is made worse by it.
2. **Startup diffs every changed file before the first frame, on the UI thread, in both
   frontends.** Warm start is
   12 ms (TUI) and 19 ms (GUI) on six changed files, 1.2 s on 3,100, 3.4 s on the
   `pathological` fixture and 39 to 44 s on `huge-file`. On release-to-release change sets:
   14 s for rust (35,642 files), 105 s for dotnet/runtime (22,258 files) and 210 to 232 s for
   llvm (65,579 files), with nothing on screen until it is done. The default branch mode does
   the work twice: listing changes takes 2.0 times as long as committed-only on every fixture.
3. **The GUI builds every row of the diff and of the navigator on each frame.** A frame after a state
   change takes 0.8 ms on `small`, 35 ms with 3,100 changed files, 121 ms on a 5,000-row
   diff and 3.1 s on the 56,000-row diff of `huge-file`, where a wheel step takes 0.76 s and
   memory reaches 5.6 GiB. On rust 1.80.0..1.90.0 the largest diff (119,757 rows) took 209 s
   to open and 735 s for one frame, at 8.2 GiB. The TUI draws a frame in 0.2 to 0.5 ms on
   every input measured.
4. **The GUI does repository work on the UI thread.** Opening the 1.5 MiB diff
   freezes it for 30 s, a whitespace toggle for 19 s, "load anyway" on the 3 MiB file for
   37 s. The TUI spends 0.2 to 0.4 ms on its UI thread for the same inputs and shows the
   result when its worker is done (11.5 s, 11.6 s, 38 s).
5. **GUI memory grows over a session.** Stepping three times through the same ten files of
   `pathological`: 1.0 GiB, 4.7 GiB,
   5.4 GiB. The TUI on the same session: 64, 72, 76 MiB.

Smaller findings:

- **A changed submodule made the whole review fail to open.** Found on rust 1.80.0..1.90.0
  and fixed with the benchmarks; showing submodule changes as rows came after it.
- **TUI start asks macOS for the appearance with a `defaults` process**: `theme_detect` is 5
  to 7 ms of a 12.5 ms warm start on a small repository. Setting `COLORFGBG` or
  `TERM_BACKGROUND` avoids it.
- **Startup does grow with repository size even for a three-file change**: 169 ms (rust,
  55,000 files), 363 ms (runtime, 59,000), 487 ms (llvm, 160,000) against 12 ms on the small
  fixture. Almost all of it is finding the uncommitted changes (`list_changes`).
- **Showing all files in the GUI** takes 3.0 s on rust, 3.1 s on runtime and 6.7 s on llvm,
  and every frame afterwards 0.5 to 1.5 s, because of item 3. In the TUI the list arrives
  after 0.3 to 0.9 s and applying it blocks the UI thread for 32 to 98 ms.
- **Go to definition gains nothing from its symbol cache** on the 5,000-file fixture: 111 ms
  with an empty index, 108 ms with a warm one.
- **The TUI clones the focused file for every definition lookup** on the UI thread: 7 ms per
  lookup on the 1.5 MiB file.
- **A binary file over the 2 MiB cap is not recognised as binary**, because it is never
  read. It lands in the source group and is the first file both frontends open on
  `pathological`.
- **The TUI event loop polls its worker every 50 ms**, so every background result reaches the
  screen up to 50 ms later than the `settled:` numbers here. A file switch that settles in
  2.4 ms is shown after 27 ms on average.
- **First launch of a freshly built executable** takes 0.5 to 1.0 s of wall time on macOS
  against 18 to 73 ms warm, while the in-process time is 29 to 42 ms: the system checks a
  new binary once. Not GlintDiff's doing, but it is what the "first, wall" column shows.

What is fine: TUI frame and input times (0.2 to 0.5 ms, p99 under 2.5 ms, on every
repository including llvm), TUI memory (17 MiB small, 258 MiB peak on `huge-file`, 1.0 GiB on llvm
19..21), the review store (microseconds per operation, 1.8 ms to create a database), file
watching (2 ms to start even on 160,000 files, a change reported after 3 to 13 ms, no false
reports, 1 MiB of memory), and triage (0.35 µs per path, 6.8 µs with 200 attribute rules).

## Startup

Milliseconds, median of the warm launches (five on the fixtures, two on the large
repositories, one on the release change sets). "In process" is from the start of `main` to
the first frame; `gui-app` is the real executable rendering one headless frame, spawn to
exit.

| Repository | Changed files | Core phases | TUI, in process | GUI, in process | `gui-app`, wall | Peak RSS, TUI / GUI / `gui-app` (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `small` | 6 | 8.2 | 12.5 | 18.6 | 73 | 17 / 35 / 95 |
| `many-files` | 3,105 | 1,236 | 1,234 | 1,414 | 1,484 | 25 / 128 / 194 |
| `pathological` | 11 | 3,388 | 3,366 | 3,437 | 3,405 | 23 / 37 / 96 |
| `huge-file` | 5 | 38,500 | 44,084 | 38,736 | 40,291 | 35 / 47 / 105 |
| rust, three edited files | 3 | 207 | 169 | 166 | 204 | 47 / 61 / 119 |
| runtime, three edited files | 3 | 346 | 363 | 300 | 342 | 54 / 69 / 126 |
| llvm, three edited files | 3 | 483 | 487 | 483 | 602 | 83 / 97 / 143 |
| rust 1.80.0..1.90.0 | 35,642 | 13,808 | 14,975 | 28,180 | 17,753 | 137 / 1,520 / 1,773 |
| runtime v8.0.0..v9.0.0 | 22,258 | 108,216 | 105,168 | 108,144 | 106,291 | 192 / 949 / 1,136 |
| llvm 19.1.0..21.1.0 | 65,579 | 232,143 | 209,538 | 221,496 | 223,250 | 514 / 2,920 / 2,827 |

Where the time goes, warm (milliseconds):

| Repository | `repo_open` | `store_open` | `resolve_context` | `list_changes` | `first_diff` + `first_syntax` | TUI `theme_detect` | TUI `first_frame` | GUI `first_frame` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `small` | 0.36 | 0.53 | 0.44 | 2.7 | 0.96 | 5.1 | 0.52 | 10.4 |
| `many-files` | 0.48 | 0.66 | 0.47 | 1,226 | 1.1 | 6.7 | 0.57 | 151 |
| `huge-file` | 0.44 | 0.58 | 0.51 | 38,489 | 3.4 | 7.5 | 0.51 | 10.8 |
| llvm, three edited files | 0.42 | 0.57 | 0.52 | 471 | 4.2 | 5.4 | 0.32 | 8.6 |
| rust 1.80.0..1.90.0 | 0.46 | 1.9 | 1.2 | 13,799 | 0.15 | 6.0 | 0.51 | 5,282 |
| llvm 19.1.0..21.1.0 | 0.66 | 3.2 | 1.5 | 232,127 | 3.6 | 12.9 | 0.79 | 5,922 |

Opening the repository, the review store, the configuration and the themes cost about 2 ms
together and do not grow with anything. On the first launch the store takes 1.6 to 2.4 ms to
create its database. Everything else is `list_changes`, and for the GUI the first frame once
the navigator has tens of thousands of rows.

## Responsiveness

Milliseconds, p50 / p95. `ui` is the time the UI thread is busy from the input to the next
frame; `settled` (TUI only) runs until the result of the background work is on screen.

TUI:

| Operation | `small` | `many-files` | `huge-file` | rust 1.80..1.90 | llvm 19..21 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Frame, side by side | 0.37 / 0.38 | 0.44 / 0.57 | 0.38 / 0.46 | 0.43 / 0.53 | 0.44 / 0.46 |
| Scroll one line (`ui`) | 0.38 / 0.39 | 0.45 / 0.61 | 0.39 / 0.40 | 0.44 / 0.56 | 0.44 / 0.47 |
| Switch file (`ui`) | 0.23 / 0.39 | 0.31 / 0.45 | 0.25 / 0.25 | 0.33 / 0.88 | 0.30 / 0.32 |
| Switch file (`settled`) | 2.6 / 2.8 | 2.4 / 3.2 | 314 / 11,271 | 3.8 / 59 | 9.3 / 81 |
| Open the largest diff (`settled`) | (already open) | 2.4 | 11,503 | 28 | 31 |
| Apply a loaded file (`ui`) | 0.39 / 0.45 | 0.51 / 0.65 | 4.9 / 9.6 | 0.63 / 3.8 | 0.46 / 2.3 |
| Toggle whitespace (`settled`) | 1.3 / 1.5 | 2.5 / 2.5 | 11,589 / 11,632 | 26 / 34 | 28 / 28 |
| Palette, per typed character (`ui`) | 0.34 / 0.35 | 1.2 / 1.3 | 0.48 / 0.49 | 10.5 / 12.7 | 15.8 / 17.7 |
| Show all files (`settled`) | 1.3 | 39 | 3.6 | 91 | 185 |
| Go to definition, first (`settled`) | 0.87 | 1.6 | 8.3 | 11.9 | 12.4 |

GUI (all `ui`; there is no background work):

| Operation | `small` | `many-files` | `pathological` | `huge-file` | rust 1.80..1.90 | llvm 19..21 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Frame after a change, first file | 0.76 / 0.78 | 33 / 34 | 0.12 / 0.14 | 0.63 / 2.0 | 492 / 949 | 786 / 876 |
| Frame after a change, largest diff | 0.77 / 0.87 | 35 / 37 | 121 / 129 | 3,127 / 3,406 | 735,223 | 20,037 |
| Wheel step | 0.07 / 0.47 | 3.3 / 7.5 | 43 / 72 | 756 / 1,095 | 1,284 / 1,345 | 463 / 707 |
| Open the largest diff | 1.8 | 47 | 296 | 30,207 | 208,988 | 20,949 |
| Switch file | 3.0 / 4.8 | 50 / 55 | 11 / 149 | 8,538 / 8,974 | 605 / 1,282 | 984 / 1,087 |
| Toggle whitespace | 1.3 / 1.4 | 35 / 36 | 128 / 132 | 19,486 / 24,244 | 2,526 / 2,585 | 1,217 / 2,167 |
| Palette, open | 5.9 | 259 | 3.4 | 13.6 | 3,603 | 9,709 |
| Palette, per typed character | 1.3 / 1.6 | 103 / 134 | 0.83 / 1.1 | 2.8 / 4.9 | 1,327 / 1,880 | 2,308 / 6,353 |
| Show all files | 2.9 | 155 | 4.3 | 7.5 | 2,106 | 6,176 |
| Go to definition, first | 1.3 | 37 | 266 | 1,586 | 2,519 | 1,641 |

The largest diffs: `src/huge.rs` in `huge-file` (18,525 added and 18,519 removed lines,
56,532 side-by-side rows), `package-lock.json` in `pathological` (5,088 rows),
`library/stdarch/intrinsics_data/arm_intrinsics.json` in rust (119,757 added lines) and a
libc++ test in llvm (44,490 rows). On the release change sets the GUI loops stopped at their
20-second budget, so those cells are single samples.

Nothing in the TUI blocks its UI thread for more than 10 ms except applying the repository
file list (32 to 98 ms on the large repositories) and the startup itself. In the GUI
everything blocks it.

## Memory

Resident set size in MiB: after opening, with the largest diff open, after scrolling through
it, and the peak of the whole `interactions` process.

| Repository | TUI | GUI |
| --- | --- | --- |
| `small` | 17, 17, 17, peak 19 | 35, 40, 40, peak 52 |
| `many-files` | 24, 25, 25, peak 30 | 128, 169, 172, peak 377 |
| `pathological` | 21, 30, 31, peak 85 | 38, 316, 540, peak 1,259 |
| `huge-file` | 30, 86, 117, peak 258 | 46, 2,894, 4,542, peak 5,631 |
| rust 1.80.0..1.90.0 | 138, 202, 252, peak 738 | 1,518, 3,076, 6,525, peak 8,231 |
| llvm 19.1.0..21.1.0 | 516, 522, 541, peak 1,036 | 2,930, 4,753, 4,694, peak 7,688 |

Long session (three passes over up to 300 files, memory at the end of each pass):

| Repository | TUI | GUI |
| --- | --- | --- |
| `many-files` (900 files opened) | 25, 25, 25 | 198, 201, 201 |
| `pathological` (30 files opened) | 64, 72, 76 | 974, 4,706, 5,389 |
| `huge-file` (12 files opened) | 101, 115, 120 | 3,149, 3,610, 3,134 |
| llvm 19.1.0..21.1.0 | 539, 539, 526 (900 files) | 3,774, 4,075, 3,654 (53 files) |

The TUI's memory follows the focused file and the change list and is stable over a session.
The GUI's follows the number of rows it has built and, on `pathological`, keeps growing.

## File watching

| Repository | Files | Watcher start (ms) | Change reported after (ms) | False reports in 2 s idle | Memory added (MiB) |
| --- | ---: | ---: | ---: | --- | ---: |
| `small` | 15 | 1.9 | 11.2 | none | 1 |
| `many-files` | 5,103 | 2.2 | 12.4 | none | 1 |
| rust | 55,079 | 4.3 | 4.0 | none | 1 |
| runtime | 59,319 | 2.5 | 3.2 | none | 1 |
| llvm | 160,084 | 2.0 | 11.9 | none | 1 |

File watching does not depend on the size of the tree on macOS (FSEvents). The 300 ms
debounce of the watcher does not delay the first report.

## Core micro-benchmarks

Criterion medians. The full list is 118 benchmarks; these are the ones that explain the
numbers above.

| Benchmark | Median |
| --- | ---: |
| `diff/stats/small` (8 KiB) | 0.30 ms |
| `diff/stats/medium` (200 KiB, heavy edit) | 176 ms |
| `diff/stats/lockfile` (`Cargo.lock`, 1,200 packages) | 234 ms |
| `diff/stats/sparse-large` (1.5 MiB, five small edits) | 8.8 s |
| `diff/stats/huge` (1.5 MiB, 18,500 changed lines) | 11.3 s |
| `diff/stats/minified-one-line` (1.5 MiB on one line) | 1.8 ms |
| `diff/file_diff/default/huge` | 12.3 s |
| `diff/file_diff/default/long-lines` (300 lines of 1,900 bytes) | 13.6 ms |
| `diff/intraline_spans/1900_bytes` | 147 µs |
| `ast/symbols/rust/240KiB` | 128 ms |
| `ast/tokenize_lines/rust/240KiB` | 36 ms |
| `ast/line_identifiers/python/240KiB` | 96 ms |
| `ast/changed_symbols/medium` | 65 ms |
| `nav/directory_tree/flatten_expanded/100000` | 59 ms |
| `nav/definitions_by_name/cold_index` / `warm_index` | 111 ms / 108 ms |
| `classify/5000_paths/attribute_rules/200` | 34 ms |
| `store/open/new_database` / `existing_database` | 1.8 ms / 0.44 ms |
| `store/read/list_file_reviews/3000` | 1.5 ms |
| `store/read/list_comments_all/1000` | 2.0 ms |
| `store/write/set_file_review_with_64KiB_snapshot` | 82 µs |
| `workspace/open/review_workspace_open/many-files` | 1.3 ms |
| `workspace/list/changes/committed_only/many-files` | 595 ms |
| `workspace/list/changes/branch_and_working_tree/many-files` | 1.20 s |
| `workspace/list/changes/committed_only/pathological` | 1.66 s |
| `workspace/list/changes/branch_and_working_tree/pathological` | 3.33 s |
| `workspace/list/repo_files/many-files` (5,103 files) | 30 ms |
| `workspace/load_focused_file/huge-file:src/medium.rs` (200 KiB) | 272 ms |
| `workspace/load_focused_file/pathological:gen/schema.generated.rs` (600 KiB) | 1.42 s |
| `workspace/load_focused_file/pathological:package-lock.json` | 7.6 ms |
| `workspace/load_focused_file/huge-file:src/oversize.rs` (over the cap, not read) | 91 µs |

## Gaps

- One platform and one machine, under load. Record again on a quiet machine before setting
  budgets from these numbers: `tools/bench/run.sh --out <DIR>`.
- "First" launches are not cold-cache launches; see README.md.
- Nothing here includes drawing to a real terminal, or GPU work per frame. Only the `gui-app`
  startup column includes the GPU.
- Hunk navigation is measured in the TUI only: the GUI has no keys for it.
- Image and Markdown preview (added to `main` just before this baseline) is not exercised.
