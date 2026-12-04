#!/bin/bash
# Builds GlintDiff.app and the release archive that holds it.
#
#   packaging/macos/package.sh
#
# builds the release `glintdiff-gui` for this Mac and writes
#
#   dist/GlintDiff.app
#   dist/glintdiff-gui-v<version>-<target>.zip
#
# The release workflow runs this same script. It uses only cargo and tools that ship with macOS
# (sips, iconutil, plutil, codesign, ditto).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
GUI_CRATE="${ROOT}/crates/glintdiff-gui"
APP_NAME="GlintDiff"
EXECUTABLE="glintdiff-gui"

usage() {
  cat <<'EOF'
Usage: packaging/macos/package.sh [--target <TRIPLE>] [--binary <PATH>] [--out <DIR>]

Builds the release glintdiff-gui and wraps it in GlintDiff.app: Info.plist, an icon made from
assets/glintdiff-icon.svg, an ad-hoc signature, and a zip that keeps the signature intact.

  --target <TRIPLE>  Rust target to build and to name the archive after (default: this Mac's)
  --binary <PATH>    Package this glintdiff-gui executable instead of building one
  --out <DIR>        Where GlintDiff.app and the zip are written (default: dist)

The bundle carries the version the executable reports: GLINTDIFF_VERSION when it is set, else
the version in crates/glintdiff-gui/Cargo.toml.
EOF
}

die() {
  echo "package.sh: $*" >&2
  exit 1
}

TARGET=""
BINARY=""
OUT="${ROOT}/dist"
while [ $# -gt 0 ]; do
  case "$1" in
    --target | --binary | --out)
      [ $# -ge 2 ] || die "$1 needs a value"
      case "$1" in
        --target) TARGET="$2" ;;
        --binary) BINARY="$2" ;;
        --out) OUT="$2" ;;
      esac
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      die "unknown argument: $1"
      ;;
  esac
done

[ "$(uname -s)" = "Darwin" ] || die "an app bundle can only be built on macOS"

# Without --target, cargo builds for this Mac and leaves the target out of the output path.
BUILD_TARGET="${TARGET}"
if [ -z "${TARGET}" ]; then
  TARGET="$(rustc -vV | sed -n 's/^host: //p')"
  [ -n "${TARGET}" ] || die "could not read this Mac's Rust target from rustc"
fi
# The version the executable reports, by the same rule as `glintdiff_core::APP_VERSION`.
CRATE_VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\(.*\)"/\1/p' "${GUI_CRATE}/Cargo.toml" | head -n 1)"
VERSION="${GLINTDIFF_VERSION:-${CRATE_VERSION}}"
[ -n "${VERSION}" ] || die "could not read the version from ${GUI_CRATE}/Cargo.toml"

if [ -z "${BINARY}" ]; then
  # Where cargo builds is configurable, so cargo is asked. plutil reads the JSON answer.
  TARGET_DIR="$(cargo metadata --format-version 1 --no-deps --locked --manifest-path "${GUI_CRATE}/Cargo.toml" |
    plutil -extract target_directory raw -o - -)" || die "could not read the build directory from cargo"
  if [ -n "${BUILD_TARGET}" ]; then
    cargo build --manifest-path "${GUI_CRATE}/Cargo.toml" --release --locked --target "${BUILD_TARGET}"
    BINARY="${TARGET_DIR}/${BUILD_TARGET}/release/${EXECUTABLE}"
  else
    cargo build --manifest-path "${GUI_CRATE}/Cargo.toml" --release --locked
    BINARY="${TARGET_DIR}/release/${EXECUTABLE}"
  fi
fi
[ -x "${BINARY}" ] || die "${BINARY} is not an executable"

# The bundle must not claim a version the executable does not report.
REPORTED="$("${BINARY}" --version | awk '{ print $2 }')" ||
  die "${BINARY} could not be run to read its version"
[ "${REPORTED}" = "${VERSION}" ] ||
  die "${BINARY} reports version '${REPORTED}', expected '${VERSION}'"

