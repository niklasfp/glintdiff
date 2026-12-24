#!/bin/sh
# Renders the permanent images of the repository's front page.
#
#   tools/screenshots/render.sh           the screenshots under assets/screenshots/
#   tools/screenshots/render.sh --hero    only the README hero, dark and light
#                                         (assets/hero.png, assets/hero-light.png, 1600x900)
#                                         and the GitHub social preview
#                                         (assets/social-preview.png, 1280x640)
#
# The screenshots are headless renders of a demo repository that `snap_tui --demo-repo`
# builds in a temporary directory (crates/glintdiff-tui/examples/support/demo_repo.rs), so
# they never read this repository's review database. The terminal frames are drawn by
# svg-png.sh, as for the snap-ui skill. The hero and the social preview are
# assets/hero.html, which lays out the app icon, the name and two of the screenshots that are
# already there, drawn by a Chromium-based browser in headless mode.
#
# Needs cargo, git and what svg-png.sh needs; --hero needs a Chromium-based browser (Chrome,
# Chromium or Edge) instead. Set CHROME to its executable when it is not found. Opt-in:
# nothing here runs in `cargo test` or in CI.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
hero=0

while [ $# -gt 0 ]; do
    case "$1" in
        --hero) hero=1; shift ;;
        -h|--help) sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "render.sh: unknown option '$1'" >&2; exit 2 ;;
    esac
done

find_chrome() {
    if [ -n "${CHROME:-}" ]; then
        echo "$CHROME"
        return
    fi
    for app in "Google Chrome" "Chromium" "Microsoft Edge"; do
        candidate="/Applications/$app.app/Contents/MacOS/$app"
        if [ -x "$candidate" ]; then
            echo "$candidate"
            return
        fi
    done
    for name in google-chrome chromium chromium-browser microsoft-edge; do
        if command -v "$name" >/dev/null 2>&1; then
            command -v "$name"
            return
        fi
    done
}

# One page as a PNG: <output> <width> <height> <device scale factor> <file URL>. Headless
# Chrome does not always fail when it cannot write, so the file is checked.
shot() {
    rm -f "$1"
    "$chrome" --headless --disable-gpu --hide-scrollbars \
        --default-background-color=00000000 --force-device-scale-factor="$4" \
        --window-size="$2,$3" --screenshot="$1" "$5" >/dev/null 2>&1 || true
    [ -s "$1" ] || { echo "render.sh: the browser wrote no image to $1" >&2; exit 1; }
    echo "wrote $1"
}

cd "$root"
shots="$root/assets/screenshots"

if [ "$hero" -eq 1 ]; then
    chrome=$(find_chrome)
    if [ -z "$chrome" ]; then
        echo "render.sh: no Chromium-based browser found; set CHROME to the executable of one" >&2
        exit 1
    fi
    shot "$root/assets/hero.png" 1600 900 1 "file://$root/assets/hero.html"
    shot "$root/assets/hero-light.png" 1600 900 1 "file://$root/assets/hero.html#light"
    shot "$root/assets/social-preview.png" 1280 640 1 "file://$root/assets/hero.html"
else
    work=$(mktemp -d "${TMPDIR:-/tmp}/glintdiff-screenshots.XXXXXX")
    trap 'rm -rf "$work"' EXIT
    trap 'exit 130' INT TERM
    demo="$work/checkout"

    # The renders use the built-in settings, whatever this machine has configured.
    GLINTDIFF_CONFIG="$work/config.toml"
    export GLINTDIFF_CONFIG

    # Both apps run through cargo, so the executables are the ones built from this checkout
    # wherever cargo puts them.
    tui() {
        cargo run --quiet --locked -p glintdiff-tui --example snap_tui -- "$@"
    }
    gui() {
        cargo run --quiet --locked --manifest-path crates/glintdiff-gui/Cargo.toml \
            --features tooling -- "$@"
    }

    tui --demo-repo "$demo"

    # A terminal frame: <scene> <file name>, drawn the way the snap-ui skill draws one.
    tui_shot() {
        svg="$work/$2.svg"
        tui --repo "$demo" --scene "$1" --cols 156 --rows 40 --svg "$svg" >/dev/null
        "$root/tools/screenshots/svg-png.sh" "$svg" "$shots/$2.png"
    }

    # A desktop window: <scene> <theme> <file name>.
    gui_shot() {
        rm -f "$shots/$3.png"
        # Rune reports frame timings on stderr; they are shown only when the render fails.
        gui --repo "$demo" --snap "$shots/$3.png" --scene "$1" --theme "$2" \
            --size 1320x820 --scale 2 >"$work/gui.log" 2>&1 || {
            cat "$work/gui.log" >&2
            echo "render.sh: glintdiff-gui failed on scene $1" >&2
            exit 1
        }
        [ -s "$shots/$3.png" ] || { echo "render.sh: no image for scene $1" >&2; exit 1; }
        echo "wrote $shots/$3.png"
    }

    mkdir -p "$shots"
    tui_shot split tui-split
    tui_shot pr tui-pr
    gui_shot diff dark gui-diff-dark
    gui_shot comments dark gui-comments-dark
    gui_shot overview-pull-request light gui-pr-light
    gui_shot outline light gui-symbols-light
    gui_shot palette dark gui-palette-dark
    gui_shot preview-markdown dark gui-preview-dark
fi
