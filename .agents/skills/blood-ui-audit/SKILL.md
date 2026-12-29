---
name: blood-ui-audit
description: >-
  Use when automating, driving, snapshot-testing, or visually auditing any Blood pkg/ui
  desktop app headlessly — using ui.Scene.input_with, ui.Tape, scene.rect_of,
  ui.SurfaceMode.Headless, present_offscreen, Window.screenshot, FakeShell, or OutlineText.
---

# Blood `pkg/ui` Headless Automation & Visual Audit

Blood's `pkg/ui` ships first-class headless driving and offscreen GPU rendering — no OS mouse/keyboard
automation or screen recording needed. Use this skill to build deterministic UI tests, replay input
tapes, capture Retina 2x GPU screenshots, and visually verify real layouts/interactions in any
Blood `pkg/ui` app.

## Two Layers of Automation

| Layer | Backend / Text | Speed | Use for |
|---|---|---|---|
| **Logic & allocation tests** (`blood test`) | `ui.FakeShell {}` + `ui.OutlineText {}` | ms | State transitions, focus/hover/scroll assertions, `ui.Tape` replay, frame kinds, a11y size, heap alloc checks |
| **GPU visual audit** (headless CLI mode) | `ui.Window.open(w, h, title, theme, ui.SurfaceMode.Headless { scale: .Retina2x })` | ~1–3 s | Exact typography, wrapping, clipping, glass/matte chrome, images, scrollbars, popovers, settled modal animations |

## Core `pkg/ui` Automation APIs

### 1. Drive inputs interactively (`ui.Scene.input_with`)

Routes one `ui.Input` event through the real hit-tester, focus router, scroll engine, and reducer:

- Pointer: `.Move { x, y }`, `.Down { x, y }`, `.Up { x, y }`, `.Cancel`
- Scroll: `.Wheel { x, y, dy, dx, phase, momentum_phase, precise }`, `.Pan { x, y, dy }`
- Keyboard & IME: `.Key { key: KeyIn, mods }`, `.Preedit { ... }`, `.Commit { text, composed }`
- Accessibility / direct ID: `.Focus { id }`, `.Activate { id }`, `.Voice { id }`
- Lifecycle: `.Resize { width, height }`, `.Tick { now_ns }`

```blood
scene.input_with(
    mut state,
    .Wheel { x: cx, y: cy, dy: 240.0, dx: 0.0, phase: .Changed, momentum_phase: .None, precise: true },
    draw,
    on,
)
```

### 2. Target real laid-out widgets (`scene.rect_of` & introspection)

Never hardcode pixel coordinates when driving clicks, hovers, drags, or wheel scrolls:

- `scene.rect_of(ui.key("root").child("list").child("row_1")) -> Option<ui.Rect>` — logical-point rect of the last presented frame
- `scene.hovered() -> ui.Id`, `scene.focused() -> ui.Id`, `scene.pressed() -> ui.Id`, `scene.drag_id() -> ui.Id`
- `scene.scroll_of(id) -> f32` — target vertical scroll offset
- `scene.scroll_range(x, y) -> Option<ui.engine.ScrollRange>` / `scene.scroll_range_below(x, y, before)` — live viewport & `most` scroll range

### 3. Replay deterministic input sequences (`ui.Tape`)

In `blood test`, `ui.Tape` replays a list of `ui.Input` steps one per frame and records frame
kinds, allocations, and a11y update sizes with zero recording allocation:

```blood
let tape = ui.Tape { steps: [
    .Move { x: cx, y: cy },
    .Down { x: cx, y: cy },
    .Up { x: cx, y: cy },
    .Tick { now_ns: 650_000_000u64 },
] }
let run = tape.run_with(mut scene, mut state, mut sh, ui.OutlineText {}, draw, on)
// Inspect: run.kinds, run.allocs, run.a11y, run.kinds_text(), run.a11y_text(), run.allocs_from(1)
```

For `ui.App<Msg>` implementations, use `tape.run(...)` instead of `tape.run_with(...)`.

### 4. Capture offscreen Retina 2x GPU PNGs

