#!/bin/sh
# Runs the end-to-end benchmark scenarios against rust-lang/rust, llvm/llvm-project and
# dotnet/runtime at pinned commits. Opt-in and slow: it fetches about 4 GiB on first use and is
# never part of `cargo test` or CI.
#
#   tools/bench/large-repos.sh [--out <DIR>] [--cache <DIR>] [--only rust|llvm|runtime]...
#                              [--no-tui] [--no-gui] [--fetch-only] [-- <runner options>]
#
# Each repository is fetched once, at depth 1 and at two release commits only, into a cache
# directory outside the workspace (default: $GLINTDIFF_BENCH_CACHE, or
# ~/.cache/glintdiff-bench/repos), and reused by later runs. Delete that directory to get the
# disk space back. Each repository is measured twice:
#
#   <name>            the newer release checked out, with three files edited: a small change
#                     in a large repository (startup should not grow with repository size)
#   <name>-releases   the older release as base, committed changes only: a release-to-release
#                     change set (tens of thousands of files). Opening it takes minutes, so
#                     startup is launched once instead of three times.
#
# See docs/benchmarks/README.md.
set -eu

# name | clone URL | base commit (older release) | head commit (newer release) | releases
REPOS='rust|https://github.com/rust-lang/rust.git|051478957371ee0084a7c0913941d2a8c4757bb9|1159e78c4747b02ef996e55082b704c09b970588|1.80.0..1.90.0
llvm|https://github.com/llvm/llvm-project.git|a4bf6cd7cfb1a1421ba92bca9d017b49936c55e4|3623fe661ae35c6c80ac221f14d85be76aa870f1|llvmorg-19.1.0..llvmorg-21.1.0
runtime|https://github.com/dotnet/runtime.git|5535e31a712343a63f5d7d796cd874e563e5ac14|9d5a6a9aa463d6d10b0b0ba6d5982cc82f363dc3|v8.0.0..v9.0.0'

# Free space required before the first fetch, in gigabytes. The three repositories take about
# 4 GiB once fetched and checked out; the rest is headroom for the fetch itself.
NEEDED_GB=8
BASE_BRANCH=bench-base

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
cache=${GLINTDIFF_BENCH_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/glintdiff-bench/repos}
out=
only=
fetch_only=0
run_flags=

while [ $# -gt 0 ]; do
    case "$1" in
        --out|--cache|--only)
            [ $# -ge 2 ] || { echo "large-repos.sh: $1 needs a value" >&2; exit 2; }
            case "$1" in
                --out) out=$2 ;;
                --cache) cache=$2 ;;
                --only) only="$only $2" ;;
            esac
            shift 2
            ;;
        --no-tui|--no-gui) run_flags="$run_flags $1"; shift ;;
        --fetch-only) fetch_only=1; shift ;;
        --) shift; break ;;
        -h|--help) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "large-repos.sh: unknown option '$1' (pass runner options after --)" >&2; exit 2 ;;
    esac
done

# Resolve the cache to a real absolute path first, so a relative or symlinked one cannot slip
# into the workspace, and so it means the same place after run.sh changes directory.
created_cache=0
[ -d "$cache" ] || { mkdir -p "$cache"; created_cache=1; }
cache=$(CDPATH='' cd -- "$cache" && pwd -P)
root_real=$(CDPATH='' cd -- "$root" && pwd -P)
case "$cache" in
    "$root_real"|"$root_real"/*)
        [ "$created_cache" -eq 0 ] || rmdir "$cache"
        echo "large-repos.sh: the cache must be outside the workspace ($root)" >&2
        exit 2
        ;;
esac

wanted() {
    [ -z "$only" ] && return 0
    for candidate in $only; do
        [ "$candidate" = "$1" ] && return 0
    done
    return 1
}

for name in $only; do
    echo "$REPOS" | grep -q "^$name|" || {
        echo "large-repos.sh: unknown repository '$name' (expected rust, llvm or runtime)" >&2
        exit 2
    }
done

# Refuse to start a multi-gigabyte download on a nearly full disk.
missing=0
echo "$REPOS" | while IFS='|' read -r name _url _base _head _label; do
    wanted "$name" && [ ! -f "$cache/$name.ready" ] && exit 1
    :
done || missing=1
if [ "$missing" -eq 1 ]; then
    free_gb=$(df -Pk "$cache" | awk 'NR==2 { printf "%d", $4 / 1048576 }')
    if [ "$free_gb" -lt "$NEEDED_GB" ]; then
        echo "large-repos.sh: $free_gb GiB free at $cache, but the first run needs $NEEDED_GB GiB" >&2
        exit 1
    fi
fi

# Fetches the two pinned commits at depth 1, checks out the newer one, and edits three files.
prepare() {
    name=$1 url=$2 base=$3 head=$4
    dir="$cache/$name"
    if [ -f "$cache/$name.ready" ] && [ "$(cat "$cache/$name.ready")" = "$base $head" ]; then
        return 0
    fi
    echo "fetching $name ($url) at depth 1..." >&2
    rm -rf "$dir" "$cache/$name.ready"
    # stdin is the list of repositories; keep git away from it.
    git init --quiet "$dir" </dev/null
    git -C "$dir" remote add origin "$url" </dev/null
    git -C "$dir" -c gc.auto=0 fetch --quiet --depth 1 --no-tags origin "$base" "$head" </dev/null
    git -C "$dir" update-ref "refs/heads/$BASE_BRANCH" "$base" </dev/null
    git -C "$dir" -c advice.detachedHead=false checkout --quiet --detach "$head" </dev/null
    # A small uncommitted change: one appended line in three source files, picked by position
    # in the file list so the choice is the same on every machine.
    git -C "$dir" ls-files </dev/null | grep -E '\.(rs|cpp|cs)$' | sed -n '100p;2000p;9000p' |
        while IFS= read -r file; do
            printf '\n// glintdiff-bench: benchmark edit\n' >> "$dir/$file"
        done
    printf '%s %s\n' "$base" "$head" > "$cache/$name.ready"
}

specs=
while IFS='|' read -r name url base head label; do
    wanted "$name" || continue
    prepare "$name" "$url" "$base" "$head"
    specs="$specs
--repo
$name=$cache/$name,mode=uncommitted,owned,description=$name at ${label##*..} with three edited files
--repo
$name-releases=$cache/$name,base=$BASE_BRANCH,mode=committed,owned,launches=1,description=$name $label"
done <<EOF_REPOS
$REPOS
EOF_REPOS

if [ "$fetch_only" -eq 1 ]; then
    echo "repositories are ready under $cache" >&2
    exit 0
fi

[ -n "$out" ] || out="$root/target/bench-results/large-$(date +%Y%m%d-%H%M%S)"
case "$out" in
    /*) ;;
    *) out=$PWD/$out ;;
esac

# One argument per line, so descriptions may contain spaces; no globbing of what is in them.
old_ifs=$IFS
IFS='
'
set -f
# shellcheck disable=SC2086
set -- $specs "$@"
set +f
IFS=$old_ifs

# shellcheck disable=SC2086
exec "$root/tools/bench/run.sh" --out "$out" $run_flags -- --no-fixtures --launches 3 "$@"
