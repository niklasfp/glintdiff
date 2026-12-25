# Command line

`glintdiff` is the terminal UI, the subcommands and the MCP server in one executable;
`glintdiff-gui` is the desktop app. Both take the same switches to choose what to review.

- [Commands](#commands)
- [Switches](#switches)

## Commands

Run bare, `glintdiff` opens the terminal UI. The subcommands are `summary`, `export`, `sync`,
`autolink`, `issue`, `ask`, `review`, `queue` and `mcp`; `glintdiff <command> --help` lists the
options of each.

```bash
# Launch the interactive terminal UI in the current repository
glintdiff

# Launch the native GPU desktop app
glintdiff-gui

# Review against a specific base ref or diff mode (the same switches work with glintdiff-gui)
glintdiff --base main --mode branch          # merge-base(base, HEAD) -> Working Tree (default)
glintdiff --mode committed                   # merge-base(base, HEAD) -> HEAD
glintdiff --mode uncommitted                 # HEAD -> Working Tree
glintdiff --mode commit --commit HEAD~1      # single commit
glintdiff --mode since-last-review           # per-file interdiff since last review pass
glintdiff --pr 123 --mode since-last-review  # what changed in a pull request since you last reviewed it
glintdiff-gui --mode commit --commit HEAD~1  # the same single-commit review in the desktop app

# Review a pull request without checking it out (the same switch works with glintdiff-gui)
glintdiff --pr 123                                     # a pull request of this repository's GitHub remote
glintdiff --pr https://github.com/owner/repo/pull/123  # by URL; /files, ?query and #fragment are fine
glintdiff --pr owner/repo#123 summary                  # with any subcommand

# Print branch review progress and triage breakdown (supports --json)
glintdiff summary
glintdiff summary --json

# Export open review feedback as Markdown, an actionable AI prompt, or JSON
glintdiff export --format ai-prompt
glintdiff export --format markdown --output review.md

# Issue link patterns (autolink references) of this repository
glintdiff autolink add PROJ- 'https://jira.example.com/browse/PROJ-<num>'
glintdiff autolink add T- 'https://tickets.example.com/<num>' --alphanumeric
glintdiff autolink import --github           # copy the GitHub repository's autolink references
glintdiff autolink import autolinks.json     # or a saved `gh api repos/OWNER/REPO/autolinks` or `autolink list --json`
glintdiff autolink list                      # every pattern, where it comes from and whether it counts
glintdiff autolink remove T-

# The same for all repositories, kept in config.toml; `add`, `list` and `remove` need no repository
glintdiff autolink add PROJ- 'https://jira.example.com/browse/PROJ-<num>' --all-repositories
glintdiff autolink list --all-repositories
glintdiff autolink remove PROJ- --all-repositories
glintdiff autolink import autolinks.json --all-repositories

# The issue this review belongs to, with every other reference, its link and where it was found
glintdiff issue
glintdiff issue pin PROJ-1234                # choose it by hand; `clear` for none, `auto` to deduce again

# Pick a pull request from the Review Queue and review it; needs no repository
glintdiff queue

# Check GitHub Releases for a newer Ed25519-signed release; needs no repository
glintdiff update
glintdiff update --channel prerelease --json

# Start the stdio MCP server for coding-agent review handoff
glintdiff mcp

# Ask the review assistant about the branch, or have it review and propose draft comments
glintdiff ask "Does the retry logic handle a dropped connection?" --file src/client.rs
glintdiff review
```

`glintdiff queue` draws the [Review Queue](features.md#the-review-queue-terminal-app) on the
whole screen and needs no repository, so it starts anywhere. `Enter` on a row looks for a clone
of its repository among the repositories GlintDiff has opened, fetches the pull request there as
`--pr` does, and opens its review in the same terminal; from then on it is the terminal UI, and
`Q` shows the queue again. The clones are found in the list of recent repositories, which the
desktop app and the terminal UI add to whenever they open a repository while
`[ui] remember_recent_repositories` is on ([Configuration](configuration.md#recent-repositories-state)):
open GlintDiff once in a repository for the queue to find it. `q` or `Esc` leaves, with status 0.
Of the switches it takes only `--theme`; `--repo`, `--pr`, `--base`, `--mode` and `--commit`
are refused, because the queue picks the repository and the pull request.

`glintdiff update` asks GitHub for the newest signed release and prints its version, its release
page and how to upgrade; it installs nothing. `--channel <stable|prerelease>` overrides
`[updates] channel` for this run, and `--json` prints the result as JSON. A manifest that is not
signed with a key this build trusts, or that is older than one already seen, is an error. While
every release is a prerelease, a check of the stable channel says that there is no stable release
yet and exits 0; `--channel prerelease` finds the alphas. See
[Updates and self-update support](install.md#updates-and-self-update-support).

`glintdiff sync` fetches the pull request and issue context of the branch from the providers
you have configured, as `S` does in the apps. What the issue commands find and link is
described in [Features](features.md#issue-links-and-the-reviews-issue), the assistant behind
`ask` and `review` in [Review assistant](assistant.md).

## Switches

Both apps take the same switches to choose what to review, with the same values, help text and errors. With `glintdiff` they can go before or after a subcommand.

| Switch | Meaning |
| --- | --- |
| `--repo <PATH>` | Path inside the Git repository (defaults to the current directory) |
| `--base <REF>` | Explicit base Git ref (overrides saved per-branch base / `origin/HEAD` / `main`) |
| `--mode <MODE>` | Initial diff mode: `branch` (default), `committed`, `uncommitted`, `commit`, `since-last-review` |
| `--commit <REV>` | Commit to review. Required by `--mode commit` and only valid with it |
| `--pr <PR>` | Pull request to review without checking it out: its number (`123`, `#123`), `owner/repo#123`, or its URL. See [Reviewing a pull request](pull-requests.md#reviewing-a-pull-request) |
| `--theme <THEME>` | Color theme for this run: `auto`, a built-in preset, or a custom theme name (see [Configuration](configuration.md)) |
| `--view <VIEW>` | Which view the interactive app opens in: `review` (default) or `repo` (the read-only repository browser). The subcommands do not take it |

An unknown `--mode` value, a switch without its value, and `--commit` without `--mode commit` (or the reverse) are errors in both apps. So is `--pr` with `--mode uncommitted`: a pull request is reviewed without the working tree. With `--pr`, `--mode since-last-review` and `--mode commit --commit <REV>` start the review with [that part of it](pull-requests.md#since-your-last-review) shown. `glintdiff export` of a part says which part it is and counts the files of the whole pull request (`progress` in the JSON). `glintdiff summary` then lists the files of that part, counts those of the whole pull request, and says what lies outside of it (`shown` in the JSON). `--view` opens a view of the interactive app and is refused by every subcommand, including `queue`. `update` opens no review and refuses every switch that chooses one.

Each app also has switches of its own: `glintdiff` has its subcommands, and `glintdiff-gui` has `--mcp` (serve the review tools over stdio instead of opening a window) and `--renderer <auto|gpu|cpu>` (how the window draws for this run, before the `[ui] renderer` setting and after the `RUNE_CPU_FIRST` variable: see [How the desktop app draws](configuration.md#how-the-desktop-app-draws); refused with `--mcp`), and passes anything it does not know on to Rune, such as `--snap` and `--scene`, which only a build with the `tooling` feature has ([Development](development.md#screenshots-and-the-hero-image)). `--help` lists them.