```blood
let sh = ui.Window.open(w, h, "Audit", ui.tokens.Theme.Dark, ui.SurfaceMode.Headless { scale: .Retina2x })
if !sh.is_open() { return 2u8 }
defer sh.close()
let scene = ui.Scene.new<Msg>(w, h)

// Warm frame -> settle animations -> present -> screenshot
scene.invalidate()
let k1 = scene.step_host_with(state, mut sh) { st, mut v => draw(st, mut v) }
let _ = sh.present_offscreen(mut scene, k1, true)

scene.input_with(mut state, .Tick { now_ns: scene.now_ns + 650_000_000u64 }, draw, on)
scene.invalidate()
let k2 = scene.step_host_with(state, mut sh) { st, mut v => draw(st, mut v) }
let _ = sh.present_offscreen(mut scene, k2, true)

let ok = sh.screenshot("/tmp/out.png")
```

## Recommended CLI Convention (`--audit` / `--snap` / `--list-scenes`)

For any `pkg/ui` app you iterate on visually, expose these opt-in CLI flags (all writing to `/tmp/`
by default so scratch frames are never committed):

- `--list-scenes` — prints supported scene names (source of truth)
- `--snap <PNG> --scene <NAME> [--theme <THEME>] [--size WxH]` — captures one named scene at
  exact dimensions
- `--audit <OUT_DIR>` (or `--audit <INPUT_DATA> <OUT_DIR>`) — drives a curated multi-step session
  against **real data** (not tiny mock fixtures):
  1. Dense/worst-case content (long lines, tables, embedded images)
  2. Real `.Wheel` scroll (verify scrollbars & offsets actually moved)
  3. Narrow viewport (e.g. `1024×720` in a dedicated headless window)
  4. Both Glass and solid Matte / Dark and Light themes
  5. Real `.Move` hover over a `scene.rect_of(...)` row to check popover placement & opacity
  6. Modals / sub-forms after `.Tick` settlement

For a working reference implementation in this repo, see `main.blood` and
`gui_app.blood` (`list_scenes`, `render_single_scene`, `run_audit`).

## Known `pkg/ui` Headless Pitfalls

- **Stale retained frames:** Whenever state is mutated *outside* `scene.input_with` (e.g. pumping
  async/sync messages), call `scene.invalidate()` before `scene.step_host_with(...)`. Identical PNG
  byte sizes across two audit shots are an immediate red flag for a stale frame.
- **Half-faded modals/transitions:** `fade_enter` and springs start at `0` on mount. Always advance
  `.Tick { now_ns: scene.now_ns + 650_000_000u64 }`, invalidate, and step/present again before
  calling `sh.screenshot(...)`.
- **GPU image lifetime:** Never release old `ui.ImageId` handles while a stale retained frame may
  still reference them; pair `sync_gpu_images` with an immediate replacement draw + present.
- **Resizing offscreen backing stores:** Open a separate `ui.Window.open(w, h, ..., Headless)` window
  when auditing a different viewport size (e.g. `1024×720`) so the backing store matches the layout.
- **`v.text` wrapping vs single-line runs:** `v.text(...)` wraps whenever an ancestor width cap is
  narrower than one line.
  - For wrapped rich inline lines, coalesce same-style runs and use `w: .Hug` on each line row
    (never `w: .Fill`).
  - For unwrapped syntax/code lines inside a clipped `.Fill` pane, use `Fixed x Fixed` `v.text_box`
    with `skip_text_measure: true` and `w: .Hug` inner rows.
- **Interactive overlay legibility:** Translucent glass popovers bleed underlying list text; give
  floating hover/tooltip cards high opacity (e.g. `0.97`).

## Verification Workflow

1. Build & test inside the app directory (`export PATH="$HOME/.blood/bin:$PATH"`):
   `blood check && blood lint && blood test && blood build --release -o /tmp/<app>-release`
2. Run `--audit` (or `--snap`) into `/tmp/<app>-audit` and check that every PNG exists and has a
   distinct size.
3. Visually inspect **every** PNG with `read_file` (`MediaResolution: "high"` for dense text,
   tables, or code; `"medium"` for overview shots). Check for clipping, overlap, mid-word wrapping,
   stale frames, scrollbar movement, and theme consistency.
4. Fix issues, rebuild, re-run the audit, and re-inspect affected frames. Keep scratch PNGs in
   `/tmp/` — only regenerate `<app>/assets/*.png` when updating README screenshots.
