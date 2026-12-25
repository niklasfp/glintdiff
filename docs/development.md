# Development

How the repository is laid out and how to build, package and document GlintDiff. The rules a
change has to follow (core invariants, [parity for core review workflows](../AGENTS.md#frontend-parity), commits, labels, the commands CI runs)
live in [AGENTS.md](../AGENTS.md), for people and coding agents alike; this page does not
repeat them.

- [Workspace layout](#workspace-layout)
- [Architecture](#architecture)
- [Build, lint and test](#build-lint-and-test)
- [Headless rendering](#headless-rendering)
- [Screenshots and the hero image](#screenshots-and-the-hero-image)
- [Packaging the macOS app bundle](#packaging-the-macos-app-bundle)
- [Benchmarks](#benchmarks)
- [Trying the MCP tools by hand](#trying-the-mcp-tools-by-hand)

## Workspace layout

GlintDiff uses two Cargo workspaces so the pre-release Anomaly Rune GPU stack, pinned to one Git commit, stays isolated from `glintdiff` CLI/TUI builds:

```text
glintdiff/
├── Cargo.toml                   # Root workspace (Rust 2024, excludes crates/glintdiff-gui)
├── crates/
│   ├── glintdiff-core/          # Pure-Rust gix, gix-imara-diff, tree-sitter AST/syntax, triage, WAL SQLite, export, watch, provider traits, the background worker both frontends load through
│   ├── glintdiff-tui/           # ratatui 0.30 + crossterm MVU UI, TestBackend test suite
│   ├── glintdiff-mcp/           # Stdio JSON-RPC MCP server for coding-agent review handoff
│   ├── glintdiff-cli/           # `glintdiff` binary (TUI + summary/export/sync/autolink/issue/mcp subcommands)
│   ├── glintdiff-bench/         # Opt-in benchmarks: fixtures, criterion targets, end-to-end runner (never run by `cargo test`)
│   └── glintdiff-gui/           # Excluded Rune workspace (`rune` + `rune-kit` syntax) -> `glintdiff-gui`
├── assets/                      # README hero (`hero.png` and `hero-light.png`, drawn from `hero.html`), GitHub social preview (`social-preview.png`, 1280×640), app icon (`glintdiff-icon.{svg,png,ico}`, and `glintdiff-icon-light.svg` for the light hero), and the screenshots of the README and the docs (`screenshots/`)
├── docs/
│   ├── benchmarks/              # How to run the benchmarks, and the recorded baseline
│   └── *.md                     # User documentation (features, keybindings, command line, configuration, …) and this page
├── packaging/
│   ├── linux/                   # Desktop entry (`glintdiff-gui.desktop`) shipped in the Linux GUI release archive
│   ├── macos/                   # `package.sh` + `Info.plist` build `GlintDiff.app` and its release zip; `install.sh` installs that zip on an Apple silicon Mac
│   └── windows/                 # `resources.rs`: icon + version resource script shared by the `glintdiff-cli` and `glintdiff-gui` build scripts
├── tools/
│   ├── bench/                   # Shell scripts that build and run the end-to-end and large-repository benchmarks
│   ├── mcp-inspector/           # Optional Aspire AppHost: MCP Inspector on `glintdiff mcp` (outside both Cargo workspaces)
│   └── screenshots/             # `render.sh`: renders the screenshots, the hero and the social preview; `svg-png.sh`: a terminal frame as a PNG
└── .github/workflows/           # SHA-pinned CI (`ci.yml`: Linux per push and pull request, every platform nightly) and tag-triggered cross-platform releases (`release.yml`)
```

[AGENTS.md](../AGENTS.md#workspace-layout) describes every crate module by module.

## Architecture

`glintdiff-core` is the whole engine; the two frontends draw it and take input.

```text
.git (objects, refs, index, worktrees) + working tree
  │
  ▼
glintdiff-core ── git + diff, classify + ast, store, watch, providers, assistant
  │
  ├── glintdiff       TUI (ratatui + crossterm) and CLI, MCP server
  └── glintdiff-gui   desktop app (Anomaly Rune)
```

`git + diff` reads objects through `gix` and computes hunks; `classify + ast` groups files and
extracts symbols; `store` is the review database; `watch` is the reload banner; `providers` and
`assistant` are the modules described below.

### Diff target and base

A review is a pair of revisions plus the working tree, chosen by one of six `DiffTarget`
variants:

| Target | Range |
| --- | --- |
| `Branch + Working Tree` (default) | `merge-base(base, HEAD) -> working tree`, including staged, unstaged and non-ignored untracked files |
| `Committed Only` | `merge-base(base, HEAD) -> HEAD` |
| `Uncommitted Only` | `HEAD -> working tree` |
| `Single Commit` | `parent(rev) -> rev` |
| `Since Last Review Pass` | the working tree against the last-reviewed snapshot of each file, and against the merge-base for a file with no snapshot yet |
| `Range` | `merge-base(base, head) -> head` between two revisions, read from the object database only (a pull request); or a part of it, `RangePart`: the head last reviewed `-> head`, or one commit |

When the checked-out branch is the base branch itself, `Branch + Working Tree` and
`Since Last Review Pass` fall back to `HEAD -> working tree`. In the modes that include the
working tree, the new side of a file is what is on disk, never the index or `HEAD`.

The base comes from `--base` when it is given, which must resolve or the run fails. Otherwise
the cascade is: the base saved with the session, the base the pull request host reports and
`origin/<base>`, `origin/HEAD`, then `main`, `master`, `origin/main` and `origin/master`; if
none of them resolves, `HEAD`.

### Review state and hunk identity

A file and each of its hunks are marked separately as `Unreviewed`, `Reviewed`, `Flagged` or
`Question`; `Stale` is derived. A hunk is identified by
`sha256(path, normalized removed lines, normalized added lines)`, so line numbers do not count:
after a follow-up edit or a new commit, untouched files and hunks stay reviewed and only the
hunks whose changed lines differ become stale. A submodule pointer row is hashed from its path
and the two commit ids, with an input no file hash can produce.

For a range the store also keeps the heads it was reviewed at and what each was compared with
(`reviewed_heads`), which is what "since your last review" starts from (`review_scope.rs`). A
range has two commits, so every version of a file has a blob id, and its marks go by those: a
file's record says that its whole change up to one version was reviewed. A mark in a part moves
the record on when the file was reviewed at the part's start; otherwise it holds only for what
was shown. `range_marks.rs` has the rules and `range_marks` (the table) what the older
`file_reviews` row cannot say. When the base's version changed, a clean three-way merge has to
give the version there is now.

Each reviewed file also stores the blob it was reviewed at, which is what
`Since Last Review Pass` diffs the working tree against. Review state belongs to a session: a
branch name, or `PR #<n> (<remote>)` for a pull request, which no branch can be called.

### Triage

Files are grouped deterministically by `classify.rs`, in this order: `Stale / Flagged` (only
when non-empty, and also holding files with addressed comments), `Source`, `Tests`,
`Config & Build`, `Docs`, and
`Generated / Lockfiles / Binary` (collapsed by default). `.gitattributes` rules
(`linguist-generated`, `linguist-vendored`, `linguist-documentation`, `binary`) override the
built-in patterns. Both frontends can switch between the groups, a directory tree and a flat
list, and filter to unreviewed, flagged or stale files.

### Reading and input

Both apps have three panes: a list on the left, the diff or source view in the middle, and a
collapsible side panel. In the TUI the side panel has `Comments`, `AST Symbols`, `PR & Jira` and
`AI`; it opens on `Comments`, and `1`–`4` show a tab by its place in that order. The desktop app
puts two tabs above the panes: Overview (`1`, one page about the review as a whole, with what the
TUI has in `PR & Jira`) and Code, whose list on the left has three sides: Changed (`2`), Commits
(`3`) and All files (`4`), each with the symbols of the file in the pane in the Outline below the
list. Its strip on the left holds the open work, of which only the review on screen is loaded
([Features](features.md#the-window-of-the-desktop-app)).
The TUI shows side-by-side from 120 columns wide by default and collapses to unified below that
(`[diff] side_by_side_min_cols` changes the threshold, `s` switches); the desktop app starts in
Split and `s` toggles it.

The keymap is Vim-native in both (`j` / `k`, `g` / `G`, `Ctrl-d` / `Ctrl-u`, `/`, `r`, `?`), with
a command palette in the desktop app. Everything that can grow with the repository is kept
`O(viewport)`: file stats are computed up front, hunks and syntax highlighting when a file is
focused, and a list builds only the rows in view.

### Storage, worktrees and reloading

All state is in `.git/glintdiff.db`, found through the Git common dir, in WAL mode with a busy
timeout, so the TUI, the desktop app, the MCP server and every linked worktree share one review
at the same time. The tables are `meta` (schema version), `review_sessions`, `file_reviews`,
`hunk_reviews`, `review_comments`, `comment_replies`, `comment_proposals`, `assistant_messages`,
`assistant_code_messages`, `pr_cache`, `issues`, `issue_cache`, `autolinks`, `host_autolinks`,
`host_autolink_reads`, `session_issue_pins` and `diff_stat_cache`; the
migration in `store.rs` is the source of truth for their columns.

Fetched issue details live in `issues`, keyed by the issue's id (tracker, host, scope, key) with
its display key (`#37`, `PROJ-1234`) indexed beside it; the provider-neutral model they follow is
`glintdiff-core::issues`. Schema version 5 added the table and copied every `issue_cache` row
into it: a row is attributed from its address and provider (a GitHub row without an address gets
the host the repository is known to use, else `github.com`), its state is uncategorized until it
is fetched again, and a row that cannot be attributed is kept under its display key.
`issue_cache` stays and is still written, because an older version may use the same database at
the same time; a row it writes there later is read at once when it is the fresher one, and copied
on the next open. `session_issue_pins`
gained nullable `tracker`, `host` and `scope`, noted when the pinned issue is cached, and
`noted_key`, the key they were noted for: they hold only while it equals `issue_key`, since an
older version that pins again changes the key alone. A pin is still resolved by its key.

Schema version 6 added `assistant_code_messages`, the conversation of the assistant's Code Mode.
It is a table of its own, not a mode column in `assistant_messages`, so a version that knows only
Ask never shows a Code Mode message.

Comments are anchored to a branch, a file, a hunk, a line or a line range, and move through
`Open -> Addressed -> Resolved`. Agents may reply and mark a comment addressed; only the
reviewer resolves one. A comment's label is stored in `label` and whether it blocks in
`blocking`, apart from its body. Schema version 2 added both columns to `review_comments` and
`comment_proposals` and filled them from the older `tag` column (`blocking` where `tag` is
`blocker`). `tag` stays and is still written (the label, or `change` for a label other than the
four system ones) because an older GlintDiff may use the same database at the same time; a row
such a version writes has no `label` or `blocking` and reads with `tag` and that label's
default.

A debounced watcher on the working tree and the refs never reloads anything by itself: it shows
a banner, and `r` reloads while the reading position and any draft stay where they are. Until then
the file on screen is the version that was read, also when a comment, a mark or a switch of view
loads it again (`shown_file`).

### Pull requests without a checkout

`--pr` (or the in-app prompt) reviews a pull request without touching the working tree. The
lookup is followed by one guarded `git fetch` of `refs/pull/<n>/head` and the base commit into
`refs/glintdiff/pr/<remote>/<n>/{head,base}`; everything else reads the object database through
`DiffTarget::Range`. The base is the one the host reports (for a merged pull request, the base
from before the merge), and `--base` overrides it. Refs not opened for 30 days are pruned; the
review state is kept.

### Providers and the assistant

`PullRequestProvider` and `IssueTrackerProvider` normalize GitHub and Atlassian results into
typed values cached in the database. GitHub uses `gh` or the REST API by default, with the
GitHub MCP server as an option; Atlassian uses its MCP server by default with Jira Cloud/Data
Center REST as the fallback. Reads are automatic; publishing a review or replying to a thread
happens only after the reviewer confirms it.

One review tool registry in `assistant/tools.rs` is what an assistant can see and do, whether it
is an API backend, Claude Code, any ACP agent, or the `glintdiff mcp` server. Agents are started
in a private directory, never in the repository under review, and reach the review only through
those tools.

## Build, lint and test

The commands are listed once, in [AGENTS.md](../AGENTS.md#commands--verification): `cargo fmt`,
`cargo clippy` and `cargo test` for the root workspace, and the same three with
`--manifest-path crates/glintdiff-gui/Cargo.toml` for the desktop workspace. CI runs exactly
those, with `--locked`. Debug builds and tests in both workspaces build dependencies with
optimisations on and with line tables only, while GlintDiff's own crates stay unoptimised: the
tests run several times faster, and an edit to our crates rebuilds a little faster than it would
with full debug information ([the dev profile](../AGENTS.md#commands--verification) says how).
CI's desktop job builds without debug information, switched off through the job's environment in
`ci.yml` so that the workspace fits on the runner's disk; local builds keep their line tables.
The [core invariants](../AGENTS.md#core-invariants-do-not-break) are the properties no change
may break.

To try an optimised build after a small edit, use the `local-release` profile.
`--release` does not compile incrementally, so a one-file change rebuilds the whole crate.
The desktop command is:

```bash
cargo build --profile local-release --locked --manifest-path crates/glintdiff-gui/Cargo.toml
```

The binary is `crates/glintdiff-gui/target/local-release/glintdiff-gui`. The same profile in the
root workspace (`cargo build --profile local-release --locked --bin glintdiff`) writes
`target/local-release/glintdiff`. Shipped releases and CI still build with `--release`. The
profile's settings are next to the other commands in
[AGENTS.md](../AGENTS.md#commands--verification).

### What CI runs when

`ci.yml` has one job per workspace. A Windows minute is billed twice and a macOS minute ten
times, so those two platforms run once a night and on request, not on every push:

| Trigger | Platforms | Jobs |
| --- | --- | --- |
| Pull request (not a draft) | Linux | the workspaces the pull request touches |
| Push to `main` | Linux | the workspaces the pushed commits touch |
| Nightly, 02:17 UTC, the head of `main` | Linux, Windows and macOS | the workspaces touched since the last nightly, both after one that failed, none when `main` has not changed since |
| Started by hand, any branch | the same three | both workspaces, whatever the branch changes |

To see a branch pass on Windows and macOS before it is merged, start the workflow by hand for
that branch, then pick the run it started:

```bash
gh workflow run ci.yml --ref <branch>
gh run watch
```

That run uses the `ci.yml` of the branch. It is for a change whose result can differ by
platform (fonts and what text measures, paths, child processes), not for every pull request.

A nightly that fails opens the issue "Nightly CI is failing on main", labelled `bug` and `ci`,
with the jobs that failed, the run, and the commits since the last green nightly. Every further
failing nightly adds a comment to it, and the first green one closes it. Until then each
nightly runs both workspaces, whatever the commits since the failure touch.

While `main` stays where a nightly left it, the next nights end within seconds, also after a
failure: the issue stays open. To build that commit again, run the jobs of the nightly that
failed again ("Re-run failed jobs", or "Re-run all jobs", on its page); a green result closes
the issue, unless a later nightly has built another commit in the meantime. After a fix has
been merged there is no need to wait for the night:

```bash
gh workflow run ci.yml --ref main -f nightly=true
```

does what the nightly does, including the report. The same switch works for any branch, which
then gets an issue of its own.

The macOS and Windows jobs restore build caches. GitHub drops a cache that nothing has read for
seven days, and the least recently read ones first when the repository's caches exceed 10 GB, so
a nightly can find its cache gone: after a week without a change to a workspace, or after a busy
day of pull requests. It then builds the dependencies again (the desktop job on Windows took 22
minutes that way, against 11 with a cache), which the jobs' limits allow for. The nightly's
desktop job keeps an entry of its own (`key: no-debuginfo-nightly`), because only it builds the
release archive into the same target directory and a restored cache is never saved again: under
the key a push to `main` uses, a push that misses after a manifest change would save an entry
without `target/release` and every night after it would be cold. Those entries are large —
1.65 GB on Windows, 1.40 GB on Linux, 1.24 GB on macOS, each holding the dev artifacts of the
push entry as well as the release build — and the repository's caches already exceed the 10 GB
that are kept. An entry that is used once a day is among the first to go, so cold nights are
likely; the longer nightly limit below is what makes them pass. A run started by hand without
the nightly switch still restores the plain key, whose Windows and macOS entries nothing
refreshes any more: after a week such a run is cold on Windows and macOS, and so is the first one
of a branch. Its desktop job may take 60 minutes: building takes about 23 of them on a cold
Windows and the tests up to 22 more, and a job stopped by its limit saves no cache for the next
run.

A pull request and a push allow the desktop job 40 minutes and the root-workspace job 20: with no
cache the desktop job builds for about 13 minutes on Linux and tests for up to 17 more. A nightly and a run started by hand allow the root-workspace job 45: with no cache it took 23 on
Windows, 11 on macOS and 9 on Linux, and a nightly also builds a release on the last two. A
nightly allows the desktop job 75: the release build has nothing to reuse in two cases — the
first night, when no cache entry exists yet, and after the entry has been evicted or a new Rust
release has changed the cache key (the toolchain is part of it).
A change to a `Cargo.toml` or a `Cargo.lock` does not make a night cold: rust-cache restores
the previous entry through its key prefix and saves a new one afterwards. A warm night still
compiles the crates that carry the nightly version and everything above them, because that
version changes from night to night.

### Nightly build artifacts

A nightly also keeps what it built: at the end of each job that ran, one archive per platform,
laid out and named like a release archive, kept for two days. They are on the run's page under
*Artifacts*, which needs a GitHub login like the run itself. A pull request and a push build no
release binary and upload nothing; only the scheduled night and a run started by hand as a
nightly (`gh workflow run ci.yml --ref main -f nightly=true`) produce them, and only for the
workspaces that night builds. A night that finds a workspace unchanged attaches only the other's
archive, and a night on an unchanged `main` attaches nothing: the archives of a run are the ones
to download, and after a quiet week there are none.

The [nightly runs of `main`](https://github.com/niklasfp/glintdiff/actions/workflows/ci.yml?query=event%3Aschedule+branch%3Amain)
are listed newest first; open the newest run that has *Artifacts* at the bottom of its page.

| Platform | Terminal UI, CLI and MCP server | Desktop app |
| --- | --- | --- |
| Linux x86_64 | `glintdiff-<version>-x86_64-unknown-linux-gnu.tar.gz` | `glintdiff-gui-<version>-x86_64-unknown-linux-gnu.tar.gz` |
| macOS arm64 | `glintdiff-<version>-aarch64-apple-darwin.tar.gz` | `glintdiff-gui-<version>-aarch64-apple-darwin.zip` (`GlintDiff.app`) |
| Windows x86_64 | — | `glintdiff-gui-<version>-x86_64-pc-windows-msvc.zip` |

On Windows the root workspace is checked and tested, and nothing more: a release build of
`glintdiff.exe` takes about 12 minutes there on a cold night, and a fully cold night is the likely
one (see the cache note above). Windows therefore gets the desktop archive only; the terminal
archive for Windows is still built by a release.

`<version>` is `<cargo version>-nightly.<yyyymmdd>.<short sha>`: the version in `Cargo.toml`, the
UTC date of the commit the run built and the first seven characters of that commit. So
`glintdiff --version` and `glintdiff-gui --version` (which adds the sha in parentheses, as a
release build does) report exactly what the file name says, and every archive of one night names
the same commit, also when a failed job is run again on a later day. The archives hold what a
release archive holds: the executable, `LICENSE`, `README.md` and `docs/`, and for the Linux
desktop app also the desktop entry and icons under `share/`. They are built with `--release`,
the profile a release archive is built with, so a backtrace in a crash report from one of these
builds has function names; each is built after the job's own tests, in the same job, checkout,
toolchain and cache, so a nightly costs one release build per platform and no extra runner. Only
the desktop job's release build is kept in a cache (its nightly entry, above); the root-workspace
job has no entry of its own and reuses whatever its shared one holds, so its terminal archive is
cold whenever that entry was not written by a night.

A night's archives come to about 130 MB, and two days of them to about 260 MB of artifact
storage.

Each artifact carries a `SHA256SUMS.txt` next to the archive; check it with
`sha256sum -c SHA256SUMS.txt` (`shasum -a 256 -c SHA256SUMS.txt` where `sha256sum` is missing).

A nightly build is not signed: the macOS bundle is signed ad hoc and not notarized, and the
Windows executable carries no Authenticode signature, so macOS refuses the first start of the
downloaded app and Windows shows SmartScreen; the ways through are the same as for a release
([install.md](install.md#first-run-on-macos), [install.md](install.md#release-archives)). The Linux
archives are not affected. These archives are for trying the commit a report was written
against; [install.md](install.md) says how to install GlintDiff.

The nightly builds the host target of each runner and no other: the Linux arm64 archive a release
has would need a second target built on a runner that has it, which is not part of a nightly.

## Headless rendering

Both apps render named scenes without a terminal or a window, for visual checks and for the
documentation. `--list-scenes` prints the scene names of each; the commands are in
[AGENTS.md](../AGENTS.md#commands--verification). `glintdiff-gui` does it through Rune's
headless screenshot tooling (`--snap` / `--scene`), which a build has only with
`--features tooling`, the terminal UI through the `snap_tui` example, which writes an SVG.

A terminal frame becomes a PNG in one way, for a pull request and for the README alike:

```bash
tools/screenshots/svg-png.sh frame.svg frame.png
```

The SVG is written at its final size (twice the nominal one, 16 by 36 pixels per cell), with
backgrounds and the box and block characters the terminal UI draws (straight lines, corners,
tees, the scrollbar blocks and shades) as rectangles on whole pixels, so lines join and a
background has no seams whatever draws it. Everything else is text and comes from a font:
Menlo, which every Mac has, and DejaVu Sans Mono or the system's monospace font elsewhere, so
the letters are those of the machine that converts. The script uses `sips` on macOS and
`rsvg-convert` (librsvg) elsewhere; with the same `snap_tui` arguments on one machine, the
`snap-ui` skill and `render.sh` give the same image.

## Crash reports

The crash guard (`glintdiff-core::crash`) has no switch or environment variable that makes an app panic. Its hook is tested end to end in `crates/glintdiff-core/tests/crash_hook.rs`, which runs its own test binary again as a child that installs the hook and panics (or catches panics and quits normally), with `HOME`, the user name and the crash folder pointed at a scratch directory. Both apps have `crash-notice` and `crash-report` scenes with a made-up report (`crash::scene_notice`), and the desktop app a `preview-failed` scene, whose preview really panics (the message on stderr is expected). To see a real report by hand, run a build you changed to panic with `HOME` and `XDG_STATE_HOME` set to a scratch directory, so the report never lands in your own state folder. A headless render (`--snap`, `--scene`) installs no hook.

## Screenshots and the hero image

The screenshots under `assets/screenshots/`, the README hero (`assets/hero.png` and
`assets/hero-light.png`, 1600×900) and the GitHub social preview (`assets/social-preview.png`, 1280×640) are rendered, not captured by
hand. One command redraws the screenshots, and the same command with `--hero` redraws the hero
and the social preview:

```bash
tools/screenshots/render.sh
tools/screenshots/render.sh --hero
```

- **The demo repository.** `snap_tui --demo-repo <DIR>` builds a small repository in a new
  directory: a feature branch with changed files in Rust, TypeScript and Python, a Markdown
  page with front matter, an image, reviewed files, a hunk that went stale after a follow-up
  commit, review comments with an agent reply, and a cached pull request with its issues. Its
  content is fixed text in `crates/glintdiff-tui/examples/support/demo_repo.rs`, so every run
  gives the same repository. The script builds it in a temporary directory and removes it
  afterwards; the scenes never read this repository's own review database.
- **The screenshots** are headless scenes of that repository: the terminal frames at 156×40
  cells, the desktop windows at 1320×820 and scale 2. To add one, add a line to the script.
- **The hero and the social preview** are one page, `assets/hero.html`: the app icon
  (`assets/glintdiff-icon.svg`), the name, and two of the screenshots, laid out for the window
  size it is drawn at, from the screenshots already in `assets/screenshots/`. The page draws
  the dark hero and the social preview; with `#light` in its URL it draws the light hero, with
  the icon for light backgrounds (`assets/glintdiff-icon-light.svg`). The README shows the light
  hero to readers in light mode (`<picture>`). A new social preview has to be uploaded by hand
  under the repository's Settings → Social preview.
- **What it needs.** cargo, git and what `svg-png.sh` needs for the terminal frames (see
  [Headless rendering](#headless-rendering)). `--hero` needs a Chromium-based browser (Chrome,
  Chromium or Edge) for its headless mode instead. Set `CHROME` to the executable when the
  script does not find one. Nothing here runs in `cargo test` or CI.

When the images have to be redrawn is a rule in [AGENTS.md](../AGENTS.md#documentation).


## Packaging the macOS app bundle

On a Mac, one command builds the release `glintdiff-gui` and wraps it in the bundle a release ships:

```bash
packaging/macos/package.sh
# dist/GlintDiff.app
# dist/glintdiff-gui-v<version>-aarch64-apple-darwin.zip
```

The bundle gets its `Info.plist` from the template `packaging/macos/Info.plist` and its `AppIcon.icns` rendered from `assets/glintdiff-icon.svg`. What the script needs and what it checks before it succeeds is listed under Packaging in [AGENTS.md](../AGENTS.md#workspace-layout). Try the result with `open dist/GlintDiff.app`.

The release workflow runs the same script. To test all release packaging without cutting a tag, run the workflow by hand, which is a dry run (Release workflow in [AGENTS.md](../AGENTS.md#workspace-layout)):

```bash
gh workflow run release.yml --ref <branch>
# Stamp a version other than the one in Cargo.toml, as a prerelease tag would
gh workflow run release.yml --ref <branch> -f version=0.1.0-rc.1
```

### Signed release manifests (`latest.json`)

The `assets` job in `.github/workflows/release.yml` builds and strictly verifies an Ed25519-signed canonical `schema: 1` `latest.json` manifest (wire-compatible with `rune-update` and `glintdiff-core::updates`):

- **Key generation:** run `glintdiff update keygen` to print a fresh base64 32-byte seed (`GLINTDIFF_UPDATE_SIGNING_KEY`, stored as a GitHub Actions repository secret) and verifying key (`GLINTDIFF_UPDATE_PUBLIC_KEYS`, stored as a GitHub Actions repository variable and/or embedded in `crates/glintdiff-core/src/updates/trust.rs`).
- **Key rotation:** list both the retiring and new base64 public keys in `GLINTDIFF_UPDATE_PUBLIC_KEYS` (comma-separated) for at least one release cycle before switching `GLINTDIFF_UPDATE_SIGNING_KEY` and retiring the old key.
- **Embedded keys:** a run fails when a shipped binary does not embed every key of `GLINTDIFF_UPDATE_PUBLIC_KEYS` (`packaging/check-update-keys.sh`; Release workflow and Packaging in [AGENTS.md](../AGENTS.md#workspace-layout)). A dry run without the variable skips that check.
- **Dry runs:** `workflow_dispatch` runs without `GLINTDIFF_UPDATE_SIGNING_KEY` configured automatically use an ephemeral Ed25519 key (`--ephemeral-dry-run`) so manifest generation, Ed25519 signature verification, and asset checksum verification are exercised on every dry run. Tagged releases (`v*`) fail closed if `GLINTDIFF_UPDATE_SIGNING_KEY` is missing.

## Benchmarks

Benchmarks are opt-in. [benchmarks/README.md](benchmarks/README.md) explains how to
run them (`cargo bench -p glintdiff-bench`, `tools/bench/run.sh`, `tools/bench/large-repos.sh`),
what each one measures and how to compare runs;
[benchmarks/baseline-macos-arm64.md](benchmarks/baseline-macos-arm64.md) is the recorded
baseline.

## Trying the MCP tools by hand

[`tools/mcp-inspector`](../tools/mcp-inspector/README.md) holds an optional Aspire AppHost that builds `glintdiff` and opens the MCP Inspector on `glintdiff mcp`, so you can list and call the review tools in a browser. Its README lists what it needs.
