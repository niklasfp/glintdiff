# GlintDiff (Blood Desktop GUI) — Features

GlintDiff is a native macOS Metal GPU Git branch review and repository browsing app ported from Rust `glintdiff-gui` to Blood, featuring modern Liquid-Glass window framing and customizable Accent Color theming.

## Core Review Workflows

- **Stale-Hunk Tracking (`.git/glintdiff.db`):** Every diff hunk is identified by `SHA-256(path + normalized removed + normalized added)`, not line numbers. When code changes in a later round, untouched hunks stay `Reviewed` (`✓`) and only modified hunks flip to `Stale` (`↻`). Marking all hunks in a file reviewed automatically promotes the file to `Reviewed`.
- **Since Last Review Pass:** Marking a file reviewed captures its snapshot in `.git/glintdiff.db`. Switching to `Since Review` shows an interdiff of only what changed since your previous review pass.
- **Six Diff Target Modes:** `Branch+WT` (default `merge-base..working tree`), `Committed`, `Uncommitted`, `Since Review`, `SingleCommit` (from Commit Inspector), and read-only `Range` (comparing branches or worktrees without checking out).
- **Smart File Triage & `.gitattributes`:** Changed files automatically group into `Stale / Flagged`, `Source`, `Tests`, `Config & Build`, `Docs`, and `Generated / Lockfiles / Binary` (collapsed by default), honoring `linguist-generated`, `linguist-vendored`, `linguist-documentation`, and `binary` rules. Cycle navigator views across `Triage`, `Tree`, `Churn`, `Path`, and `Unreviewed`.
- **Split & Unified Diffs:** Side-by-side (`Split`) and `Unified` layouts with intra-line word-level diff emphasis, syntax highlighting (`pkg/syntax`), expandable context gaps (`+20` / `Full File`), whitespace-ignore (`-w`) preserving unmodified display text, and long-line truncation notices (`10,000` chars).
- **Overview Rail:** A `12pt` vector rail along the right edge of Diff and Source panes showing added/deleted/changed hunk bars (dimmed when reviewed), foreground comment and find-match ticks, and an accent-tinted viewport indicator.
- **Inline Comments & Structured Export:** Anchor comments on files, hunks, or lines with built-in labels (`blocker` [blocking by default], `change`, `question`, `nit`, `comment`) plus interactive prefix auto-detection (`nit: `, `blocker: `, `change (blocking): `), folding (`Open` expanded, `Addressed`/`Resolved` folded by default), replies, and an in-app **Export Review** modal for **AI Prompt**, **Markdown**, and **JSON** handoff (Copy to Clipboard or Save to File).

## Repo View & Code Intelligence

- **Switch Views (`\` or `[Review | Repo]`):** Browse the entire repository read-only without losing review state.
- **Files, Commits & Branches Navigators:** Filter the repo tree by path, language, or hiding generated/vendored files; inspect commits (with trailers, parents, refs, changed files, and `Open commit in Review View`); browse local/remote branches, tags (with ahead/behind & 90-day stale indicators), and linked worktrees — including read-only **Browse-at-Ref** (`Esc` returns to working tree).
- **Live Blame Gutter (`B`):** Five-bucket age heatmap beside Source lines with run-collapsed commit labels, working-tree uncommitted detection, blame footer strip, and parent peeling (`gp`).
- **AST Symbol Outline & Navigation:** Changed symbols (`+`/`~`/`-`) in Diff view and full file outline in Source view, `kind:` prefix fuzzy filtering (`fn:`, `struct:`, `method:`, `test:`), Go-to-Definition (`gd`), Peek Definition (`K`), Textual References (`gr`), and `JumpHistory` (`Ctrl-o` / `Ctrl-i`).
- **Repository Search (`⇧⌘F`) & In-File Find (`⌘F`):** Bounded regex/literal search with `.*` and `Aa` toggles.
- **Rich Previews (`M`):** Rendered Markdown (headings, GitHub alert callouts, syntax-highlighted code blocks, GFM tables, Mermaid diagrams) and Image Comparison (`2-up`, `Swipe`, `Onion Skin`, and pixel `Difference`).

## GitHub Pull Requests, Review Queue & Auto-Updater

- **GitHub PR Review & Non-Checkout Fetch (`#`):** Open any GitHub PR by `#123` or URL; GlintDiff fetches into private `refs/glintdiff/pr/<remote>/<N>/{head,base}` refs without changing your checked-out branch or working tree.
- **PR & Issues Side Panel Tab (`3`):** Inspect PR metadata, CI check runs, GitHub review threads (with diff-line placement, folding, reply/resolve/unresolve), general PR discussion, and automatically extracted + pinnable Jira/Linear/GitHub issue references (`PROJ-142`, `#412`).
- **Publish Review (`P`):** Bundle local comments into a GitHub review (`COMMENT`, `APPROVE`, or `REQUEST_CHANGES`) with summary body, unpublished/out-of-diff warnings, and `gh` CLI submission.
- **Full-Window 3-Column Review Queue (`Q`):** Switch across all 6 built-in views (`Needs review`, `Re-review`, `No open threads`, `Has local drafts`, `Mine`, `Snoozed`) or custom saved views powered by a 3-valued `ViewQuery` DSL (`author:`, `repo:`, `ci:`, `threads:`, `review:`, `draft:`, `snoozed:`, `reason:`, `local:`, `files:`, `lines:`, `age:`, negation `-`, OR `|`). Enriches rows with local clone review glances (`changed since you opened it`), atomic snoozing (`S` / `u`), `Next in Queue` (`N`), and Start Page summary + Suggested Reviews.
- **Ed25519-Signed Auto-Updater:** Checks `latest.json` (schema v1) with strict HTTPS/redirect validation, canonical 10-field NUL-delimited `rune-update-v1` Ed25519 signature verification, monotonic `sequence` anti-rollback persistence (`updates.json`), SemVer 2.0.0 comparison, and per-OS upgrade guidance in About and Settings.

## Modern Liquid-Glass Framing & Accent Color Theming

- **Cross-Platform Native GPU:** Runs natively on **macOS (Metal)**, **Linux (Vulkan / `wgpu-native` v29 + HarfBuzz)**, and **Windows 11 (Direct3D 12 + DirectWrite)** with adaptive window chrome (`84pt` macOS traffic-light inset; `14pt` Linux/Windows), dual `⌘`/`Ctrl` shortcuts, and native SF Symbols / Unicode icon fallbacks.
- **4 Surface Theme Modes:** `Dark Glass`, `Midnight Obsidian`, `Light Glass`, and `Warm Paper`.
- **8 Curated Accent Colors:** `Glint Indigo`, `Electric Blue`, `Mint Emerald`, `Blood Crimson`, `Solar Amber`, `Arctic Cyan`, `Neon Rose`, and `Royal Violet` — tinting focus rings, active pills, selection gradients, specular glass rims, primary buttons, and overview rail indicators while preserving semantic diff colors.
- **Start Page & Recent Repositories:** Native folder picker (`⌘O` / `Ctrl+Shift+O`), live Review Queue summary & Suggested Reviews, and MRU repository list with read-only review progress glances.
