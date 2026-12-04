#!/bin/sh
# Turns a terminal frame written by `snap_tui --svg` into a PNG of the same size.
#
#   tools/screenshots/svg-png.sh <frame.svg> <frame.png>
#
# The one way a terminal frame becomes an image: the `snap-ui` skill and render.sh both run
# this, so on one machine the same frame gives the same picture from either. It uses `sips`,
# which every Mac has; elsewhere `rsvg-convert` (librsvg). The frame is written at its final
# size, so nothing is scaled here. The letters are drawn in the machine's font.
set -eu

if [ $# -ne 2 ]; then
    echo "usage: svg-png.sh <frame.svg> <frame.png>" >&2
    exit 2
fi
[ -s "$1" ] || { echo "svg-png.sh: no frame at $1" >&2; exit 1; }

rm -f "$2"
if command -v sips >/dev/null 2>&1; then
    # sips reports a frame it cannot draw on stderr and still exits 0.
    sips -s format png "$1" --out "$2" >/dev/null || true
elif command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert "$1" -o "$2"
else
    echo "svg-png.sh: needs sips (macOS) or rsvg-convert (librsvg) to draw $1" >&2
    exit 1
fi
[ -s "$2" ] || { echo "svg-png.sh: no image was written to $2" >&2; exit 1; }
echo "wrote $2"
