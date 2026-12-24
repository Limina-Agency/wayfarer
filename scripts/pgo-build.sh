#!/usr/bin/env bash
# Builds the release `wayfarer` binary with profile-guided optimization: an
# instrumented build runs the work below on the checked-in fixtures, and the
# real build lays out and inlines the code by what ran. It computes the same
# results (packages are the same bytes); only the time changes.
#
#   scripts/pgo-build.sh [TARGET]    default: the host
#
# The binary is where `cargo build --release --target TARGET` puts it. The
# host must be able to run TARGET's binaries. Needs the toolchain's llvm-tools
# (`rustup component add llvm-tools`). Takes a little over twice as long as
# the plain build. Uses CARGO_TARGET_DIR when set (default: target/); the
# instrumented build and the profile go to its pgo/.
#
# The compiler takes code the training never runs for cold, so commands it
# leaves out get slower (`terrain compile`: 7% more CPU time). Give a command
# whose speed matters a run here.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
export RUSTC_WRAPPER=
host="$(rustc -vV | sed -n 's/^host: //p')"
triple="${1:-$host}"
target="${CARGO_TARGET_DIR:-$PWD/target}"
exe=
case "$triple" in *windows*) exe=.exe ;; esac

sysroot="$(rustc --print sysroot)"
# Windows' rustc, cargo and LLVM want C:/..., not the shell's /c/...
if command -v cygpath >/dev/null; then
  sysroot="$(cygpath -m "$sysroot")"
  target="$(cygpath -m "$target")"
fi
profdata="$sysroot/lib/rustlib/$host/bin/llvm-profdata$exe"
if [[ ! -x "$profdata" ]]; then
  echo "error: no $profdata; run: rustup component add llvm-tools" >&2
  exit 1
fi

step() { printf '\n== %s\n' "$*" >&2; }

pgo="$target/pgo"
work="$pgo/work"
rm -rf "$pgo/raw" "$work" "$pgo/wayfarer.profdata"
mkdir -p "$pgo/raw" "$work"

step "instrumented build"
RUSTFLAGS="${RUSTFLAGS:-} -Cprofile-generate=$pgo/raw" CARGO_TARGET_DIR="$pgo/build" \
  cargo build --release --target "$triple" -p wayfarer-cli
wayfarer="$pgo/build/$triple/release/wayfarer$exe"

# Runs `wayfarer` with its counts in raw/$phase, its output thrown away.
run() {
  LLVM_PROFILE_FILE="$pgo/raw/$phase-%m.profraw" "$wayfarer" "$@" \
    >/dev/null 2>"$work/err" || { cat "$work/err" >&2; echo "error: wayfarer $*" >&2; exit 1; }
}

step "training: compiles"
phase=compile
krakow=fixtures/krakow-centre.osm.pbf
package="$work/krakow.mrt"
run compile fixtures/monaco.osm.pbf -o "$work/monaco.mrt" --country MC --graph-id monaco
run compile "$krakow" -o "$package" --country PL --graph-id krakow-centre
# A compile has other sorts and loops on one thread, as compile-bundle runs it.
run compile "$krakow" -o "$work/one.mrt" --country PL --graph-id krakow-centre --threads 1
run partition "$krakow" -o "$work/map.json" --container-edges 20000 --temp-dir "$work" \
  --keep-roads "$work/roads"
run split "$krakow" --map "$work/map.json" -o "$work/inputs"
run compile-bundle --map "$work/map.json" --roads "$work/roads" -o "$work/bundle" --country PL \
  "$krakow"
run verify "$package"
run info "$package"

step "training: requests"
phase=route
# Point N of a fixed scatter over central Kraków, as lat,lng.
point() {
  printf '50.0%02d%d,19.9%02d%d' $((44 + $1 * 7 % 23)) $(($1 * 3 % 10)) \
    $((27 + $1 * 11 % 31)) $(($1 * 7 % 10))
}
sources=() targets=() stops=()
for n in $(seq 0 39); do
  sources+=(--source "$(point "$n")")
  targets+=(--target "$(point $((n + 40)))")
done
for n in $(seq 0 7); do stops+=(--stop "$(point $((n * 5)))"); done
for profile in wheeled on_foot; do
  for n in $(seq 0 59); do
    run route "$package" --profile "$profile" --from "$(point "$n")" --to "$(point $((n + 31)))"
  done
  run route "$package" --profile "$profile" --from "$(point 1)" --via "$(point 9)" \
    --to "$(point 17)" --geojson
  run matrix "$package" --profile "$profile" "${sources[@]}" "${targets[@]}"
  run nearest "$package" --profile "$profile" --source "$(point 3)" "${targets[@]}" -k 5
  run trip "$package" --profile "$profile" "${stops[@]}" --end return_to_start
  for n in 2 12 22; do
    run isochrone "$package" --profile "$profile" --from "$(point "$n")" --minutes 5
    run isochrone "$package" --profile "$profile" --from "$(point "$n")" --distance-m 1500
    run snap "$package" --profile "$profile" --at "$(point "$n")"
  done
  run raster "$package" --profile "$profile" --from "$(point 4)" --from "$(point 14)" \
    --max-minutes 10 --bbox 19.925,50.043,19.960,50.069 --cell-arcsec 1 --band time \
    -o "$work/access.tif"
done
run export "$package" -o "$work/edges.geojson"

step "profile"
"$profdata" merge -o "$pgo/wayfarer.profdata" "$pgo/raw"
rm -rf "$work"

step "optimized build"
RUSTFLAGS="${RUSTFLAGS:-} -Cprofile-use=$pgo/wayfarer.profdata" CARGO_TARGET_DIR="$target" \
  cargo build --release --target "$triple" -p wayfarer-cli
