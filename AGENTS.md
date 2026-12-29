# AGENTS.md

Instructions for coding agents working on the Blood branch of GlintDiff.

## Project Overview

**GlintDiff (Blood Port)** is a fast, native cross-platform GPU desktop Git branch review, GitHub PR Review Queue, and repository browsing app ported from Rust `glintdiff-gui` to [Blood](https://github.com/anomalyco/blood) (`pkg/ui` [Metal / Vulkan-wgpu / Direct3D 12] + `pkg/bsqlite` + `pkg/diff` + `pkg/syntax` + `pkg/fuzzy` + `pkg/md` + `pkg/mermaid` + `pkg/image`).

- **Desktop GUI only** (no `glintdiff-tui`). Includes full **GitHub PR review & publishing**, **Review Queue** (6 built-in views, 3-valued `ViewQuery` DSL, snoozing, local clone matching), and **Ed25519-signed Auto-Updater**.
- **100% standalone package:** own `package.blood`, `package.lock`, 132 tests, `assets/`, `README.md`, `DECISIONS.md`, and `docs/`.
- **Read-only on working tree:** GlintDiff never mutates repository files, the index, or checked-out branches. GitHub PRs fetch exclusively into private `refs/glintdiff/pr/<remote>/<N>/{head,base}` refs without checkout, and review state is stored strictly in `<git_common_dir>/glintdiff.db` (shared across linked worktrees).

## Module Architecture

| File | Responsibility |
| --- | --- |
| `model.blood` | Shared domain types, limits, `ThemeMode`/`AccentPreset`, GitHub PR / Review Queue / Updater models, `AppState`, 189 `Msg` variants, 30 `AppEffect` variants |
| `theme.blood` | Dynamic Liquid-Glass GPU palette (`4` themes × `8` accent colors), semantic diff/blame/alert colors, macOS SF Symbols + Linux/Windows Unicode icon fallbacks, squircle card & pill styles |
| `diff_engine.blood` | Line-shift-resilient SHA-256 hunk & net-diff hashing, `pkg/diff` hunks, whitespace-ignore, intra-line word diffing, expandable context, side-by-side rows, syntax highlighting |
| `classify.blood` | Smart file triage buckets (`Stale / Flagged`, `Source`, `Tests`, `Config & Build`, `Docs`, `Generated / Lockfiles / Binary`) + `.gitattributes` `linguist-*` rules |
| `overview_rail.blood` | Precomputed overview rail bands (hunks + reviewed dimming) & foreground ticks (comments, find matches) projected to bounded buckets |
| `store.blood` | Real SQLite 3 persistence (`.git/glintdiff.db`, `schema_version = "6"`) via `pkg/bsqlite`, comment label engine & prefix auto-detection, status derivation, auto-promotion |
| `export.blood` | Structured `AI Prompt`, `Markdown`, and `JSON` review exporters |
| `recent.blood` | Cross-platform MRU recent repository persistence (`~/.config/glintdiff/recent.json` / `%APPDATA%\glintdiff\recent.json`, capped at 12) |
| `github_pr.blood` | GitHub PR URL/remote parsing, non-checkout `refs/glintdiff/pr/<remote>/<N>/{head,base}` fetch, GraphQL/`gh` sync, inline thread placement & folding, review publishing (`COMMENT`/`APPROVE`/`REQUEST_CHANGES`), Jira/Linear/GitHub issue extraction & pinning |
| `review_queue.blood` | 6 built-in Review Queue views, 3-valued `ViewQuery` parser/evaluator (`Tri::{ Yes, No, Unknown }`), custom views, atomic snooze persistence, local clone enrichment (`changed since you opened it`), Start Page summary & suggestions |
| `updates.blood` | Schema v1 `latest.json` updater, strict HTTPS/redirect URL checks, canonical 10-field NUL-delimited `rune-update-v1` Ed25519 signature verification (`std.crypto.ed25519_verify_bytes`), anti-rollback `sequence` persistence (`updates.json`), SemVer 2.0.0, per-OS install capability & hints |
| `ast.blood` | Multi-language AST symbol outline, changed-symbol diffing (`+`/`~`/`-`), `kind:` fuzzy filter, Go-to-Definition scoring & Peek snippets |
| `search.blood` | Bounded repository search (`500` total / `20` per file), in-file find (`2,000` cap), textual references (`gr`, same language family, `100` cap) |
| `preview.blood` | Markdown + GitHub alerts + Mermaid preview (`pkg/md` + `pkg/mermaid`) and image decoding + pixel-diff preview (`pkg/image`) |
| `git_ops.blood` | Strictly read-only Git operations (`DiffTarget` modes, `SinceLastReview`, commits, refs, worktrees, blame, file dossier), cross-platform path normalization (`\` → `/`, Windows drive letters), PR/Queue/Updater effect execution, demo repo fixture generator |
| `state.blood` | Pure deterministic TEA reducer (`reduce(mut s, move msg) -> Vec<AppEffect>`), navigator filtering/sorting, fuzzy command palette |
| `gui_panes.blood` | Left Navigator, Main Diff/Source/Preview/Commit-Inspector + Overview Rail, and Right Side Panel (`Comments` with `All\|Mine\|GitHub` filter, `AST`, `PR & Issues`, `File Info`) |
| `gui_queue.blood` | Full-window 3-column Review Queue page, `PR & Issues` side panel tab, GitHub inline/panel thread cards, 4 PR/Queue frosted modals (`OpenPullRequest`, `PublishReview`, `ThreadAction`, `SnoozePrompt`), Start Page summary & Suggested Reviews |
| `gui_modals.blood` | Start Page + 14 frosted Liquid-Glass modals (Command Palette, Theme & Accent Studio, Comment Composer, Repo Search, Peek Definition, Worktree Switcher, Export Review, Settings with Updates & Queue, About with Updates card, Unsaved Drafts, plus PR/Queue modals) |
| `gui_app.blood` | Adaptive macOS (`84pt` inset) / Linux & Windows (`14pt` inset) Liquid-Glass shell, dual `⌘`/`Ctrl` keyboard map, desktop loop, 10-scene headless GPU screenshot harness |
| `main.blood` | CLI entrypoint (`[PATH]`, `--repo`, `--base`, `--view`, `--screenshots`, `--export`) |
| `tests.blood`, `diff_triage_tests.blood`, `store_export_tests.blood`, `ast_search_gui_tests.blood`, `pr_queue_updates_tests.blood`, `verify_tests.blood` | **132 tests** covering unit, edge-case, Git/SQLite, cross-platform paths, GitHub PRs, Review Queue, Ed25519 Auto-Updater, `ui.Scene` GUI rendering, and `pkg/verify` formal model checking / property tests / `@budget(max_heap_allocs: 0)` proofs |

## Key Invariants

1. **Read-only Git invariant:** Never execute mutating Git operations (`add`, `commit`, `checkout`, `reset`, `push`, `fetch`, `clean`) from `git_ops.blood` (except inside the isolated temporary demo fixture generator `create_demo_repo`).
2. **Line-shift-resilient hashing:** Hunk hashes depend strictly on `(path, normalized_removed, normalized_added)` — never line numbers.
3. **macOS window chrome:** Always use `ui.SurfaceMode.Standard { unified_toolbar: true, ... }` with an `84pt` left toolbar inset so AppKit traffic lights sit cleanly centered.
4. **Semantic diff preservation:** Accent colors tint chrome, focus rings, pills, selection gradients, and primary buttons — never override green additions, red deletions, or amber stale badges.

## Commands

Run from the repository root:

```sh
export PATH="$HOME/.blood/bin:$PATH"
blood check
blood lint
blood test
blood build
blood run -- /path/to/repo
blood run -- --screenshots assets
```
