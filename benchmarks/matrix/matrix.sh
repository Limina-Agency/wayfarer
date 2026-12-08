#!/usr/bin/env bash
# Large origin-destination matrices on Malopolskie (see benchmarks/README.md):
# random road points over the whole region (a fixed seed), no edge ids, one
# request per case, timed with examples/matrix_scale.rs. Prints one JSON line
# per case (wall and process CPU seconds, threads, peak resident memory, the
# result's JSON size, cells by status) and a Markdown table at the end.
#
#   matrix.sh [case ...]     the cases below by name (default: all but the
#                            5,000 x 5,000 ones)
#
#   MALOPOLSKIE_PBF=<pbf>    the Geofabrik extract europe/poland/malopolskie
#   PACKAGE=<routing.mrt>    run on this package instead of compiling one
#   MATRIX_SCALE=<path>      matrix_scale to use (default: built in release),
#                            e.g. from another commit to compare
#   COMPILER=<path>          `wayfarer` binary that compiles the package
#   OUT_DIR=<dir>            keep the package and results here (default: temp)
#   SEED=1                   the points' seed
#
# A case is `<sources>x<targets>-<profile>[-<cut-off>]`, the cut-off `30min`
# (maxDurationS 1800) or `10km` (maxDistanceM 10000); `stream` streams the
# cells (RoutingEngine::matrix_for_each) instead of one result, as matrices
# over 1,000,000 cells must. Timings want a quiet machine: other builds skew
# them by tens of percent (the CPU seconds are the steadier figure).
#
# Uses CARGO_TARGET_DIR when set (default: target/).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export RUSTC_WRAPPER=
target="${CARGO_TARGET_DIR:-$ROOT/target}"
seed="${SEED:-1}"

default_cases=(
  100x100-wheeled 100x100-on_foot
  1000x1000-wheeled 1000x1000-on_foot
  2000x300-wheeled 2000x300-on_foot
  2000x75-wheeled 2000x75-on_foot
  2000x75-wheeled-30min 2000x75-on_foot-30min
  2000x300-wheeled-30min 2000x300-on_foot-30min
  1000x1000-wheeled-10km
)
# Not by default (streamed, several minutes each on 4 cores):
#   5000x5000-on_foot-30min-stream 5000x5000-wheeled-10km-stream
cases=("$@")
[[ ${#cases[@]} -gt 0 ]] || cases=("${default_cases[@]}")

if [[ -z "${MATRIX_SCALE:-}" ]]; then
  (cd "$ROOT" && cargo build --release -q -p wayfarer --example matrix_scale)
fi
scale="${MATRIX_SCALE:-$target/release/examples/matrix_scale}"

if [[ -n "${OUT_DIR:-}" ]]; then
  out="$OUT_DIR" && mkdir -p "$out"
else
  out="$(mktemp -d)" && trap 'rm -rf "$out"' EXIT
fi

package="${PACKAGE:-}"
if [[ -z "$package" ]]; then
  pbf="${MALOPOLSKIE_PBF:?MALOPOLSKIE_PBF (or PACKAGE) is required}"
  if [[ -z "${COMPILER:-}" ]]; then
    (cd "$ROOT" && cargo build --release -q -p wayfarer-cli --bin wayfarer)
  fi
  compiler="${COMPILER:-$target/release/wayfarer}"
  package="$out/malopolskie.mrt"
  "$compiler" compile "$pbf" -o "$package" --country PL --graph-id malopolskie \
    >"$out/compile.json" 2>"$out/compile.log"
fi

results="$out/matrix.jsonl"
: >"$results"
for case in "${cases[@]}"; do
  IFS=- read -r size profile rest <<<"$case"
  sources="${size%x*}" targets="${size#*x}"
  env=()
  for part in ${rest//-/ }; do
    case "$part" in
      30min) env+=(MATRIX_MAX_DURATION_S=1800) ;;
      10km) env+=(MATRIX_MAX_DISTANCE_M=10000) ;;
      stream) env+=(MATRIX_STREAM=1) ;;
      *) echo "unknown case part $part in $case" >&2; exit 2 ;;
    esac
  done
  line="$(env "${env[@]}" "$scale" "$package" "$sources" "$targets" "$profile" "$seed")"
  echo "{\"case\":\"$case\",${line#\{}" | tee -a "$results"
done

python3 - "$results" <<'PY'
import json, sys
rows = [json.loads(line) for line in open(sys.argv[1])]
print()
print("| Case | Cells | Wall s | CPU s | Threads | Peak RSS MiB | Output MB | Reachable | Beyond limit |")
print("|---|---|---|---|---|---|---|---|---|")
for r in rows:
    print(f"| {r['case']} | {r['cells']:,} | {r['wallS']:.1f} | {r['cpuS']:.1f} | {r['threads']} "
          f"| {r['peakRssMib']:.0f} | {r['outputBytes'] / 1e6:.1f} | {r['reachable']:,} | {r['beyondLimit']:,} |")
PY
