# GlintDiff (Blood Port) — Decision Log

This log records all architectural, UX, visual framing, theming, and feature-parity decisions made while porting `glintdiff-gui` from Rust to standalone native Blood (`pkg/ui` + Metal GPU).

---

## 1. Scope & Architecture

### D-001: Standalone Package Layout (`glintdiff/`)
- **Decision:** Create `glintdiff/` as a 100% standalone top-level Blood package (`package.blood`, `package.lock`, tests, `assets/`, `README.md`, `DECISIONS.md`) with zero cross-experiment coupling and no root workspace.
- **Why:** Matches repository standalone architecture rules so `glintdiff/` can be copied and run anywhere independently.

### D-002: Desktop GUI Only (No TUI, No GitHub PRs / Review Queue / AI Assistant / Auto-Updater)
- **Decision:** Port the complete local Git review & repository browsing experience of `glintdiff-gui` (and `glintdiff-core`), omitting `glintdiff-tui`, GitHub PR/Review Queue/Jira sync, MCP server, AI Assistant, and auto-updater.
- **Why:** Explicitly requested ("Port gui app glintdiff, not the tui... do not prs"). Keeps the app strictly local, offline-first, read-only on Git, and focused on fast branch review + repository browsing.

### D-003: Real SQLite 3 Persistence (`.git/glintdiff.db`) via `pkg/bsqlite`
- **Decision:** Use Blood's native `pkg/bsqlite` to persist review sessions, file reviews, compressed/raw `last_reviewed_snapshot` blobs (for `Since Last Review Pass`), SHA-256 hunk reviews, comments, and replies directly in `<git_common_dir>/glintdiff.db` (shared across linked worktrees), matching the original Rust schema (`schema_version = "6"`).
- **Why:** Ensures genuine, durable round-after-round review state and cross-worktree sharing rather than in-memory mocks.

### D-004: Hybrid Git Access (`pkg/git` Native Reads + Read-Only `git` Fallback for Complex Ops)
- **Decision:** Use native `pkg/git` for opening repos, reading HEAD/refs/commits/trees/blobs/status where supported, and strictly read-only `git` subprocess calls (`merge-base`, `worktree list --porcelain`, `blame --porcelain`, `diff --numstat`, `rev-list --left-right --count`) where `pkg/git` does not yet expose an equivalent primitive. Never mutate files, index, or branches.
- **Why:** Preserves GlintDiff's ironclad "Read-only on Git" guarantee while delivering 100% faithful behavior for merge-base diffs, blame, ahead/behind, and linked worktrees on real repositories.

### D-005: Pure Elm/TEA State Reducer (`model.blood` + `state.blood`) with Formal Verification
- **Decision:** Separate pure domain state and transitions (`model.blood`, `state.blood`) from side effects (`store.blood`, `git_ops.blood`) and GPU presentation (`gui_app.blood`), enabling `pkg/verify` BFS model checking, temporal liveness checks, property tests, and zero-alloc `@budget(max_heap_allocs: 0)` proofs.
- **Why:** Matches the verification standards of Blood apps in this repo and makes every keyboard/mouse interaction deterministic and testable without a live window.

---

## 2. Modern Visual Framing & UX Improvements

### D-006: Modern macOS Liquid-Glass Window Framing
- **Decision:** Replace the flat bordered panes of the original `glintdiff-gui` with the modern framing established in this repo's Blood apps (`git-browser`, `md-studio`):
  - Full-bleed unified transparent macOS titlebar (`ui.SurfaceMode.Standard { unified_toolbar: true }`) with an `84pt` left traffic-light safe inset and vibrancy (`sh.set_glass(Regular)`).
  - Floating rounded **squircle glass cards** (`corners: .Squircle`, `radius: 14.0`, `glass: .Surface`) with subtle specular `GlassRim` highlights and smooth ambient drop shadows.
  - Accent-tinted focus glow on the active pane (`Files`, `Diff/Source`, `Side Panel`) instead of a harsh 1px blue box border.
  - Capsule glass toolbar pills (`corners: .Capsule`, `glass: .Pill`) with crisp macOS SF Symbols (`ui.IconSpec { kind: .Symbol }`).
- **Why:** Elevates visual polish to match native macOS Sequoia/Tahoe aesthetics and the sibling Blood apps while keeping information density high and legible.

### D-007: Accent Color Theming + Live Theme & Accent Studio
- **Decision:** Introduce a first-class **Accent Color** axis independent of the **Theme Mode** (`Dark` / `Light` / `Midnight` / `Warm Paper`), with **8 curated accent presets**:
  1. **Glint Indigo** (default, signature GlintDiff indigo-violet)
  2. **Electric Blue** (crisp macOS cobalt)
  3. **Mint Emerald** (fresh review-green)
  4. **Blood Crimson** (vibrant crimson-coral)
  5. **Solar Amber** (warm gold-orange)
  6. **Arctic Cyan** (bright ice-sky)
  7. **Neon Rose** (vivid magenta-pink)
  8. **Royal Violet** (deep amethyst)
  - Accent colors dynamically drive: active pane specular rim & focus ring, active segmented/nav pills, selected rows, primary action buttons (`Mark Reviewed`, `Save Comment`), brand emblem gradient, overview rail viewport band, cursor line indicator bar, and search match highlights.
  - Accessible via the toolbar Theme & Accent pill, `T` (cycle theme mode), `Shift+A` / toolbar swatch (cycle accent), Command Palette (`⌘K`), and Settings (`⌘,`).
- **Why:** Explicitly requested ("introduce accent color for theming") and gives every developer personal control over visual hierarchy without breaking semantic diff colors (green additions / red deletions / amber stale stay unmistakable).

