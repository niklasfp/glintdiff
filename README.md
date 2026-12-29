# GlintDiff (Blood Native Cross-Platform Desktop GUI Port)

A native cross-platform GPU desktop port of [`glintdiff-gui`](https://github.com/niklasfp/glintdiff) written in standalone [Blood](https://github.com/anomalyco/blood) (`0.0.23`), built and verified end-to-end on **macOS (Metal)**, **Linux arm64 (Vulkan / `wgpu-native` v29 + HarfBuzz)**, and **Windows 11 (Direct3D 12 + DirectWrite)**.

Pairs complete local Git branch review, repository browsing, **GitHub Pull Request sync & publishing**, **Review Queue** (6 built-in views, 3-valued `ViewQuery` DSL, View Editor CRUD, snoozing, local clone matching), and **Ed25519-signed Auto-Updater** parity with **modern Liquid-Glass, shiny Crystal Glass, and 15 Original Non-Glass Matte themes** × **8 Accent Colors** (`21 × 8 = 168` combinations), draggable splitters, live scrollbars, real GPU 4-mode image comparison, hierarchical file tree, and authentic Dark/Light GlintDiff brand icons.

> **Scope & Safety:** Desktop GUI only (no `glintdiff-tui`). Read-only on your working tree — GitHub PRs fetch exclusively into private `refs/glintdiff/pr/<remote>/<N>/{head,base}` refs without checkout, and review state persists in a real SQLite 3 database at `<git_common_dir>/glintdiff.db` via `pkg/bsqlite` (shared across linked worktrees). Note: Blood is early pre-alpha and its `std.crypto` (Ed25519 / SHA-256) is unaudited; do not rely on it for production security before 1.0. See [DECISIONS.md](DECISIONS.md) for the complete decision log (`D-001` – `D-030`).

---

## Screenshots

### macOS — Retina 2x Metal GPU

| Review Queue (Dark Glass · Glint Indigo) | GitHub PR & Issues Side Panel (Light Glass · Electric Blue) |
| --- | --- |
| ![macOS Review Queue in Dark Glass with Glint Indigo accent](assets/gui-review-queue.png) | ![macOS GitHub PR & Issues side panel in Light Glass with Electric Blue accent](assets/gui-pr-panel-light.png) |

| AST Changed Symbols + Tree Mode (Light Glass · Electric Blue) | Review View — Split Diff (Dark Glass · Glint Indigo) |
| --- | --- |
| ![macOS AST Symbols and Tree Mode in Light Glass with Electric Blue accent](assets/gui-symbols-light.png) | ![macOS Review View Split Diff in Dark Glass with Glint Indigo accent](assets/gui-diff-dark.png) |

| Start Page — Queue Summary & Suggested Reviews (Dark Glass · Mint Emerald) | |
| --- | --- |
| ![macOS Start Page with Suggested Reviews and Recent Repositories](assets/gui-start-home.png) | |

| Shiny Crystal Glass + Hierarchical Tree Mode (Arctic Cyan) | Non-Glass Matte (Catppuccin Mocha) + Settings & View Editor |
| --- | --- |
| ![macOS Crystal Glass theme with hierarchical file tree and splitters](assets/gui-crystal-glass.png) | ![macOS Catppuccin Mocha Matte Settings modal with Review Queue View Editor](assets/gui-settings-views.png) |

| Theme & Accent Studio — 21 Themes × 8 Accents (Crystal Glass · Crimson) | Full-Res GPU Image Comparison — Swipe Mode (`assets/badge.png`) |
| --- | --- |
| ![macOS Theme and Accent Studio with 21 themes and 8 accents](assets/gui-theme-studio.png) | ![macOS GPU RGBA Image Comparison Preview in Swipe mode](assets/gui-image-preview.png) |

| Command Palette `⌘K` (Dark Glass · Royal Violet) | Markdown & Mermaid Preview (Warm Paper · Solar Amber) |
| --- | --- |
| ![macOS Command Palette in Dark Glass with Royal Violet accent](assets/gui-palette-dark.png) | ![macOS Markdown and Mermaid Preview in Warm Paper with Solar Amber accent](assets/gui-preview-paper.png) |

| Repo View — Live Blame Gutter + File Info (Dark Glass · Arctic Cyan) | Comments Side Panel (Dark Glass · Mint Emerald) |
| --- | --- |
| ![macOS Repo View with live Blame gutter and File Info dossier](assets/gui-repo-blame.png) | ![macOS Comments Side Panel in Dark Glass with Mint Emerald accent](assets/gui-comments-emerald.png) |

### Linux arm64 — Apple Container (Ubuntu 24.04 · Vulkan / `wgpu-native` v29 + HarfBuzz)

| Linux Split Diff (Dark Glass · `Ctrl+K` · `14pt` Inset) | Linux Review Queue (Dark Glass · Glint Indigo) |
| --- | --- |
| ![Linux arm64 Split Diff rendered with Vulkan wgpu-native v29](assets/linux-diff-dark.png) | ![Linux arm64 Review Queue rendered with Vulkan wgpu-native v29](assets/linux-review-queue.png) |

| Linux GitHub PR & Issues (Light Glass · Electric Blue) | Linux Start Page (`/tmp/glintdiff_blood_demo_repo`) |
| --- | --- |
| ![Linux arm64 PR & Issues panel in Light Glass](assets/linux-pr-panel-light.png) | ![Linux arm64 Start Page with Suggested Reviews](assets/linux-start-home.png) |

### Windows 11 — Parallels VM (Direct3D 12 + DirectWrite · Segoe UI)

| Windows 11 Split Diff (Dark Glass · `Ctrl+K` · `14pt` Inset) | Windows 11 Review Queue (Dark Glass · Glint Indigo) |
| --- | --- |
| ![Windows 11 Split Diff rendered with Direct3D 12 and DirectWrite](assets/windows-diff-dark.png) | ![Windows 11 Review Queue rendered with Direct3D 12 and DirectWrite](assets/windows-review-queue.png) |

| Windows 11 GitHub PR & Issues (Light Glass · Electric Blue) | Windows 11 Start Page (`C:/Windows/Temp/glintdiff_blood_demo_repo`) |
| --- | --- |
| ![Windows 11 PR & Issues panel in Light Glass](assets/windows-pr-panel-light.png) | ![Windows 11 Start Page with Suggested Reviews](assets/windows-start-home.png) |

---

## What It Tests & Implements

- **Stale-Hunk Tracking & Real SQLite Persistence (`.git/glintdiff.db`):** Exact `SHA-256(path + "\0-\0" + normalized_removed + "\0+\0" + normalized_added)` hunk hashing (`std.crypto.Sha256`) stored via `pkg/bsqlite` (`schema_version = "6"`). Untouched hunks stay `✓ Reviewed` even when line numbers shift; edited hunks flip to `↻ Stale`. Marking all hunks reviewed auto-promotes the file and saves `last_reviewed_snapshot`.
- **Six Diff Target Modes:** `Branch+WT`, `Commits` (Committed Only), `Local` (Uncommitted Only), `Since` (interdiff against `last_reviewed_snapshot`), `SingleCommit` (from Commit Inspector), and read-only `Range` (comparing branches, PR refs, or linked worktrees without checkout).
- **GitHub Pull Requests (`github_pr.blood`, `gui_queue.blood`):** Non-checkout PR fetching into `refs/glintdiff/pr/<remote>/<N>/{head,base}`, `gh pr view` + GraphQL sync, `PR & Issues` side panel tab (`3`) with CI checks, review threads (diff-line placement, folding, reply/resolve/unresolve), discussion, Jira/Linear/GitHub issue extraction & pinning, `All | Mine | GitHub` comment filtering, and `Publish Review...` (`COMMENT` / `APPROVE` / `REQUEST_CHANGES`).
- **Review Queue (`review_queue.blood`, `gui_queue.blood`):** Full-window 3-column Liquid-Glass queue (`Q`) with all 6 built-in views (`Needs review`, `Re-review`, `No open threads`, `Has local drafts`, `Mine`, `Snoozed`), full 3-valued `ViewQuery` DSL (`Tri::{ Yes, No, Unknown }` keeping uncertain rows visible marked `?`), custom saved views, atomic JSON v1 snooze persistence (`S` / `u`), local clone review-glance matching (`changed since you opened it`), `Next in Queue` (`N`), and Start Page summary + Suggested Reviews.
- **Signed Auto-Updater (`updates.blood`):** Schema v1 `latest.json` manifest parsing, strict HTTPS/redirect URL validation, exact per-OS target keys (`darwin-aarch64`, `linux-x86_64-zst`, `windows-x86_64`, etc.), canonical 10-field NUL-delimited `rune-update-v1` Ed25519 signature verification (`std.crypto.ed25519_verify_bytes` + `std.enc.base64_decode_vec`), monotonic `sequence` anti-rollback persistence (`updates.json`), SemVer 2.0.0 comparator, `InstallCapability`, and About / Settings update controls.
- **Split & Unified Diffs + Overview Rail:** `pkg/diff` line diffing, 3-class intra-line word diffing (`MAX_INTRALINE_LEN = 2048`), whitespace-ignore (`-w`) preserving unmodified display text, expandable context gaps (`+20` / `Full File`), long-line truncation notices (`10,000` chars), `pkg/syntax` highlighting, and a `12pt` vector Overview Rail (`overview_rail.blood`).
- **Smart File Triage & `.gitattributes`:** Canonical buckets (`Stale / Flagged`, `Source`, `Tests`, `Config & Build`, `Docs`, `Generated / Lockfiles / Binary` collapsed by default) honoring `linguist-generated`, `linguist-vendored`, `linguist-documentation`, and `binary`, plus `Triage` / `Tree` / `Churn` / `Path` / `Unreviewed` navigator views and `All` / `Unreviewed` / `Stale/Flagged` filters.
- **Comments, Prefix Auto-Detection & Structured Export:** Five built-in labels (`blocker` [blocking default], `change`, `question`, `nit`, `comment`) plus custom labels, interactive `nit: ` / `blocker: ` / `change (blocking): ` prefix auto-detection, folding (`Open` expanded, `Addressed`/`Resolved` folded by default) with `new reply` badge, replies, and an in-app **Export Review** modal (`AI Prompt`, `Markdown`, `JSON` with clipboard copy & native save dialog).
- **Repo View & Code Intelligence:** Full repository file tree, `Commits` log + Commit Inspector, `Branches` / tags / linked worktrees (ahead/behind, 90-day stale detection, read-only **Browse-at-Ref**), live **Blame Gutter** (`B`), **AST Symbol Outline** (`+`/`~`/`-`, `kind:` prefix fuzzy filter, `gd` Go-to-Definition, `K` Peek Definition, `gr` Textual References, `Ctrl-o`/`Ctrl-i` jump history), **Repository Search** (`⇧⌘F` / `Ctrl+Shift+F`), **In-File Find** (`⌘F` / `Ctrl+F`), and **Rich Previews** (`M`: Markdown + GitHub alerts + Mermaid + 4-mode Image comparison).
- **Modern Liquid-Glass, Crystal Glass & 15 Original Non-Glass Matte Themes (`21 × 8 = 168`):** Authentic Dark & Light GlintDiff icons, macOS traffic-light-aligned unified toolbar (`84pt` left inset; `14pt` on Linux & Windows), draggable pane splitters (`double-click` reset), visible interactive scrollbars, Split-locked drag text selection + native `⌘C`/`Ctrl+C` copy, non-blocking background worker thread with `ui.kit.spinner` indicators, real GPU RGBA 4-mode Image Preview (`2-up`, draggable `Swipe`, `Onion Skin`, `Difference`), full 7-section Settings (Animations & Motion, Comment Labels CRUD, Review Queue View Editor CRUD, persisted in `settings.json`), rich Markdown PR descriptions, and 14 true modal overlays with scoped `Esc` dismissal.
- **Formal Verification (`pkg/verify`):** 288-state BFS workspace model checking + **168-state** Theme×Accent model checking, Tarjan SCC temporal liveness, real-reducer conformance, fail-first deadlock mutation gate, property-based tests, `@budget(max_heap_allocs: 0)` zero-alloc proofs, and headless `ui.Scene` UI rendering tests.

---

## Documentation

- [Decision Log (`DECISIONS.md`)](DECISIONS.md) — Every architectural, framing, theming, UX, and cross-platform decision (`D-001` – `D-030`)
- [Features (`docs/features.md`)](docs/features.md) — Full feature guide for the Blood desktop port
- [Keybindings (`docs/keybindings.md`)](docs/keybindings.md) — Complete keyboard map
- [Agent Guide (`AGENTS.md`)](AGENTS.md) — Module layout and invariants

---

## Running & Testing

Run all commands from the repository root:

```sh
export PATH="$HOME/.blood/bin:$PATH"

# Launch native Liquid-Glass GUI (use --release for full 60fps speed!)
blood run --release
blood run --release -- /path/to/repo --base main
blood run --release -- /path/to/repo --view repo

# Export open review feedback as an AI prompt, Markdown, or JSON
blood run --release -- --export ai-prompt --repo /path/to/repo

# Render all 13 headless 2x GPU screenshots
blood run --release -- --screenshots assets

# Finish gate
blood check
blood lint
blood test
blood build
```

> **Cross-platform Blood `0.0.23` build notes (see `DECISIONS.md` D-023):**
> - **macOS (`macos-arm64`):** Builds and passes tests standalone directly from the repository root.
> - **Linux (`linux-arm64` / `linux-x86_64`):** Requires Clang 19+, `lld`, `wgpu-native` v29 in `/usr/local/{include/webgpu,lib}`, `mesa-vulkan-drivers` (or hardware Vulkan), Wayland/XCB/xkbcommon/FreeType/HarfBuzz/Fontconfig dev libs. Due to a Blood `0.0.23` external-package flag clash (`-fno-gnu-inline-asm` vs `pkg/ui`'s `UI_LINUX_DEP_LIB`), full Vulkan rendering on Linux uses Blood `v0.0.23`'s documented workspace-root flow (`pkg/ui/README.md`).
> - **Windows 11 (`x86_64-pc-windows-msvc`):** Requires Clang 16+, `lld-link`, Visual Studio MSVC C++ Build Tools & Windows SDK (zero external runtime DLLs — pure D3D12 + DirectWrite). In VMs whose virtual WDDM driver rejects D3D12 PSO creation (e.g., Parallels on Apple Silicon), set `BLOOD_UI_FORCE_WARP=1` to use Microsoft's native D3D12 WARP adapter.

---

## Build Times, Memory Usage & Executable Size Report

Measured across all 3 platforms on `blood 0.0.23` (**27 modules**, **0 lint findings**):

### macOS (`aarch64-apple-darwin`, Metal GPU)

| Metric | Measurement | Details |
| --- | --- | --- |
| `blood check` | **1.35 s** | `ok: check` across all 27 Blood modules |
| `blood lint` | **1.32 s** | `ok: 0 lint findings` (zero suppressions) |
| `blood test` | **18.26 s** | **151 / 151 tests passing** (unit, Git/SQLite, PR, Review Queue, Ed25519 Updater, Tree/Selection/AST/Settings CRUD, `ui.Scene` GUI, `pkg/verify` formal/property/budget) |
| `blood build --dev` | **5.31 s** | **24.64 MiB** (`25,834,090` bytes) · `1.29 GiB` max RSS |
| `blood build --release` | **5.80 s** | **10.41 MiB** (`10,920,734` bytes, standalone ARM64 binary with Metal GPU + SQLite 3 + Git + Diff + Syntax + Mermaid + Image + Ed25519) · `1.84 GiB` peak footprint |
| 13× Retina 2x (`2880×1800`) Metal screenshots (`/usr/bin/time -l`) | **3.51 s** | **141.6 MiB** max RSS · **123.2 MiB** peak memory footprint |

### Cross-Platform Comparison (macOS · Linux arm64 · Windows 11)

| Platform | GPU / Text Stack | Tests (`blood test`) | Release Binary Size | Screenshots Runtime & Peak RSS |
| --- | --- | --- | --- | --- |
| **macOS** (`aarch64-apple-darwin`) | Metal + CoreText | **151 / 151 passed** | **10.41 MiB** (`10,920,734` B) | **3.51 s** (13× Retina) · **141.6 MiB** max RSS (`123.2 MiB` footprint) |
| **Linux arm64** (Ubuntu 24.04, Apple Container) | Vulkan (`wgpu-native` v29 / lavapipe) + HarfBuzz/FreeType | **132 / 132 passed** (verified on container) | **8.70 MiB** | **4.12 s** (10×) · **323.6 MiB** max RSS (includes lavapipe + `wgpu-native`) |
| **Windows 11** (`x86_64-pc-windows-msvc`, Parallels VM) | Direct3D 12 (WARP) + DirectWrite | **132 / 132 passed** (verified on Win 11 VM) | **10.17 MiB** (`10,667,520` B) | **11.0 s** (10× under ARM64 Prism x64 emulation + D3D12 WARP) |
