# GlintDiff (Blood Desktop GUI) — Keybindings

## Global Shortcuts

| Key | Action |
| --- | --- |
| `⌘K` / `Ctrl+K` / `/` | Open Command Palette (fuzzy jump to files, AST symbols, and commands) |
| `⌘O` / `Ctrl+Shift+O` | Open Repository via native folder picker |
| `⇧⌘F` / `Ctrl+Shift+F` | Search Repository (literal or regex, case-sensitive toggle) |
| `⌘F` / `Ctrl+F` | In-File Find bar (Source view) |
| `⌘,` / `Ctrl+,` | Open Settings |
| `⌘+` / `⌘-` (`Ctrl+` / `Ctrl-`) | Increase / decrease code font size |
| `⌘R` / `Ctrl+R` / `r` | Reload Git repository and working tree |
| `T` | Cycle surface Theme Mode (`Dark Glass` → `Midnight Obsidian` → `Light Glass` → `Warm Paper`) |
| `A` | Cycle Accent Color (`Glint Indigo` → `Electric Blue` → `Mint Emerald` → `Blood Crimson` → `Solar Amber` → `Arctic Cyan` → `Neon Rose` → `Royal Violet`) |
| `Esc` | Close active modal, close Find bar, exit Browse-at-Ref, or return from Start Page |

## Workspace & Pane Navigation

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` | Cycle keyboard focus across `Navigator` → `Main` → `Side Panel` |
| `b` | Toggle Left Navigator pane |
| `i` | Toggle Right Side Panel |
| `\` | Toggle between **Review View** and **Repo View** |
| `1` / `2` / `3` / `]` | Select / cycle Side Panel tabs (`Comments` / `AST` / `PR & Issues` in Review View; `AST` / `File Info` in Repo View) |
| `j` / `k` (`↓` / `↑`) | Move cursor in focused pane |
| `PageDown` / `PageUp` | Page scroll in focused pane |
| `g` / `G` | Jump to top / bottom |
| `Ctrl-o` / `Ctrl-i` | Jump back / forward in navigation history |

## GitHub PR & Review Queue

| Key | Action |
| --- | --- |
| `Q` | Toggle full-window **Review Queue** page |
| `#` | Open **Pull Request…** modal (`#123` or GitHub PR URL) |
| `P` | Open **Publish Review…** modal (`COMMENT` / `APPROVE` / `REQUEST_CHANGES`) |
| `N` | Open next cloned PR in the active Review Queue view |
| `S` / `u` | Snooze / unsnooze selected Review Queue PR |
| `H` | Sync active Pull Request from GitHub (`gh`) |

## Review & Diff Controls

| Key | Action |
| --- | --- |
| `n` / `p` | Next / previous diff hunk |
| `v` / `V` | Toggle file `Reviewed` / cycle file status (`Unreviewed` → `Reviewed` → `Flagged` → `Question`) |
| `x` | Toggle hunk `Reviewed` |
| `c` | Open Comment Composer on cursor line (`nit: `, `blocker: `, `change (blocking): ` auto-select labels) |
| `s` | Toggle `Split` / `Unified` diff layout |
| `w` | Toggle ignore whitespace (`-w`) |
| `F` | Toggle Full File context expansion |
| `o` | Toggle `Diff` / `Source` view |
| `M` | Toggle rendered `Preview` (Markdown / Mermaid / Image compare) |
| `t` | Cycle Navigator grouping (`Triage` → `Tree` → `Churn` → `Path` → `Unreviewed`) |
| `a` | Toggle Navigator scope (`Changed` ↔ `All Files`) |
| `B` | Toggle live Git Blame gutter (Repo View Source) |
| `K` | Peek Definition of identifier on cursor line |
| `I` / `<` / `>` | Cycle Image Comparison mode (`2-up` / `Swipe` / `Onion Skin` / `Difference`) / nudge slider |
| `e` | Open focused file at cursor line in external editor |
