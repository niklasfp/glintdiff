---
name: ship-pr
description: Use when work in the glintdiff repo is ready to be committed and published as a pull request, or when asked to ship, open, or update a PR for the current changes.
---

# Ship PR

Takes finished changes to a labelled pull request that is ready for review. The rules themselves
live in `AGENTS.md` ("Commits & PRs", "PRs, Labels & Screenshot Attachments", "Frontend Parity");
this skill is the order to apply them in.

## Steps

1. **Branch off `origin/main`.** Never commit on `main`. For new work:

   ```bash
   git fetch origin main
   git switch -c <type>/<short-topic> origin/main
   ```

   If the work is already on a topic branch, stay on it.

2. **Commit** with a Conventional Commit subject that has a scope, such as
   `feat(settings): …` or `fix(gui): …`. Stage only files that belong to the change: no snapshots,
   no machine-local files.

3. **Run the `verify` skill.** If any step fails, fix it and run `verify` again before going on.

4. **If the change is visible in the TUI or GUI, run the `snap-ui` skill** and keep its
   `--attach` arguments.

5. **Push:** `git push -u origin HEAD`

6. **Choose labels.** Run `gh label list` and use only labels it prints. Take one area label per
   matching path and at least one type label:

   | Changed path | Label |
   | --- | --- |
   | `crates/glintdiff-core/` | `area: core` |
   | `crates/glintdiff-tui/`, `crates/glintdiff-cli/` | `area: tui` |
   | `crates/glintdiff-gui/` | `area: gui` |
   | `crates/glintdiff-mcp/`, `tools/mcp-inspector/` | `area: mcp` |
   | `providers/`, `provider_setup.rs` | `area: providers` |
   | `.github/` | `ci` |
   | `*.md`, `docs/` | `documentation` |
   | only `Cargo.lock` files | `dependencies` |

   | Commit type | Type label |
   | --- | --- |
   | `feat` | `enhancement` |
   | `fix` | `bug` |
   | `docs` | `documentation` |
   | `test` | `testing` |
   | `ci` | `ci` |
   | `perf` | `performance` |
   | `chore(deps)` | `dependencies` |

   If no existing label fits a category that matters, follow the label rule in `AGENTS.md`.

7. **Write the PR body** to `<out>/pr-body.md`, where `<out>` is your own snapshot directory as
   the `snap-ui` skill defines it (`/tmp/glintdiff-snaps/<branch>`, each `/` of the branch name
   replaced by `-`). Never use a path shared between branches such as
   `/tmp/glintdiff-snaps/pr-body.md`: several agents ship from this machine at once and would
   overwrite each other's PR body. The parts, in order:

   - `## Why`: the problem, in a few sentences.
   - `## What changes`: what a user or contributor will notice. If a user-facing feature ships in
     only one frontend, say so here.
   - `## Screenshot`: only if step 4 ran. Reference each image by file name, for example
     `![TUI Settings panel](tui-settings.png)`. `gh` resolves the name against the body file's
     directory and rewrites it to the uploaded asset.
   - `## Verification`: the `verify` report, step by step, including anything skipped or not
     covered.
   - `Closes #<issue>` when the PR resolves an issue.

8. **Open the PR as a draft.** The title is the Conventional Commit subject; it becomes the
   squash-merge commit subject.

   ```bash
   gh pr create --draft --base main \
     --title "feat(settings): add font size control" \
     --body-file <out>/pr-body.md \
     --label enhancement --label "area: tui" --label "area: gui" \
     --attach '<out>/tui-settings.png#TUI Settings panel'
   ```

   Screenshots go in the description through `--attach`. If the PR already exists, update it with
   `gh pr edit --body-file … --attach …`. Do not post them as a follow-up comment and do not commit
   them.

9. **Mark it ready** once `verify` is green: `gh pr ready`. CI skips draft PRs, so this is what
   starts it. Then run `gh pr checks`. A PR that touches only Markdown, `docs/`, `assets/`,
   `tools/` or `LICENSE` starts no CI run at all.

## Report

Give the PR URL, the labels applied, the `verify` result, and the CI state.
