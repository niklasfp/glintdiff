# Benchmarks

GlintDiff has three layers of performance measurement. All of them are opt-in: none runs as
part of `cargo test` or in CI, and none needs anything beyond the Rust toolchain, `git` and a
POSIX shell. What `cargo test` does run is the unit tests of the benchmark crate and one smoke
test that builds the `small` fixture; the slower fixture checks are `#[ignore]`d
(`cargo test -p glintdiff-bench -- --ignored`).

| Layer | What it answers | Command |
| --- | --- | --- |
| Micro-benchmarks | How fast is one core function on one input? | `cargo bench -p glintdiff-bench` |
| End-to-end scenarios | How long does startup take, how responsive is each frontend, how much memory does it use? | `tools/bench/run.sh` |
| Large repositories | Does any of it get worse on `rust-lang/rust`, `llvm/llvm-project` and `dotnet/runtime`? | `tools/bench/large-repos.sh` |

The recorded baseline is [baseline-macos-arm64.md](baseline-macos-arm64.md).

## Micro-benchmarks

[`criterion`](https://crates.io/crates/criterion) targets in `crates/glintdiff-bench/benches/`.
They call `glintdiff-core` directly, run offline, and use the generated fixtures described
below.

| Target | Covers |
| --- | --- |
| `diff` | Up-front stats, content hashes, the full display diff (hunks, unified lines, side-by-side rows, word-level spans) with default options, ignored whitespace and full context, interdiffs, and word-level diff by line length |
| `ast` | Symbol outline, syntax tokenization, line identifiers, imports and changed symbols for Rust, TypeScript and Python at 16 KiB and just under the 256 KiB cap, plus one file over the cap |
| `nav` | Building and flattening the directory tree for 5,000 and 100,000 paths; go-to-definition with an empty and a filled symbol index |
| `blame` | Repo View's blame on the generated `history` fixture: the lines of a viewport window and the whole file |
| `history` | A page of the commit log, one file's history across renames and its dossier, on the generated `history` fixture |
| `refs` | Listing the branches and tags of the generated `refs` fixture, bounded ahead/behind counts of a divergence, a merged branch and one past the cap, and the first page of the commits a branch adds and of the 50,000 it builds on |
| `classify` | Parsing `.gitattributes`, and bucketing 5,000 paths with 0, 10 and 200 attribute rules |
| `description` | Preparing a pull request description for display (HTML removed, references and URLs linked) and parsing the result, at 1 KiB, 15 KiB and 122 KiB |
| `front_matter` | Finding and reading the front matter of a Markdown file into preview rows, YAML and TOML, at 2, 16 and 64 keys, and parsing a file with its block |
| `image_diff` | Comparing two versions of an image pixel by pixel at 640×480, 1920×1080 and 4000×3000 and with a changed size, and fitting a 4000×3000 difference image to a terminal pane |
| `markdown` | Reading a Markdown text with alerts, emoji shortcodes and written-out addresses: into the block model, and cut at its alerts for the desktop app, at about 1, 14 and 115 KiB |
| `store` | Opening a new and an existing review database, sessions, file and hunk review state, snapshots and comments in a store with 3,000 reviewed files and 1,000 comments; writing and reading back the diff stats of 3,000 files |
| `history` | Repo View's history on the generated `history` fixture (300 commits touching one file): a page of the commit log, one file's history and its dossier |
| `workspace` | Repository discovery, base resolution, `ReviewWorkspace::open`, listing changes and all files, and loading the focused file for every kind of fixture input. Listing changes is measured three ways: `rows/*` (the rows alone, no stats), `computed/*` (rows and the stats of every file, nothing stored: a first listing) and `changes/*` (`load_file_entries`, with the stats read back from the review database: every listing after the first) |

```bash
cargo bench -p glintdiff-bench                       # everything (about 30 minutes)
cargo bench -p glintdiff-bench --bench diff          # one target
cargo bench -p glintdiff-bench --bench diff -- huge  # benchmarks whose name contains "huge"
```

Compare against a saved state with criterion's baselines. They are stored under
`target/criterion` and are not committed.

```bash
cargo bench -p glintdiff-bench -- --save-baseline main   # on the code to compare against
cargo bench -p glintdiff-bench -- --baseline main        # on the changed code
```

Criterion prints the change and whether it is statistically significant for each benchmark.

## End-to-end scenarios

`tools/bench/run.sh` builds the release executables and runs `glintdiff-bench run`, which
starts one process per scenario so that every scenario has its own startup cost and its own
peak memory.

```bash
tools/bench/run.sh                                    # all fixtures, TUI and GUI
tools/bench/run.sh --no-gui                           # skip the GUI workspace build
tools/bench/run.sh -- --fixture many-files            # one fixture
tools/bench/run.sh -- --scenario startup --launches 10
tools/bench/run.sh --out /tmp/run -- --conditions "on battery, browser open"
```

Results go to a timestamped directory under `target/bench-results/` (or `--out`):
`results.json` is the machine-readable result, `summary.md` the same data as tables with the
slowest operations ranked. `glintdiff-bench summary <results.json>` prints those tables again
from a recorded result.

### The processes

`bench_tui` and `bench_gui` are bench targets without a harness. That keeps `cargo test` from
linking them (it links every example), while `clippy --all-targets` still checks them. A bare
`cargo bench` in either workspace starts them without a scenario; they then print what they
are and exit.

| Process | Frontend column | What it drives |
| --- | --- | --- |
| `glintdiff-bench core` | `core` | `glintdiff-core` only: the startup steps both frontends share, and the file watcher |
| `bench_tui` (bench target in `glintdiff-tui`) | `tui` | The real model, background worker and renderer, drawing into a `ratatui` `TestBackend` of 160x45 cells |
| `bench_gui` (bench target in `glintdiff-gui`) | `gui` | The real application state, key handler, background worker and view in a headless `rune::Runtime` at 1320x820, scale 2. Frames run the `poll` hook, the view, layout and paint-list building; nothing is rasterised |
| `glintdiff-gui --snap` | `gui-app` | The real desktop executable rendering one frame to a PNG, which is the only measurement that includes GPU setup and rasterisation. Rune has `--snap` only in a build with its `tooling` feature, so `run.sh` builds this one executable with `--features tooling` |

Every measured process runs with GlintDiff's built-in settings, so results do not depend on
who runs the benchmark: the runner points `GLINTDIFF_CONFIG` at a file that does not exist, and
the scenario processes build their state from the defaults. The configuration lookup still
happens and is timed (`config_load`), but it finds no file. A scenario process started by hand
without that variable reads the user's file for that one phase and then ignores it.

### Scenarios

| Scenario | Processes | What is recorded |
| --- | --- | --- |
| `startup` | `core`, `tui`, `gui`, `gui-app` | Start of `main` to first frame, by phase, over several launches |
| `interactions` | `tui`, `gui` | Frame times in both layouts; input-to-frame latency for opening the largest diff, scrolling by wheel and by cursor line, hunk navigation, layout, whitespace, context expansion, go to definition, "load anyway" on a file over the cap, file switching, navigator modes and folders, the whole-repository tree with source views, toggling the blame gutter and reading it to the end of the file, one file through time, the commits and branches of History with their filters, and Browse-at-Ref, in the desktop app a list of 500 comments, Hand off, the choice of what is shown and `]` from file to file, and the palette; memory at checkpoints |
| `session` | `tui`, `gui` | Three passes over up to 300 files, opening and scrolling each, with memory after every 100 files |
| `open-items`, `one-item` | `gui` | Five repositories opened one after another, each with its largest diff scrolled and its source looked at, then visited in turn three times, with memory after each step. In `open-items` all five stay in the strip, in `one-item` each is closed before the next one opens: the difference between the two is what the strip holds |
| `watch` | `core` | Starting the file watcher on the working tree, its memory, false reports while idle, and the time from a file being created to the watcher reporting it |

Startup phases:

- `core`: `config_load`, `theme_load`, `repo_open` (`git.rs`), `store_open` (`store.rs`),
  `gitattributes`, `resolve_context`, `ensure_session`, `list_changes`, `first_diff`,
  `first_syntax`. These are the public functions `ReviewWorkspace::open` and the frontends
  call, in the same order, timed one by one. The first diff is of the file the frontends open
  first (the first path of the first triage group that is not collapsed).
- `tui`: `config_load`, `theme_detect` (terminal background, colour depth and the user's
  themes; on macOS this can start a `defaults` process), `workspace_open`, `worker_spawn` (the
  worker is started and asked for the change list), `model_init` (themes and the model,
  without the list), `assistant_load`, `watcher_start`, `first_frame`: the calls `run_tui`
  makes, in its order (plus `preview_init`, the preview set-up after the model is built).
- `gui`: `config_load`, `theme_load`, `state_init` (repository, worker start and the request
  for the change list, watcher; nothing is waited for), `runtime_new`, `first_frame`.
- `tui` and `gui`, after the first frame: `changes_listed` (until the change list is on
  screen) and `file_and_stats` (from then until the first file and the line counts of every
  row are on screen). Startup ends at `first_frame`: these two are not part of the startup
  time in the table, they say how long the rest takes to arrive. The recorded baseline was
  taken when the first frame still waited for the change list, so its startup times include
  the listing; compare `first_frame + changes_listed` with them to compare like with like.

### Reading the numbers

- **First and warm.** Startup is launched `--launches` times (6 by default). "First" is the
  first launch: there is no review database yet, so it includes creating and migrating it,
  and computing the diff stats of every changed file, which later launches read back from
  that database.
  "Warm" is the median of the launches after it. "First" is not a cold-cache number: the
  operating system's file cache is whatever it was, and within one run the `core` process has
  already read the repository before the `tui`, `gui` and `gui-app` processes start. For a
  cold-cache number, clear the cache and start that one process by hand, for example
  `sudo purge && cargo bench -p glintdiff-tui --bench bench_tui -- --repo <FIXTURE> --base main
  --scenario startup` (build it once before the `purge`); it prints its phases as one JSON
  line.
- **In process and wall.** "In process" runs from the first line of `main` to the first frame.
  "Wall" is measured by the runner from spawning the process to its exit and adds loading the
  executable and argument parsing; the process exits without tearing the application down.
  `gui-app` reports nothing itself, so it has wall time only, and that includes PNG encoding
  and the `time` wrapper used to read its peak memory. Its executable is built with Rune's
  `tooling` feature and is therefore not byte-identical to a shipped build.
- **`frame:`** rows redraw a view that did not change. For the GUI, `frame:idle_*` is a frame
  with nothing invalidated and `frame:rebuild_*` re-runs the view and lays the tree out again,
  which is what any state change costs.
- **`ui:`** rows run from an input to the next frame being built: the time the UI thread is
  busy and cannot respond to anything else. Repository work runs on a background worker in
  both frontends, so for an input that starts such work this is not the time until the
  result is visible; `settled:` is. Both frontends build only the rows in view, so a frame
  costs what is on screen; what grows with the file is `ui:apply_file_loaded`, where the
  GUI builds the row model of the file that arrived and the list takes its row keys.
- **`settled:`** rows run from the input until the result of the background work it started
  is on screen. There is one only when the result was not in the frame that followed the
  input. `ui:apply_*` rows are the UI-thread part of that: applying a worker result and
  drawing it.
  - TUI: the real event loop polls the worker every 50 ms, so the latency a user sees is up
    to 50 ms more than `settled:`.
  - GUI: the worker wakes the window when it has answered, and the frame that follows an
    input waits up to 4 ms for the answer (`SAME_FRAME_WAIT`). A load that is answered in
    that time has no `settled:` row: its `ui:` row is the time to the result. A slower one
    costs a frame with the previous content first, then the frame with the result.
- **Percentiles** are nearest-rank, so p95 and p99 are values that were measured. With few
  samples p99 equals the maximum; the `n` column says how many there were.
- **Memory** is resident set size. `RSS` at a checkpoint is read with `ps`. The peak of a
  whole process is read differently per platform, because asking the system directly needs
  either `unsafe` or a dependency the benchmarks must not bring in:
  - Linux: the process reads `VmHWM` from `/proc/self/status`, so every checkpoint also has a
    `Peak` so far.
  - macOS: the runner starts the process through `/usr/bin/time -l`, which reports the peak
    when the process ends. Checkpoints show `n/a` for `Peak`. Startup is timed with launches
    started directly, plus one more launch through the time tool for the peak alone, so the
    tool's own few milliseconds are in no timing.
  - Elsewhere there is no peak.
  `gui-app` reports nothing itself, so all its launches go through the time tool.
- Loops that could run away on a pathological input stop after 20 seconds and say so under
  "Notes"; a whole process is stopped after `--timeout` seconds (30 minutes by default) and
  listed under "Not measured".

### Comparing two runs

```bash
target/release/glintdiff-bench compare baseline/results.json new/results.json
target/release/glintdiff-bench compare docs/benchmarks/baseline-macos-arm64.json new/results.json --threshold 25
```

The comparison lists every measurement present in both runs with its change and marks the
ones that moved by more than the threshold (10% by default). Timings move by several percent
between identical runs, more on a busy machine, so compare runs taken under the same
conditions and treat small changes as noise.

## Fixtures

Generated, deterministic (fixed seeds, fixed commit dates) and built with the `git` command
line, with no network access. `glintdiff-bench fixtures --out <DIR>` builds them on their own.

| Fixture | Contents |
| --- | --- |
| `small` | 12 small files, 4 changed, plus uncommitted and untracked work. The startup floor |
| `huge-file` | A 1.5 MiB file with tens of thousands of changed lines; a 3 MiB file over the 2 MiB load cap; a 200 KiB file that is still syntax highlighted; a 1.5 MiB file with five small edits |
| `many-files` | 5,000 files, 3,000 changed: 2,400 modified, 300 added, 200 deleted, 100 renamed |
| `pathological` | 1.5 MiB of minified JavaScript on one line; a bundle with 25,000-byte lines; 300 lines of 1,900 bytes each; a 600 KiB generated file; `Cargo.lock` and `package-lock.json`; changed, added and deleted binary files, one over the load cap |
| `history` | 300 commits that touch one file of about 1,400 lines, for the `history` and `blame` targets and the frontends' blame step, plus one committed change to it on `bench/changes`. Built on request (`--fixture history`), not measured by the end-to-end runner |
| `refs` | Branches for the `refs` target on a 50,000-commit shared history: a divergence, a branch that merged the base in, and one 1,050 commits past the ahead/behind cap, with an annotated and a lightweight tag. Built on request (`--fixture refs`), not measured by the end-to-end runner |

Every fixture has a base commit on `main` and its changes committed on `bench/changes`;
`history`, which is built on request, keeps its 300 commits of one file under them. They
are kept in `$GLINTDIFF_BENCH_FIXTURES`, or `glintdiff-bench-fixtures` in the system temp
directory, and reused; delete that directory to rebuild them. The text fixtures the `diff` and
`ast` targets use are the same generators without a repository.

GlintDiff stores review state in the repository it opens (`.git/glintdiff.db`). For the
benchmarks that is always a generated or cached scratch repository. The runner deletes that
database before the first launch of each startup measurement, and the `watch` scenario
creates and removes one scratch file in the working tree; both happen only in repositories
the benchmarks own. The runner refuses a `--repo` that is the GlintDiff repository itself or
one of its worktrees, whose review database is shared. The scenario processes (`bench_tui`,
`bench_gui`, `glintdiff-bench core`) do not check, so do not point them at it by hand.

Fixtures are built with the user's global and system Git configuration switched off, so a
global ignore file, hooks or signing settings cannot change what ends up in them.

## Large repositories

```bash
tools/bench/large-repos.sh                  # all three, TUI and GUI
tools/bench/large-repos.sh --only rust      # one repository
tools/bench/large-repos.sh --fetch-only     # download and check out, measure nothing
```

| Repository | Base (older release) | Head (newer release) |
| --- | --- | --- |
| `rust-lang/rust` | `1.80.0` (`0514789`) | `1.90.0` (`1159e78`) |
| `llvm/llvm-project` | `llvmorg-19.1.0` (`a4bf6cd`) | `llvmorg-21.1.0` (`3623fe6`) |
| `dotnet/runtime` | `v8.0.0` (`5535e31`) | `v9.0.0` (`9d5a6a9`) |

The script pins the full commit ids. It fetches only those two commits of each repository, at
depth 1, into `$GLINTDIFF_BENCH_CACHE` (default `~/.cache/glintdiff-bench/repos`), checks out
the newer one, and appends one line to three source files. The cache takes about 4 GiB (rust
0.4, llvm 2.4, runtime 1.1). The first run refuses to start with less than 8 GiB free, and the
script never puts the cache inside the workspace. Delete the cache directory to get the space
back.

Each repository is measured twice:

- `<name>`: uncommitted changes only (the three edited files). A small change in a large
  repository: startup, browsing the whole file tree, viewing source, file watching.
- `<name>-releases`: the older release as base, committed changes only. A release-to-release
  change set of tens of thousands of files.

The release-to-release change sets take minutes to open, so their startup is launched once
(`launches=1` in the repository spec; on macOS one more launch measures peak memory) and the
whole run takes two to three hours.

To measure any other repository, pass it to the runner: `tools/bench/run.sh -- --no-fixtures
--repo mine=/path/to/repo,base=main`. A spec is `LABEL=PATH` followed by any of `,base=<REF>`,
`,mode=branch|committed|uncommitted`, `,launches=<N>`, `,description=<TEXT>` and `,owned`.
Without `,owned` the runner neither deletes that repository's review database nor creates a
file in it. Opening a repository with GlintDiff creates its review database
(`.git/glintdiff.db`) if there is none, as the application itself does.

## Recording a baseline

1. Close what you can, plug in, and wait for the machine to be idle (`uptime` shows the load).
2. `tools/bench/run.sh --out <DIR> -- --conditions "<what was running>"` (about an hour).
3. `tools/bench/large-repos.sh --out <DIR-LARGE> -- --conditions "<what was running>"`.
4. `cargo bench -p glintdiff-bench -- --save-baseline <name>`.
5. Copy the two `results.json` files next to the report in this directory
   (`baseline-<platform>.json` and `baseline-<platform>-large-repos.json`) and summarise the
   worst offenders in `baseline-<platform>.md`.

## What is not measured

- Writing a frame to a real terminal, and terminal input latency. The TUI numbers end when the
  frame is in the off-screen buffer.
- GPU rasterisation per frame. Only the `gui-app` startup row includes the GPU.
- The assistant, provider sync and publishing: they talk to external services.
- Image and Markdown preview. The TUI scenarios run without a terminal image protocol, and no
  scenario switches a file to its rendered preview.
- Linux and Windows. The harness builds there, but only macOS on Apple silicon has a baseline.
