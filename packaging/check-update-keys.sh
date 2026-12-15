#!/bin/bash
# Fails unless every shipped binary embeds the release signing public keys it was built with.
#
#   packaging/check-update-keys.sh [--run] <archive or executable>...
#
# The keys are read from GLINTDIFF_UPDATE_PUBLIC_KEYS, the variable the release builds are given
# (base64 keys separated by commas or whitespace). A build step that runs without it produces a
# binary that refuses every update, and nothing else would notice.
#
# Each argument is an executable, or a release archive (.tar.gz, .tar.zst, .zip, the macOS app
# zip included) whose glintdiff and glintdiff-gui executables are checked. An archive must hold
# the executable it is named after: glintdiff-gui-* holds glintdiff-gui, glintdiff-* glintdiff.
# Every executable must hold each key's text. With --run, each executable is also asked itself,
# which only works for executables built for this machine:
#
#   glintdiff update check-keys --expect <keys>
#   glintdiff-gui --check-update-keys <keys>
#
# Plain bash, tar, unzip and zstd, so it runs on every release runner (Git Bash on Windows).
set -euo pipefail

die() {
  echo "check-update-keys: $*" >&2
  exit 1
}

RUN=0
if [ "${1:-}" = "--run" ]; then
  RUN=1
  shift
fi
[ $# -gt 0 ] || die "usage: $0 [--run] <archive or executable>..."

KEYS="${GLINTDIFF_UPDATE_PUBLIC_KEYS:-}"
read -r -a KEY_LIST <<<"$(printf '%s' "${KEYS}" | tr ',\r\n\t' '    ')"
[ "${#KEY_LIST[@]}" -gt 0 ] || die "GLINTDIFF_UPDATE_PUBLIC_KEYS is empty: there is nothing to check against"

WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

FAILED=0
CHECKED=0

check_binary() {
  local bin="$1" shown="$2" name key
  name="$(basename "${bin}")"
  name="${name%.exe}"
  for key in "${KEY_LIST[@]}"; do
    if ! LC_ALL=C grep -qaF -- "${key}" "${bin}"; then
      echo "::error::${shown} does not embed the release signing public key ${key}"
      FAILED=1
      return
    fi
  done
  if [ "${RUN}" = 1 ]; then
    local said
    case "${name}" in
      glintdiff) said="$("${bin}" update check-keys --expect "${KEYS}" 2>&1)" ;;
      glintdiff-gui) said="$("${bin}" --check-update-keys "${KEYS}" 2>&1)" ;;
      *) die "${shown}: not a glintdiff executable" ;;
    esac || {
      echo "::error::${shown} refuses the release signing public keys: ${said}"
      FAILED=1
      return
    }
    echo "${shown}: ${said}"
  else
    echo "${shown}: embeds ${#KEY_LIST[@]} release signing public key(s)"
  fi
  CHECKED=$((CHECKED + 1))
}

for path in "$@"; do
  [ -f "${path}" ] || die "${path} does not exist"
  case "${path}" in
    *.tar.gz | *.tar.zst | *.zip) ;;
    *)
      check_binary "${path}" "${path}"
      continue
      ;;
  esac

  dir="${WORK}/$(basename "${path}")"
  mkdir -p "${dir}"
  case "${path}" in
    *.tar.gz) tar -xzf "${path}" -C "${dir}" ;;
    *.tar.zst) zstd -dcq "${path}" | tar -xf - -C "${dir}" ;;
    *.zip) unzip -q "${path}" -d "${dir}" ;;
  esac

  case "$(basename "${path}")" in
    glintdiff-gui-*) own=glintdiff-gui ;;
    *) own=glintdiff ;;
  esac
  found=0
  while IFS= read -r -d '' bin; do
    name="$(basename "${bin}")"
    if [ "${name%.exe}" = "${own}" ]; then found=1; fi
    check_binary "${bin}" "$(basename "${path}"):${bin#"${dir}"/}"
  done < <(find "${dir}" -type f \( -name glintdiff -o -name glintdiff.exe \
    -o -name glintdiff-gui -o -name glintdiff-gui.exe \) -print0)
  if [ "${found}" = 0 ]; then
    echo "::error::$(basename "${path}") holds no ${own} executable"
    FAILED=1
  fi
  rm -rf "${dir}"
done

[ "${FAILED}" = 0 ] || die "a shipped binary does not embed the release signing public keys"
echo "Checked ${CHECKED} executable(s) against ${#KEY_LIST[@]} release signing public key(s)."
