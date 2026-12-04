#!/bin/sh
# Builds the release benchmark executables and runs the end-to-end scenarios (startup,
# interactions, long session, file watching) for the TUI and the GUI against the generated
# fixture repositories. Opt-in: nothing here runs in `cargo test` or in CI.
#
#   tools/bench/run.sh [--out <DIR>] [--no-tui] [--no-gui] [-- <glintdiff-bench run options>]
#
# Results land in <DIR>/results.json and <DIR>/summary.md (default: a timestamped directory
# under target/bench-results). Everything after `--` goes to `glintdiff-bench run`, for example
# `-- --fixture many-files --launches 3`. See docs/benchmarks/README.md.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
out=
with_tui=1
with_gui=1

while [ $# -gt 0 ]; do
    case "$1" in
        --out)
            [ $# -ge 2 ] || { echo "run.sh: --out needs a directory" >&2; exit 2; }
            out=$2
            shift 2
            ;;
        --no-tui) with_tui=0; shift ;;
        --no-gui) with_gui=0; shift ;;
        --) shift; break ;;
        -h|--help) sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "run.sh: unknown option '$1' (pass runner options after --)" >&2; exit 2 ;;
    esac
done

[ -n "$out" ] || out="$root/target/bench-results/$(date +%Y%m%d-%H%M%S)"
# An output directory given relative to where the script was started stays there.
case "$out" in
    /*) ;;
    *) out=$PWD/$out ;;
esac

cd "$root"
# Where Cargo puts the executables: one shared directory when CARGO_TARGET_DIR is set, the two
# workspaces' own target directories otherwise.
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "$CARGO_TARGET_DIR" in
        /*) root_target=$CARGO_TARGET_DIR ;;
        *) root_target=$root/$CARGO_TARGET_DIR ;;
    esac
    gui_target=$root_target
    export CARGO_TARGET_DIR="$root_target"
else
    root_target=$root/target
    gui_target=$root/crates/glintdiff-gui/target
fi
# Builds one scenario process and prints the path of its executable. The scenario processes
# are bench targets (so `cargo test` never links them), and Cargo gives a bench executable a
# hashed name, which it reports on the "Executable" line of its output.
scenario_exe() {
    name=$1
    shift
    exe=$(cargo bench --no-run --locked "$@" --bench "$name" 2>&1 | tee /dev/stderr |
        sed -n 's/^ *Executable .*(\(.*\))$/\1/p' | tail -n 1)
    case "$exe" in
        '') ;;
        /*) ;;
        *) exe=$root/$exe ;;
    esac
    if [ -z "$exe" ] || [ ! -x "$exe" ]; then
        echo "run.sh: building $name failed, or Cargo did not report its executable" >&2
        exit 1
    fi
    printf '%s\n' "$exe"
}

echo "building release benchmark executables..." >&2
cargo build --release --locked -p glintdiff-bench --bin glintdiff-bench
if [ "$with_tui" -eq 1 ]; then
    tui_bench=$(scenario_exe bench_tui -p glintdiff-tui)
    set -- --tui-bench "$tui_bench" "$@"
fi
if [ "$with_gui" -eq 1 ]; then
    gui_bench=$(scenario_exe bench_gui --manifest-path crates/glintdiff-gui/Cargo.toml)
    # The release executable only renders headless (`--snap`) with Rune's tooling feature.
    cargo build --release --locked --manifest-path crates/glintdiff-gui/Cargo.toml \
        --features tooling --bin glintdiff-gui
    set -- --gui-bench "$gui_bench" --gui-app "$gui_target/release/glintdiff-gui" "$@"
fi

exec "$root_target/release/glintdiff-bench" run --out "$out" "$@"
