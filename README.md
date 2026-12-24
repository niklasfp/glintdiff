# GlintDiff

GlintDiff is a Git branch review tool for the terminal and the desktop, made for reviewing the work of coding agents round after round.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="assets/hero-light.png">
  <img alt="GlintDiff logo and name above the terminal UI and the desktop app showing the same review" src="assets/hero.png">
</picture>

Mark files or single hunks as reviewed. When the branch changes again, because an agent made follow-up edits or a commit landed, only the hunks that changed go stale; everything else stays reviewed, even when its line numbers shift. Comments you leave on lines and hunks go back to the agent as a prompt or over MCP.

Two apps share one engine and one review state, kept in `.git/glintdiff.db`:

| App | What it is |
| --- | --- |
| **`glintdiff`** | Terminal UI that runs anywhere, SSH included, with CLI subcommands and an MCP server |
| **`glintdiff-gui`** | Native desktop app for macOS, Linux and Windows |

## Install

Prebuilt archives for macOS, Linux and Windows are on the [latest release](https://github.com/niklasfp/glintdiff/releases/latest); [Installing and starting](docs/install.md#release-archives) describes what each platform gets. To build from source, see [below](#install-from-source).

On an Apple silicon Mac, this installs the desktop app from that release:

```bash
curl -fsSL https://raw.githubusercontent.com/niklasfp/glintdiff/main/packaging/macos/install.sh | sh
```

A prerelease is not the latest release. This selects one:

```bash
curl -fsSL https://raw.githubusercontent.com/niklasfp/glintdiff/main/packaging/macos/install.sh | GLINTDIFF_VERSION=v0.1.0-alpha.7 sh
```

A copy downloaded in a browser is quarantined, and macOS then refuses to open it. After moving `GlintDiff.app` to Applications:

```bash
xattr -dr com.apple.quarantine /Applications/GlintDiff.app
```

A downloaded `glintdiff` binary carries the same flag: `xattr -dr com.apple.quarantine glintdiff`. [First run on macOS](docs/install.md#first-run-on-macos) also covers allowing it from System Settings.

### Install from source

Requires Rust (2024 edition).

```bash
# Terminal UI + CLI + MCP server (`glintdiff`)
cargo install --locked --path crates/glintdiff-cli

# Native GPU desktop app (`glintdiff-gui`)
cargo install --locked --path crates/glintdiff-gui
```

## Everyday use

Run either app inside a Git repository. It reviews the checked-out branch against its base.

```bash
glintdiff                                   # the terminal UI
glintdiff-gui                               # the desktop app
open -n -a GlintDiff --args --repo "$PWD"   # the macOS app bundle, for the repository you are in

glintdiff --base main                       # review against another base
glintdiff --pr 123                          # review a pull request without checking it out

glintdiff summary                           # review progress and the triage groups
glintdiff export --format ai-prompt         # your open comments as a prompt for a coding agent
glintdiff mcp                               # serve the review to a coding agent over MCP
```

In the terminal UI, `j` / `k` move, `v` marks a file reviewed and `x` a hunk, `c` writes a comment, `i` opens the side panel, and `?` shows the key map. After the agent has changed the branch, press `r`: what you reviewed is still reviewed, and the files with stale hunks are grouped at the top. The desktop app has most of the same keys, and `⌘K` / `Ctrl+K` lists what it can do.

## What you get

| Terminal UI (`glintdiff`) | Desktop app (`glintdiff-gui`) |
| --- | --- |
| ![GlintDiff terminal UI with a side-by-side diff, one stale hunk and an addressed comment](assets/screenshots/tui-split.png) | ![GlintDiff desktop app in the dark theme with the same review](assets/screenshots/gui-diff-dark.png) |

- **Stale-hunk tracking.** A hunk is identified by its content, not its line numbers, so a new edit turns only the hunks it touched `Stale`.
- **Since Last Review Pass.** One diff mode shows only what changed in a file since you reviewed it.
- **File triage.** Changed files grouped as `Stale / Flagged`, `Source`, `Tests`, `Config & Build`, `Docs` and `Generated / Lockfiles / Binary`, or shown as a tree or a flat list.
- **Split and unified diffs** with word-level changes, expandable context, syntax highlighting and an outline of the changed symbols.
- **Previews.** Markdown and images rendered in place, a changed image compared side by side, by swipe, onion skin or pixel difference; a submodule pointer change is a row of its own.
- **Issue and pull request context.** Issue keys in branch names, commits and pull request text become links, and the pull request's description, checks and threads sit beside the review.
- **Pull requests without a checkout.** `--pr` fetches a pull request and reviews it without touching your working tree.
- **Several reviews at hand.** The desktop app keeps open pull requests, worktrees and comparisons in a strip, each where you left it, and Home lists the pull requests that wait for you.
- **Comments and agent handoff.** `blocker`, `change`, `question` and `nit` comments on lines and hunks, exported or served over MCP. Agents can reply and mark a comment addressed; only you resolve it.
- **Review assistant.** Optional: ask about a hunk or have a file reviewed, on Claude Code, an ACP agent, the Anthropic API or an OpenAI-compatible server.
- **Read-only on Git.** GlintDiff never changes your files, index or branches, and linked worktrees share one review state.

[Features](docs/features.md) describes each of these, with more screenshots.

## Documentation

| Page | What it covers |
| --- | --- |
| [Features](docs/features.md) | What each feature does and where its limits are |
| [Keybindings](docs/keybindings.md) | Every key of the terminal UI and the desktop app |
| [Command line](docs/cli.md) | The switches both apps take, and the `glintdiff` subcommands |
| [Configuration](docs/configuration.md) | `config.toml`, themes, fonts, preview defaults, environment variables |
| [Pull requests](docs/pull-requests.md) | Reviewing a pull request by number or URL, what is read from the host, and publishing a review |
| [Review assistant](docs/assistant.md) | The backends, how to set one up, and what the assistant may do |
| [Installing and starting](docs/install.md) | Release archives, macOS first run, the shell environment of the desktop app, the Linux desktop entry |
| [Development](docs/development.md) | Workspace layout, architecture, building, packaging, benchmarks, how the screenshots are rendered |

Contributors and coding agents: the rules for changes are in [AGENTS.md](AGENTS.md), and the architecture is in [docs/development.md](docs/development.md#architecture).

## License

MIT. See [LICENSE](LICENSE).
