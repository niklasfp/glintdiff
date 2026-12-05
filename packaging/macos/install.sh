#!/bin/sh
# Installs the GlintDiff desktop app from a GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/niklasfp/glintdiff/main/packaging/macos/install.sh | sh
#
# The steps are all inside main. A download that stops halfway never reaches the
# call at the bottom, so a partial script does not change the machine.
#
# GLINTDIFF_VERSION selects a tag (v0.1.0 or 0.1.0). Unset, the latest release is used.

main() {
  set -eu

  fail() {
    printf 'install.sh: %s\n' "$1" >&2
    exit 1
  }

  [ "$(uname -s)" = "Darwin" ] || fail "this installs the macOS app"
  [ "$(uname -m)" = "arm64" ] ||
    fail "the desktop app is built for Apple silicon. Build it from source on this Mac."

  repo="niklasfp/glintdiff"
  releases="https://github.com/${repo}/releases"

  if [ -n "${GLINTDIFF_VERSION:-}" ]; then
    tag="${GLINTDIFF_VERSION}"
    case "$tag" in
      v*) ;;
      *) tag="v${tag}" ;;
    esac
  else
    latest="$(curl -fsSL -o /dev/null -w '%{url_effective}' "${releases}/latest")" ||
      fail "there is no release yet. Build from source."
    case "$latest" in
      */releases/tag/v*) tag="${latest##*/}" ;;
      *) fail "there is no release yet. Build from source." ;;
    esac
  fi
  case "$tag" in
    *[!A-Za-z0-9._-]*) fail "the version is not a release tag" ;;
  esac

  archive="glintdiff-gui-${tag}-aarch64-apple-darwin.zip"
  base="${releases}/download/${tag}"
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT

  printf 'Downloading %s\n' "$archive"
  curl -fL --progress-bar -o "${work}/${archive}" "${base}/${archive}" ||
    fail "could not download ${archive}"
  curl -fsSL -o "${work}/SHA256SUMS.txt" "${base}/SHA256SUMS.txt" ||
    fail "the release has no SHA256SUMS.txt"

  # The release workflow writes this file with sha256sum: the hash, then the name.
  want="$(awk -v name="$archive" '$2 == name || $2 == "*" name { print $1; exit }' \
    "${work}/SHA256SUMS.txt")"
  [ -n "$want" ] || fail "SHA256SUMS.txt has no line for ${archive}"
  got="$(shasum -a 256 "${work}/${archive}" | awk '{ print $1 }')"
  [ "$got" = "$want" ] || fail "the download does not match the published checksum"

  ditto -x -k "${work}/${archive}" "${work}/unpacked"
  [ -d "${work}/unpacked/GlintDiff.app" ] || fail "the archive does not contain GlintDiff.app"

  if [ -w /Applications ]; then
    dest="/Applications"
  else
    dest="${HOME}/Applications"
    mkdir -p "$dest"
  fi

  if pgrep -x glintdiff-gui >/dev/null 2>&1; then
    fail "quit GlintDiff, then run this again"
  fi

  rm -rf "${dest}/GlintDiff.app"
  ditto "${work}/unpacked/GlintDiff.app" "${dest}/GlintDiff.app"
  xattr -dr com.apple.quarantine "${dest}/GlintDiff.app"
  codesign --verify --deep --strict "${dest}/GlintDiff.app" ||
    fail "the installed app did not keep its signature"

  printf 'Installed %s\n' "${dest}/GlintDiff.app"
  printf 'Open it with: open "%s"\n' "${dest}/GlintDiff.app"
}

main