# The oldest macOS the build runs on, as the compiler sees it (it honours MACOSX_DEPLOYMENT_TARGET).
MIN_MACOS="$(rustc --target "${TARGET}" --print deployment-target | sed 's/^.*=//')"
[ -n "${MIN_MACOS}" ] || die "could not read the macOS deployment target from rustc"

WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

APP="${WORK}/${APP_NAME}.app"
mkdir -p "${APP}/Contents/MacOS" "${APP}/Contents/Resources"
cp "${BINARY}" "${APP}/Contents/MacOS/${EXECUTABLE}"
chmod 755 "${APP}/Contents/MacOS/${EXECUTABLE}"
cp "${ROOT}/LICENSE" "${APP}/Contents/Resources/LICENSE"

# Info.plist: the committed template with this build's versions.
PLIST="${APP}/Contents/Info.plist"
cp "${ROOT}/packaging/macos/Info.plist" "${PLIST}"
# Finder shows the short version, so it carries the whole version, prerelease suffix included.
# The bundle version must be numeric, so it is the X.Y.Z part.
plutil -replace CFBundleShortVersionString -string "${VERSION}" "${PLIST}"
plutil -replace CFBundleVersion -string "${VERSION%%-*}" "${PLIST}"
plutil -replace LSMinimumSystemVersion -string "${MIN_MACOS}" "${PLIST}"
plutil -lint "${PLIST}" >/dev/null
[ "$(plutil -extract CFBundleExecutable raw "${PLIST}")" = "${EXECUTABLE}" ] ||
  die "CFBundleExecutable in packaging/macos/Info.plist must be ${EXECUTABLE}"

# AppIcon.icns: every standard size at both scales, each rendered from the SVG.
ICON_SOURCE="${ROOT}/assets/glintdiff-icon.svg"
ICONSET="${WORK}/AppIcon.iconset"
mkdir -p "${ICONSET}"
render_icon() {
  local pixels="$1" file="${ICONSET}/$2"
  sips -s format png -z "${pixels}" "${pixels}" "${ICON_SOURCE}" --out "${file}" >/dev/null
  [ "$(sips -g pixelWidth "${file}" | awk '/pixelWidth/ { print $2 }')" = "${pixels}" ] ||
    die "sips did not render ${ICON_SOURCE} at ${pixels} px"
}
for size in 16 32 128 256 512; do
  render_icon "${size}" "icon_${size}x${size}.png"
  render_icon "$((size * 2))" "icon_${size}x${size}@2x.png"
done
iconutil --convert icns --output "${APP}/Contents/Resources/AppIcon.icns" "${ICONSET}"

# An ad-hoc signature seals the bundle. It is not a Developer ID signature and the app is not
# notarized, so Gatekeeper still asks on the first launch of a downloaded copy.
codesign --force --sign - --timestamp=none "${APP}"

# ditto keeps the bundle layout and the signature; plain `zip` does not.
ARCHIVE="${EXECUTABLE}-v${VERSION}-${TARGET}.zip"
ditto -c -k --norsrc --keepParent "${APP}" "${WORK}/${ARCHIVE}"

# What a user gets after unzipping must still be sealed and carry the right version.
ditto -x -k "${WORK}/${ARCHIVE}" "${WORK}/unzipped"
UNZIPPED="${WORK}/unzipped/${APP_NAME}.app"
codesign --verify --deep --strict "${UNZIPPED}" ||
  die "the signature did not survive the zip"
[ "$(plutil -extract CFBundleShortVersionString raw "${UNZIPPED}/Contents/Info.plist")" = "${VERSION}" ] ||
  die "the zipped bundle does not carry version ${VERSION}"

mkdir -p "${OUT}"
rm -rf "${OUT:?}/${APP_NAME}.app" "${OUT:?}/${ARCHIVE}"
mv "${APP}" "${OUT}/${APP_NAME}.app"
mv "${WORK}/${ARCHIVE}" "${OUT}/${ARCHIVE}"

echo "${OUT}/${APP_NAME}.app"
echo "${OUT}/${ARCHIVE}"