### D-008: Local-First Export Review Modal (UX Improvement over Original GUI)
- **Decision:** Add a dedicated **Export Review** modal (`Export` button in toolbar/Comments tab & Command Palette) supporting **AI Prompt**, **Markdown**, and **JSON** formats, toggling inclusion of resolved comments, live preview, **Copy to Clipboard**, and **Save to File…** (via native `ui.desktop` save dialog).
- **Why:** The original `glintdiff-gui` only exposed GitHub PR publishing in the GUI while keeping `glintdiff export --format ai-prompt` CLI-only. Since PRs are excluded, surfacing local AI-Prompt / Markdown / JSON export directly in the GUI completes the coding-agent review handoff loop.

### D-009: Unified Diff Progress Pill & Streamlined Top Command Deck
- **Decision:** Consolidate the toolbar into three balanced clusters (Left: Navigator toggle, Home toggle, GlintDiff emblem + repo/branch/worktree pill; Center: `[Review | Repo]` view switcher + progress bar pill showing reviewed/stale/notes; Right: Diff Mode segmented tray, Split/Unified + `-w` pills, Theme & Accent swatch pill, `⌘K` Palette, Settings, Side Panel toggle).
- **Why:** Prevents toolbar crowding on 1280–1440pt macOS screens, makes switching between **Review View** and **Repo View** discoverable from both views (an improvement over the original GUI where the switcher only appeared in Repo View), and keeps empty titlebar space draggable.

