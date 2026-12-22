---
name: snap-ui
description: Use when a change affects how the glintdiff TUI or GUI looks and it needs a visual check or screenshots for a PR, or when asked to snapshot, screenshot, or render a scene headlessly.
---

# Snap UI

Renders headless TUI and GUI scenes for the changed feature, checks them by eye, and hands back
paths ready to attach to a PR.

All output goes to a directory of your own, written `<out>` below: `/tmp/glintdiff-snaps/<branch>`,
with each `/` of the branch name replaced by `-` (`/tmp/glintdiff-snaps/fix-gui-focus`). Several
agents work on this machine at once, each in its own worktree, and files at a shared path get
overwritten by the next one. Never write snapshots into the repository; `AGENTS.md`
("PRs, Labels & Screenshot Attachments") forbids committing review screenshots. The permanent
screenshots under `assets/screenshots/` are not made with this skill: `tools/screenshots/render.sh`
renders them (see `docs/development.md`).

## Steps

Run everything from the repository root.

1. **Prepare the output directory:** `mkdir -p <out>`

2. **List the scenes.** These commands are the source of truth for scene names:

   ```bash
   cargo run -p glintdiff-tui --locked --example snap_tui -- --list-scenes
   cargo run --manifest-path crates/glintdiff-gui/Cargo.toml --locked --features tooling -- --repo . --list-scenes
   ```

   The desktop app renders scenes only with `--features tooling`: without it a debug build has
   none of these switches either, and shipped builds never have them.

3. **Pick the scenes that show the change.** If no scene shows it, add one: the `SCENES` list and
   its `match` arm in `crates/glintdiff-tui/examples/snap_tui.rs`, and `SCENES` in
   `crates/glintdiff-gui/src/lib.rs`.

4. **Render each TUI scene** to SVG:

   ```bash
   cargo run -p glintdiff-tui --locked --example snap_tui -- \
     --repo . --scene <scene> --cols 156 --rows 36 --svg <out>/tui-<scene>.svg
   ```

5. **Render each GUI scene** to PNG, once per theme (`dark` and `light`):

   ```bash
   cargo run --manifest-path crates/glintdiff-gui/Cargo.toml --locked --features tooling -- \
     --repo . --snap <out>/gui-<scene>-<theme>.png \
     --scene <scene> --theme <theme> --size 1320x820 --scale 2
   ```

6. **Make a PNG of each TUI SVG**, next to it, for viewing and attaching:

   ```bash
   tools/screenshots/svg-png.sh <out>/tui-<scene>.svg <out>/tui-<scene>.png
   ```

   This is the one way a terminal frame becomes an image; `tools/screenshots/render.sh` draws the
   README screenshots with the same script, so the same `snap_tui` arguments give the same image
   from both. Do not convert the SVG with anything else. The script uses `sips` on macOS and
   `rsvg-convert` elsewhere. If neither is there, say so and hand back the SVG paths.

7. **Look at every PNG** with an image-capable file reader. For each one confirm: the changed
   feature is visible in the frame, no text is clipped or overlapping, and both GUI themes are
   legible. A frame that does not show the change is not evidence; pick another scene or fix it.

## Scenes use the real diff

`--repo .` renders the current branch against its base, working tree included. On a branch with no
changed files the navigator and diff panes are empty. That is expected, not a rendering bug.

## Letting someone try the app

A scene is a still frame. When someone should try a change in the running desktop app, start it
detached, in a session of its own: a process started as a child of your shell is killed when your
turn ends.

```bash
# Linux
setsid -f crates/glintdiff-gui/target/debug/glintdiff-gui --repo <repository>

# macOS, which has no setsid
perl -MPOSIX -e 'fork and exit; setsid; exec @ARGV' -- \
  crates/glintdiff-gui/target/debug/glintdiff-gui --repo <repository>
```

Point `--repo` at the repository they should look at, say how to quit it, and do not leave more
than one running.

## Output

List each file as a ready-to-use attach argument with alt text that says what the image shows:

```text
--attach '<out>/gui-settings-dark.png#GUI Settings panel, dark theme'
--attach '<out>/tui-settings.png#TUI Settings panel'
```

These go into the PR description through `gh pr create` or `gh pr edit` (see the `ship-pr` skill).