### D-010: Visual Review Progress Bar & File Churn Sparkbars
- **Decision:** Show a compact accent-tinted progress bar inside the review progress pill and proportional green/red addition/deletion bars on file headers (matching `git-browser`'s clean diff telemetry).
- **Why:** Makes review completion and file churn scannable at a single glance.

### D-011: Native Folder Picker (`ui.desktop`) + CLI Repo Arg + Built-in Demo Fixture Generator
- **Decision:** Support opening any Git repo via CLI (`glintdiff [PATH] [--base REF] [--view repo]`), via native macOS folder picker (`⌘O` / Start Page `Open Repository…`), via Recent Repositories MRU list (`~/.config/glintdiff/recent.json`), AND include a `--screenshots DIR` headless Retina 2x GPU screenshot harness with a realistic multi-file demo repo (including stale hunks, addressed/open/resolved comments, AST symbols, Markdown & PNG preview) for repeatable visual verification.
- **Why:** Delivers seamless real-world usage plus deterministic automated visual inspection.

---

## 3. Implementation & Visual Polish Decisions

### D-012: Non-Wrapping Clipped Code Rows in Split Diff, Unified Diff & Source View
- **Decision:** Render each code line's syntax + intra-line word-diff token row inside a `clip_children: true` container with a wide fixed inner width (`1600pt`), matching `git-browser`'s diff viewer pattern.
- **Why:** Prevented flex layout from squeezing individual syntax tokens vertically when both Left Navigator and Right Side Panel are open at 1440pt, keeping code crisp and single-line.

### D-013: Side Panel Comment Card Action Footer & `new reply` Indicator
- **Decision:** When comment cards render in the narrow Right Side Panel (`Comments` tab), place `Edit` / `Resolve` / `Delete` pills on a dedicated bottom action row while keeping `[label] [Blocking] (state) [new reply]` cleanly on the top header row (wired to `store.has_new_reply`), and display compact `YYYY-MM-DD HH:MM` timestamps.
- **Why:** Eliminated pill wrapping in narrow side panels and surfaced unread agent replies directly on comment cards matching Rust GlintDiff's `comment_fold` semantics.

### D-014: Vector GPU Overview Rail & Self-Contained Image Comparison Canvas
- **Decision:** Render the `12pt` Overview Rail and the 4-mode Image Comparison preview (`2-up`, `Swipe`, `Onion Skin`, `Difference`) via `v.canvas_static` vector primitives (`c.tri_solid` / `c.line`, staying strictly within `CTX_TRIS=128` / `CTX_STROKES=256`).
- **Why:** Runs at full Metal GPU speed with zero external texture upload overhead and works identically in headless Retina screenshots and `FakeShell` unit tests.

### D-015: Idiomatic Parameter Structs for Zero `blood lint` Findings
- **Decision:** Group multi-string and multi-flag parameters into typed structs (`PaneVisibility`, `ClassifyFlags`, `SearchOpts`, `FileDiffInput`, `SessionParams`, `ExportContext`, `DefQuery`) rather than suppressing warnings via `blood-lint.json`.
- **Why:** Prevents accidental argument transposition at call sites and achieves `0 lint findings` cleanly across all 19 Blood modules.

### D-016: Ported & Adapted Documentation (`AGENTS.md`, `docs/features.md`, `docs/keybindings.md`)
- **Decision:** Move over and adapt GlintDiff's documentation (`AGENTS.md`, `docs/features.md`, `docs/keybindings.md`) into `glintdiff/`, stripping TUI/GitHub PR/AI Assistant/Updater sections and documenting the Blood Liquid-Glass framing, Accent Color Theming, and local Export Review modal.
- **Why:** Keeps package documentation accurate, self-contained, and immediately useful for both human developers and coding agents.

### D-017: Cross-Platform Support Across macOS, Linux, and Windows
- **Decision:** Make every platform-sensitive path adaptive via `std.os.target()` / `std.os.macos()`:
  - **Window chrome:** `unified_toolbar: true` + `84pt` left traffic-light inset on macOS; `unified_toolbar: false` + `14pt` left inset on Linux and Windows.
  - **Keyboard shortcuts & hints:** Dual `⌘` (macOS) and `Ctrl` (Linux/Windows) bindings (`⌘K`/`Ctrl+K`, `⌘O`/`Ctrl+Shift+O`, `⌘F`/`Ctrl+F`, `⇧⌘F`/`Ctrl+Shift+F`, `⌘,`/`Ctrl+,`, `⌘+`/`Ctrl+`, `⌘-`/`Ctrl-`, `⌘R`/`Ctrl+R`) with platform-native shortcut hints rendered in the toolbar, status bar, Start Page, and Command Palette.
  - **Clipboard:** Dispatches `pbcopy` (macOS), `clip` (Windows), and `wl-copy` → `xclip` → `xsel` (Linux).
  - **Config & temp paths:** Resolves `$HOME/.config/glintdiff/recent.json` (macOS), `$XDG_CONFIG_HOME/glintdiff/recent.json` (Linux), `%APPDATA%\glintdiff\recent.json` / `%USERPROFILE%\.config\glintdiff\recent.json` (Windows), and `TMPDIR` / `TEMP` / `TMP` for the demo repo fixture; handles both `/` and `\` path separators.
- **Why:** Blood `pkg/ui` targets macOS, Linux, and Windows natively, and GlintDiff is a cross-platform desktop app.

---

## 4. GitHub PRs, Review Queue, Auto-Updater & Cross-Platform Verification

### D-018: Full GitHub PR Review, Review Queue & Signed Auto-Updater Parity (Supersedes D-002)
- **Decision:** Port the complete **GitHub Pull Request review workflow**, **Review Queue** (with 6 built-in views, 3-valued `ViewQuery` DSL, snooze persistence, local clone enrichment, and Start Page summary/suggestions), and **Ed25519-signed Auto-Updater** (`github_pr.blood`, `review_queue.blood`, `updates.blood`, `gui_queue.blood`) while keeping `glintdiff-tui` out of scope.
- **Why:** User clarified that "do not prs" meant not opening a GitHub PR for this port itself — GitHub PRs, Review Queue, and Auto-Updater are core features of GlintDiff.

### D-019: Non-Checkout PR Fetching (`refs/glintdiff/pr/<remote>/<N>/{head,base}`)
- **Decision:** Fetch pull requests strictly into private namespace refs (`refs/glintdiff/pr/<remote>/<number>/head` and `/base`) without touching `HEAD`, checked-out branches, or the working tree, preserving GlintDiff's read-only working-tree guarantee while allowing full diff, CI check, thread, discussion, and issue review + `Publish Review...` (`COMMENT` / `APPROVE` / `REQUEST_CHANGES`) via `gh` CLI.
- **Why:** Matches Rust `glintdiff-core`'s exact non-destructive PR fetch contract so reviewers never lose uncommitted work.

### D-020: 3-Valued Review Queue Query Engine (`Tri::{ Yes, No, Unknown }`) & Atomic Snooze State
- **Decision:** Implement Rust's exact 6 built-in views (`Needs review`, `Re-review`, `No open threads`, `Has local drafts`, `Mine`, `Snoozed`) and full 3-valued query evaluator (`author:`, `repo:`, `ci:`, `threads:`, `review:`, `draft:`, `snoozed:`, `reason:`, `local:`, `files:`, `lines:`, `age:`, negation `-`, OR `|`, custom views) where `Unknown` metadata keeps rows visible marked `?`, plus atomic JSON v1 snooze persistence and local clone matching (`changed since you opened it`).
- **Why:** Preserves faithful filtering ergonomics and avoids hiding PRs whose local or CI metadata has not finished loading.

### D-021: Canonical 10-Field `rune-update-v1` Ed25519 Verification & Anti-Rollback Sequence Store
- **Decision:** Implement schema v1 `latest.json` parsing, strict HTTPS/redirect URL validation, canonical 10-field NUL-delimited `rune-update-v1` payload verification using Blood's `std.crypto.ed25519_verify_bytes` + `std.enc.base64_decode_vec`, monotonic `sequence` anti-rollback/anti-equivocation persistence (`updates.json`), SemVer 2.0.0 comparison, `InstallCapability` detection, and per-OS upgrade hints. Note: Blood `std.crypto` is pre-alpha/unaudited; production release signing should be re-audited before 1.0.
- **Why:** Matches Rust GlintDiff's updater security model and UX across About and Settings.

### D-022: Cross-Platform Unicode Icon Fallbacks & Compact Single-Line Toolbar
- **Decision:** Keep native Apple SF Symbols (`v.icon`) on macOS (`std.os.macos()`) and map all 28 GlintDiff icons to crisp Unicode glyphs (`◧`, `◨`, `⌂`, `☰`, `✦`, `⎇`, `⚙`, `⊞`, `⇄`, `⚑`, `→`, `☾`, `↺`, `◐`, etc.) on Linux and Windows; tighten toolbar PR/Issue pill padding and diff-scope labels (`Branch+WT`, `Commits`, `Local`, `Since`) so `PR #N`, primary issue chip, progress bar, and `Ctrl+K` stay on one clean horizontal line at 1440pt.
- **Why:** Visual inspection of macOS, Linux Vulkan, and Windows D3D12 screenshots caught unmapped SF Symbol `·` dots on non-macOS and 2-line wrapping when both `PR #128` and `PROJ-142` badges appeared simultaneously.

### D-023: Windows Drive-Letter Worktree Path Fix & Blood `0.0.23` Cross-Platform Notes
- **Decision:** Fix `resolve_git_subpath` (`git_ops.blood`), `base_name`, and `resolve_git_common_dir` (`review_queue.blood`) to normalize `\` → `/` and recognize Windows drive-letter (`C:/...`) and UNC (`\\...`) absolute paths after running the 132-test suite on Windows 11 caught a linked-worktree failure (`131/132` → `132/132`). Document two Blood `0.0.23` pre-alpha external-package caveats discovered during real Linux & Windows builds:
  1. On **Linux**, Blood `0.0.23` compiles fetched `.Blood` packages with `-fno-gnu-inline-asm`, colliding with `pkg/ui/linux/ui_linux.h`'s own `UI_LINUX_DEP_LIB` ELF `.deplibs` macro when Wayland/XCB/HarfBuzz/`wgpu-native` headers are present; building via Blood `v0.0.23`'s documented workspace root (`pkg/ui/README.md`) with Clang 19 + `lld-19` + `wgpu-native` v29 builds, renders Vulkan screenshots, and passes all 132 tests cleanly.
  2. On **Windows 11**, Blood `0.0.23`'s external-package scanner flags `ui.desktop/win/desktop_win.c` on MSVC x86 targets; building via Blood `v0.0.23`'s workspace root with Clang 23 + LLD + VS 18 MSVC SDK builds `glintdiff-win.exe` (Direct3D 12 + DirectWrite) cleanly; under Parallels' virtual WDDM GPU on Apple Silicon, `BLOOD_UI_FORCE_WARP=1` selects Microsoft's native D3D12 WARP adapter for headless screenshots.
- **Why:** Real multi-OS execution uncovered genuine bugs and exact reproducible build steps for macOS, Linux arm64, and Windows 11.

---

## 5. UX Parity, Performance, Real GPU Media & 21-Theme Overhaul

### D-024: Fast Diff-Mode Switching (`ReloadDiffTarget`) & Non-Blocking Background Worker
- **Decision:** Replace full `load_repo_msg` on `Branch+WT` / `Commits` / `Local` / `Since` switches with a fast `reload_diff_target_msg` that runs a single `git diff --name-status -M` + `git diff --numstat -M` pass and only computes full hunk diffs for files that already have saved SQLite review records; move `RefreshReviewQueue`, `SyncPullRequest`, `PublishPullRequestReview`, `ExecuteThreadAction`, `RunRepoSearch`, `FindDefinitions`, `LoadBlame`, `LoadCommitDetail`, and lazy `LoadFileDossier` onto a dedicated `std.tasks.PoolTasks` `fork` worker thread (`Channel<WorkerJob>` + `Channel<Msg>` + `32 ms` `.PollAsync` timer) with live `ui.kit.spinner` progress indicators and deferred post-first-frame initial repo loading.
- **Why:** Switching diff targets previously spawned `16 + B + 2N + 2R` git processes and eagerly lexed entire files on the UI thread, and running `--dev` via `blood run` multiplied latency. Fast reload + async worker + `--release` makes switching instant and keeps the UI responsive while GitHub/git I/O runs.

### D-025: Draggable Pane Splitters, Live Scrollbars & Tight Diff Density
- **Decision:** Add draggable `nav_splitter` (180–460pt, double-click resets to 250pt) and `side_splitter` (240–540pt, double-click resets to 330pt) with native `.ResizeEW` cursor feedback; render interactive visible scrollbars (`draw_vscrollbar`) driven by `scene.scroll_of`/`scene.rect_of` on Navigator, Main, Side, and Review Queue lists; tighten diff line height (`pt * 1.38`), `gap: 0.0` between diff rows, `xy(5.0, 0.5)` padding, rounded hunk cards, and merged contiguous intra-line word-diff highlight pills.
- **Why:** Matched the dense, crisp diff rhythm and resizable multi-pane ergonomics of Rust GlintDiff while staying clean on Liquid-Glass, Crystal, and Matte surfaces.

### D-026: Hierarchical File Tree Mode, Split-Locked Code Selection & Exact AST Landing
- **Decision:**
  - Implement true hierarchical directory `Tree` mode (`build_file_tree` / `build_repo_file_tree`) with folders-first sorting, single-child directory compaction (`a/b/c`), recursive file counts, dirty badges, and collapsible folders.
  - Implement drag-to-select + `⌘C`/`Ctrl+C` copy (`StartCodeSelection` / `UpdateCodeSelection` / `CopyCodeSelection`) locked to the starting Split diff column (`Old` or `New`) and backed by native `sh.clipboard_write`.
  - Fix AST `JumpToSymbol` to respect `Old`-side removed symbols, auto-expand full file context when a target symbol lies outside collapsed diff hunks (completing the jump in `FileDiffLoaded`), programmatically scroll via `scene.eph.scroll_by`, and highlight the landed line with a `3pt` accent bar + tinted background.
- **Why:** Direct parity with Rust GlintDiff's navigator tree, selection ergonomics, and reliable AST symbol navigation.

### D-027: True Modal Overlays, Scoped `Esc` Handling & Hover Tooltips
- **Decision:** Render all 14 modals inside a 2-layer `v.stack("modal_scrim")` overlay with clickable backdrop (guarded on `UnsavedConfirm`), `overlay: true, blocks_input: true` + `v.describe_dialog()` on the dialog card, and **all modal keybindings (`Esc`, `Enter`, `Up`/`Down`) declared inside the overlay scope**; add hover tooltips across toolbar controls, Overview Rail marks, Review Queue rows, `?` uncertain badges, and Snooze pills.
- **Why:** Blood `pkg/ui`'s `blocks_input: true` scrim blocks unscoped keys outside the overlay; scoping modal keys inside the scrim ensures `Esc` reliably closes Theme Studio, Settings, Command Palette, and every other dialog.

### D-028: Real Full-Resolution GPU Image Preview (Supersedes Canvas Grid in D-014)
- **Decision:** Decode PNG/JPEG/WebP images via `pkg/image` into real RGBA8 buffers, upload/replace GPU `ui.ImageId` textures via `sh.replace_image`, and render crisp aspect-ratio-preserving `v.image_styled` views across all 4 comparison modes (`2-up`, draggable `Swipe` with clip & divider handle, draggable `Onion Skin` opacity, and pixel-exact faded-grayscale + bright magenta `(236, 56, 152)` `Difference` heatmap) plus `-` / `+` / `Fit` / `100%` zoom controls.
- **Why:** Replaced the low-resolution 16×12 canvas grid approximation with pixel-exact hardware-accelerated image comparison matching Rust GlintDiff.

### D-029: Authentic Original Dark & Light GlintDiff Icons + macOS Traffic-Light Alignment
- **Decision:** Copy the original `glintdiff-icon.svg` and `glintdiff-icon-light.svg` into `glintdiff/assets/` and render them faithfully in vector canvas (`draw_glintdiff_icon`) switching strictly on `p.is_light` (never tinted by the user's Accent Color); tune macOS toolbar padding to `top: 12.0, bottom: 10.0, left: 84.0` so the top toolbar controls align vertically with AppKit's red/yellow/green traffic lights.
- **Why:** Preserves GlintDiff's authentic brand identity in both dark and light modes and fixes the ~4pt vertical misalignment spotted on macOS.

### D-030: 21 Built-In Themes (Liquid Glass, Shiny Crystal Glass & 15 Original Non-Glass Matte Themes) + Full Settings CRUD & PR Markdown
- **Decision:**
  - Expand `ThemeMode` from 4 to **21 built-in themes** × **8 Accent Colors** (`168` formally verified combinations): `6` Liquid-Glass & shiny high-prism **Crystal Glass** (`Dark Glass`, `Crystal Glass`, `Midnight Obsidian`, `Light Glass`, `Crystal Light`, `Warm Paper`) + `10` Original Non-Glass Dark Matte (`Glint Dark`, `Pure Black`, `High Contrast Dark`, `Colorblind Dark`, `Catppuccin Mocha`, `Tokyo Night`, `Nord`, `Gruvbox Dark`, `Dracula`, `Solarized Dark`) + `5` Original Non-Glass Light Matte (`Glint Light`, `High Contrast Light`, `Colorblind Light`, `Catppuccin Latte`, `Solarized Light`). Dynamically toggle macOS behind-window glass via `sh.set_glass` (`GlassKnobs.off()` for solid Matte themes).
  - Implement full 7-section Settings persistence (`<config_dir>/settings.json`) including **Animations & Motion** (`System` / `On` / `Off`, `scene.prefer(...)`), **Comment Labels CRUD**, and **Review Queue View Editor CRUD** (plus inline `Save as view` in Review Queue).
  - Render PR descriptions, checklists, discussion, and review thread bodies with reusable rich Markdown blocks (`draw_markdown_blocks`) that wrap naturally in both wide and narrow side panels.
- **Why:** Delivers the complete theming catalog, authentic glossy Crystal Glass option, matte non-glass themes, and full Settings/Markdown parity cross-platform across macOS, Linux, and Windows.

### D-031: Rich Inline Markdown Parser & Word-Wrap, Review Queue Splitters, Collapsible Label Form & Clean Button Labels
- **Decision:**
  - Add `parse_inline_markdown` (`preview.blood`) supporting `**bold**`, `__bold__`, `*italic*`, `_italic_` (word-bounded so `snake_case` stays plain), `` `code` ``, `~~strike~~`, `[label](url)` links, backslash escapes, and nested spans; update `draw_md_inline_text` (`gui_panes.blood`) to greedily word-wrap rich inline tokens via `v.measure_text` and render GFM `[x]` / `[ ]` task-list checkboxes as crisp badges.
  - Add draggable vertical splitters (`rq_views_splitter`, `rq_detail_splitter`) between all 3 Review Queue columns with `.ResizeEW` cursor feedback and double-click width reset (`215pt` / `380pt`).
  - Collapse the Settings → Comment Labels add/edit form behind `label_form_open` (`+ Add Label` / per-row `Edit` opens it; `Cancel` / `Save Label` / `Update Label` closes it).
  - Remove `(Esc)` suffixes from `Done`, `Close`, `Keep Editing`, `Back to Review`, and `Return to working tree` buttons while keeping `Esc` dismissal active.
- **Why:** Directly addresses live testing feedback: bold/inline Markdown leaked raw markers, Review Queue columns lacked resize handles, the always-open label editor looked awkward, and repeating `(Esc)` on every close button added visual noise.

### D-032: Real `Scene.scroll_range` 60fps Scrollbars, Strict GitHub Alerts & Links, Mouse-Positioned Rich PR Hover Card, Filter Qualifier Builder & Start Page Theme Parity
- **Decision:**
  - Replace all heuristic scrollbar height estimates with real `Scene.scroll_range` / `scroll_range_below` layout metrics, fixed `10pt` reserved track slots (eliminating width jumps), `6pt` capsule thumbs without laggy spacer springs, centered-thumb drag mapping using live `scroll_at` + `Ephemera.pan(..., .None)`, and `.WheelScrollPane` forwarding so File Tree, Diff, Source, Preview, Side Panel, and Review Queue scrollbars track at 60fps in real time.
  - Add strict GitHub Alert parsing (`[!NOTE]`, `[!TIP]`, `[!IMPORTANT]` in GitHub purple, `[!WARNING]`, `[!CAUTION]` — exact standalone marker line, top-level only), recursive nested block rendering inside Alerts/Blockquotes, YAML front matter for file previews, bare URL autolinking + clickable `[label](url)` links (`OpenExternalUrl`), and Markdown rendering inside local review comments and replies.
  - Replace the corner-pinned Review Queue tooltip with a mouse-positioned, viewport-clamped `430pt` rich PR Hover Card (branches, diff-size ratio bar, labels, CI, threads, reviewers, linked issues, local glance, Markdown excerpt) backed by background on-demand enrichment (`EnrichQueueRow` / `fetch_queue_row_details` via `gh pr view` + GraphQL thread counts).
  - Bring Review Queue View Filter Editor to parity with original Rust GlintDiff (`From the view` stepper, live `Home filter` validation, `ABOUT` / built-in note, collapsible `+ Add View` / `Edit` form, query classification sentences) plus interactive toggle qualifier chips in both Settings and the Review Queue filter bar.
  - Fix hardcoded `glass: .Surface` on Start Page cards (`start_hero_card`, `sug_onb_card`, `sug_card`, `recent_card`) and missing `p.is_glass` flags in `glass_pill_style` calls so Matte themes render crisp solid flat chrome and Crystal themes get glossy specular rims.
- **Why:** Fixes every remaining live-testing complaint around scrollbar behavior, GitHub-flavored Markdown & clickable links, PR hover card usability, View Filter Editor parity, and Matte theme consistency on the Start Page.

### D-033: Unified GitHub-Style Markdown Tables, Proportional Water-Filling Columns, Alignments & Real Window-Width Preview
- **Decision:**
  - Group contiguous `.TableRow` blocks into a single unified bordered rounded container (`radius: 8pt`, `clip_children: true`, `gap: 0`) with a header background + bottom divider, subtle alternating zebra row striping, and `1pt` horizontal/vertical cell hairlines (`draw_markdown_table` in `gui_panes.blood`).
  - Replace equal-width column splitting with natural single-line content measurement (`measure_md_cell_width`) and water-filling proportional allocation (short columns like `Code`/`Status` stay tight at natural width while wide prose columns share remaining width proportionally; tables narrower than the pane stay crisp at `max-content` width).
  - Add `col_aligns: Vec<u8>` to `MdPreviewBlock` (`model.blood`), parse GFM `:---` / `:---:` / `---:` alignment markers, and unescape `\|` inside table cells (`preview.blood`).
  - Compute `md_w` in `draw_preview_main` from live `s.win_w_pt` (instead of hardcoded `1440pt` capped at `960pt`) and lower `draw_md_inline_text`'s wrap floor to `48pt` so narrow columns wrap cleanly.
- **Why:** Previously each table row rendered as an isolated floating rounded card with `9pt` gaps, awkward premature wrapping from equal-width splitting, and a hardcoded `960pt` preview ceiling.

### D-034: Coalesced Non-Crushing Inline Markdown, Local Repo Markdown GPU Images, Single-Line File Tree & Interactive `pkg/ui` Audit Driver
- **Decision:**
  - Fix inline Markdown wrapping (`draw_md_inline_text` in `gui_panes.blood`): coalesce consecutive same-style runs per wrapped line, account for link button horizontal padding and code pill padding (`1.04x` safety margin), trim trailing whitespace tokens, and use `w: .Hug` on each wrapped line row (`v.row("l_$li", ui.Box { w: .Hug, h: .Hug })`) so words and inline code pills can never be crushed into narrow vertical columns.
  - Add Markdown image support (`MdBlockKind.Image`, `MdDecodedImage`, `GpuMdImage`): parse standalone `![alt](src)` blocks, emit clean `[image: alt]` placeholders for inline images (never leaking `!` + broken link), safely resolve repo-relative image paths (`resolve_repo_relative_path`, rejecting traversal/`http`/`https`/`data:`/absolute paths), decode up to 8 local images per Markdown file (`git_ops.blood`), upload to GPU textures (`sync_gpu_images` in `gui_app.blood`), and render aspect-ratio-preserving `v.image_styled` figure cards with path pill and caption.
  - Measure real `main_pane_w_pt` from `scene.rect_of(active_main_scroll_id(s))` in `sync_scroll_metrics` so Markdown wraps to exact pane width.
  - Prevent File Tree filename wrapping (`draw_changed_file_row`, `draw_repo_file_row`, `draw_tree_dir_row`): dynamically compute `max_chars` from `nav_width_pt - indent_pt - right_reserve` and render labels with `w: .Hug` inside `clip_children: true` containers.
  - Add real interactive `pkg/ui` driving CLI modes matching original Rust GlintDiff (`--audit <REPO> <OUT_DIR>`, `--snap <PNG> --scene <SCENE> --theme <THEME> --file <PATH> --size WxH`, `--list-scenes`) powered by `ui.Scene.input_with` (`Move`, `Wheel`, `Resize`, `Tick`), `scene.rect_of`, and `ui.Window.headless` to test real repositories, scrollbars, hover cards, narrow widths, Matte Start Page, and Settings before shipping.
- **Why:** Fixes the broken inline wrapping, missing local Markdown screenshots, and 2-line File Tree filenames caught on `chaos-gateway/README.md`, and enables automated real-repo interactive visual auditing via Blood's native `pkg/ui` APIs.

### D-035: Commit-Switching Performance Overhaul, Responsive Side-Panel Tabs, Dynamic Image `Fit`, Immediate Scrollbar Sync & Balanced Markdown Tables
- **Decision:**
  - **Commit switching speed:** Replace full `AppState.clone()` on every worker job with lightweight `make_worker_state` snapshots (copying only the fields each effect reads — avoiding copying decoded RGBA buffers/history/diffs), deduplicate `PollAsync` timers with `poll_scheduled: bool`, add a bounded 64-entry `commit_cache` LRU in `AppState`, drop superseded `.LoadCommitDetail` jobs in the worker queue, clear `md_images` when entering Commit Inspector, and collapse `load_commit_detail_msg` from 3 sequential `git` calls into 1 `git show --raw --numstat` subprocess. Also hoist row styles and cap rendered Commit Inspector file lists at 250 rows with a live loading spinner.
  - **Responsive right side panel:** Add `draw_single_line_pill_text` (`skip_text_measure: true` + fixed measured box) inside `seg_pill_btn` and `chip_button` so pill labels never wrap into vertical circles. Step down tab labels & Export button cleanly across widths (`>=325pt`, `265..325pt`, `<265pt` down to `220pt`).
  - **Dynamic Image Preview `Fit`:** Measure `main_pane_w_pt` & `main_pane_h_pt` directly from `main_pane`'s presented rect in `sync_scroll_metrics` and drive `TwoUp`/`Swipe`/`OnionSkin`/`Difference` fit boxes from live pane dimensions instead of hardcoded constants.
  - **Immediate scrollbar visibility & middle-panel click focus:** Call `sync_scroll_metrics` immediately after `RunDriver.after_draw` (invalidating once when metrics change by `>0.5pt`) so scrollbars appear immediately on file open without scrolling first, and attach `.SetFocusPane { pane: .Main }` click handling on `main_pane` and main-pane scroll containers.
  - **Balanced Markdown tables:** Weight wide-table column distribution by `0.60 * avg_w + 0.40 * capped_max` (cell cap `0.52 * avail_content`) with a healthy minimum floor (`(fair * 0.48).clamp(min_col_w, 220.0)`) so one huge prose cell (as in `language.md`) cannot crush sibling code columns into narrow vertical strips.
- **Why:** Fixes progressive commit-switching slowdown, garbled narrow side-panel tabs, non-scaling Image Preview `Fit`, delayed middle-panel scrollbar visibility, and narrow crushed columns in wide Markdown tables.

### D-036: Side-by-Side Overview Rail + Draggable Scrollbar, Source/Diff Cursor Navigation & Highlight, and Invariant-Text `v.stack` Code Selection
- **Decision:**
  - **Always render draggable `main_sb` alongside Overview Rail:** Remove the `if overview_rail { ... } else { draw_vscrollbar }` mutual exclusion in both `draw_diff_main` and `draw_source_main` so the draggable outer scrollbar is always present even when the hunk minimap is on. Keep `draw_overview_rail` strictly `w: .Fixed { pt: rail_w }` without inserting a hover `tip` sibling that shifts `main_sb` sideways.
  - **Source/Diff Arrow Up/Down & click focus:** Focus `.Main` when switching into `.Source` or `.Diff` (`.SetMainMode`, `.ToggleSourceDiff`), sync `cursor_row`/`cursor_line`/`cursor_side` inside `.StartCodeSelection` & `.UpdateCodeSelection`, clear active drag selection on `.MoveCursor`, add `pending_scroll_ensure` so Arrow Up/Down gently keeps the selected line inside the viewport without re-centering every step, and account for `window_range` offset in `estimate_diff_row_y`.
  - **Clear selected-line highlight in Source & Diff:** Render a fixed `3pt` left accent bar (`p.accent` focused, `p.accent.with_alpha(0.45)` unfocused), blended cursor row/cell background tints (never covered up by opaque diff cell fills), and bold accent line numbers on the active cursor row in Source, Split Diff, and Unified Diff.
  - **Invariant-text `v.stack` code selection & word-diff emphasis:** Replace nested `v.row("sl_$ri")` / `v.row("em_$ri")` sub-row splitting in `draw_code_spans` with a `v.stack` whose foreground syntax-highlighted row NEVER changes structure when selection or word-diff emphasis is active; render emphasis and selection bands underneath using measured `measure_prefix_w` offsets and clamp `emit_syntax_slice` against `pos` so overlapping spans can never duplicate text.
- **Why:** Fixes the missing main scrollbar when `overview_rail` is enabled, non-working Arrow Up/Down in Source view, subtle/missing selected-line cursor feedback, and garbled overlapping text when dragging code selection across partial lines.

### D-037: Fix Mouse-Move Scrollbar/Rail Flashing, Native macOS Overlay Scrollbars & Horizontal Code Scrollbar
- **Decision:**
  - **Stop mid-draw metric clobbering:** Remove `sync_scroll_metrics` before `draw(...)` inside `.Draw` (where `RunDriver` has swapped `w.slab.v` out for the cleared `w.draft`), skip `sync_scroll_metrics` on intermediate `measure_passes` retries (`!(pump is .Draw)`), return early when `window_stack` is missing or a modal is open, preserve prior metrics when `rect_of` is `.None`, probe top-left inset `(x+8, y+8)` as a fallback in `find_scroll_range`, and remove `v.is_hovered` reads from `draw_overview_rail`.
  - **Platform-default scrollbar visibility (honoring macOS `AppleShowScrollBars`):** Extend `ScrollMetrics` with `visible_until_ns` and `show_thumb`. Check `defaults read -g AppleShowScrollBars` once at startup on macOS: when `"Always"` (or on Linux/Windows), thumbs remain always visible when scrollable; under default macOS `Automatic`/`WhenScrolling`, thumbs appear on wheel/drag scroll and auto-hide 1.1s after idle via a lightweight `120ms` `PollAsync` (hovering the `10pt` track always reveals the accent thumb purely on the GPU with `hover_bg` + `inherit_hover` + `animate: true`).
  - **Horizontal scrolling & interactive scrollbar in Source & Diff:** Track `max_code_cols` and `main_h_scroll` across Source, Split Diff, and Unified Diff; add `ScrollCodeHBy` / `ScrollCodeHToRatio` messages, Shift+wheel / trackpad `dx` horizontal wheel routing, Left/Right arrow panning when `.Main` is focused, UTF-8-safe column-offset code rendering (`byte_offset_for_col` keeping line numbers/gutters pinned while horizontally scrolling), and `draw_hscrollbar` (flush with the code viewport, ending cleanly before the overview rail + vertical scrollbar).
- **Why:** Eliminates mouse-move flashing of scrollbars and hunk slashes, matches native macOS auto-hiding scrollbar ergonomics, and enables horizontal scrolling with a draggable scrollbar for long lines in Source and Diff views.

### D-038: Fix Split/Unified Diff Multi-Hunk Selection, Drag Flicker, Unicode Column Offsets & Unfocused Scrolling Scrollbars
- **Decision:**
  - **Pure hunk row indices (`draw_diff_main`):** Compute `h_row`, `hunk_row_start`, and `row_idx += 1 + hunk_line_count` outside `v.col("hc_$hi")` closures so `pkg/ui`'s scratch `on_drag`/`on_click` probes (which skip sibling closures) never shift row indices backwards into Hunk #0. Also give empty Split cells a fixed `cs.line_h` rect for uniform row pitch.
  - **Zero-flicker ASCII fast path & Unicode char-column selection:** Convert `sel_s`/`sel_e` character columns to UTF-8 byte offsets via `byte_offset_for_col` in `draw_code_spans` (matching `col_from_dx` and `CopyCodeSelection`). Use `len * cs.char_w` directly in `emit_code_run` and `measure_range_w` for ASCII slices (eliminating per-pixel `v.measure_text` cache misses and multi-pass measure retries while guaranteeing mathematically identical token and highlight widths). Use `cs.line_h + 1.0` pitch in `target_row_from_dy`, round columns with `+ 0.5`, and remove the trailing `on_input` that passed window-global `ev.x` to `col_from_dx`.
  - **Unfocused scrolling scrollbar visibility & frame guard:** Remove the `focused` gate from `compute_real_metrics` so any scrolling pane on macOS shows its scrollbar whether focused or not, and guard `sync_scroll_metrics` in `run_gui` with `scene.frames != last_synced_frame` so it runs strictly once per presented frame and never during scratch drag probes.
- **Why:** Fixes broken selection in Split Diff Hunk #2+, eliminates selection drag flicker, aligns selection highlights accurately on lines containing multi-byte Unicode (`├──`, `→`, `—`), and ensures macOS scrollbars show whenever any pane scrolls.

### D-039: Consistent Pane Focus Activation Across Left Navigator & Right Side Panel
- **Decision:** Attach `.SetFocusPane` click handlers directly to `navigator_pane`, `side_panel`, and every pane scroll container (`nav_scroll`, `rnav_scroll`, `cmt_scroll`, `sym_scroll`, `fi_scroll`, `pr_issues_scroll`). Update the reducer so Navigator interactions (`.SelectFile`, `.ToggleDirCollapse`, `.ToggleBucketCollapse`, `.SetNavScope`, `.ToggleNavScope`, `.CycleNavViewMode`, `.SetNavFilter`, `.SetRepoNavTab`, `.CycleRepoNavTab`, `.SetRepoPathFilter`, `.OpenCommitInspector`, `.BrowseRef`) focus `.Navigator` when `s.show_nav` is true, and Side Panel interactions (`.SetSideTab`, `.CycleSideTab`, `.SetSymbolFilter`, `.SetCommentFilter`, `.ToggleCommentFold`) focus `.SidePanel` when `s.show_side` is true. Keep `.JumpToSymbol`/`.JumpToComment` focusing `.Main` and `.ToggleNavPane`/`.ToggleSidePane` unchanged for `pkg/verify` conformance.
- **Why:** Previously only the small header strips of the left and right panes updated `focus_pane`, so clicking files, folders, tabs, filters, or scroll areas left the focus ring and Arrow Up/Down routing stuck on the previous pane.

### D-040: Move Horizontal Wheel Routing Onto Closed Body Containers & Full-Width Split Horizontal Scrollbar Track
- **Decision:**
  - Replace the dead `attach_wheel_sync` calls (which invoked `v.on_input` inside open `v.scroll` containers, a documented `pkg/ui` no-op) with `attach_main_hwheel(mut v)` attached immediately after closing `diff_body_row` and `src_body_row` (`dx` trackpad swipe and `Shift+Wheel` emit `.ScrollCodeHBy`; vertical wheel returns `.Pass` for native `v.scroll` momentum).
  - Pass `main_v_moved` to `compute_main_h_metrics` so scrolling vertically or horizontally in Main reveals both scrollbars on macOS whenever lines overflow horizontally.
  - Pass full `bar_w_pt` into `draw_hscrollbar` so the Split Diff horizontal scrollbar spans the full pane width cleanly (computing thumb fraction from the single-column `viewport_h / (viewport_h + max_y)` ratio).
- **Why:** Previously trackpad horizontal swipes and `Shift+Wheel` were silently dropped, vertical scrolling never revealed the horizontal scrollbar, and Split Diff's horizontal scrollbar track was half-width.



