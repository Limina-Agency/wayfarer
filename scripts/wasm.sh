#!/usr/bin/env bash
# The WebAssembly build (wayfarer-wasm), as CI's `wasm` job runs it: clippy
# for wasm32, the module (wasm-bindgen, --target web) with its size raw and
# gzipped, the TypeScript types, and every call tested under Node on the
# Monaco package, each result compared with the native CLI's.
#
#   scripts/wasm.sh
#
# Needs the wasm32-unknown-unknown target (`rustup target add
# wasm32-unknown-unknown`), the wasm-bindgen CLI at the version
# wayfarer-wasm/Cargo.toml pins (`cargo install wasm-bindgen-cli --version
# <it> --locked`), Node 22 or later and npx (json-schema-to-typescript and
# tsc, fetched by npx). The module is written to wayfarer-wasm/pkg. With
# WASM_OPT set to a wasm-opt command (e.g. "npx --yes -p binaryen@132.0.0
# wasm-opt"), the size of the module after `wasm-opt -O3` is reported too.
#
# Uses CARGO_TARGET_DIR when set (default: target/).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
export RUSTC_WRAPPER=
target="${CARGO_TARGET_DIR:-target}"
out=wayfarer-wasm/pkg
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

step() { printf '\n== %s\n' "$*"; }

pinned="$(sed -n 's/^wasm-bindgen = "=\(.*\)"$/\1/p' wayfarer-wasm/Cargo.toml)"
installed="$(wasm-bindgen --version | awk '{print $2}')"
if [[ "$pinned" != "$installed" ]]; then
  echo "error: wasm-bindgen $installed is installed, wayfarer-wasm pins $pinned:" \
    "cargo install wasm-bindgen-cli --version $pinned --locked" >&2
  exit 1
fi

step "clippy (wasm32)"
# Only the module: on wasm32 the engine crates trip lints about platform stubs
# (`drop` of a `File` that has no `Drop` there); they are linted natively.
cargo clippy --locked -p wayfarer-wasm --target wasm32-unknown-unknown --all-targets --no-deps -- -D warnings

step "module"
cargo build --release --locked -p wayfarer-wasm --target wasm32-unknown-unknown
rm -rf "$out"
wasm-bindgen --target web --remove-name-section --remove-producers-section \
  --out-dir "$out" "$target/wasm32-unknown-unknown/release/wayfarer_wasm.wasm"
size() { printf '%s: %s bytes, %s gzipped (-9)\n' "$1" "$(wc -c <"$2" | tr -d ' ')" \
  "$(gzip -9 -c "$2" | wc -c | tr -d ' ')"; }
size "wayfarer_wasm_bg.wasm" "$out/wayfarer_wasm_bg.wasm"
size "wayfarer_wasm.js" "$out/wayfarer_wasm.js"
if [[ -n "${WASM_OPT:-}" ]]; then
  $WASM_OPT -O3 --detect-features "$out/wayfarer_wasm_bg.wasm" -o "$work/opt.wasm"
  size "after wasm-opt -O3" "$work/opt.wasm"
fi

step "TypeScript types"
python3 wayfarer-wasm/types/generate.py --check
npx --yes -p typescript@5.9.3 tsc --noEmit --strict --target es2022 --module es2022 \
  --moduleResolution bundler --lib es2022,esnext.disposable,dom wayfarer-wasm/tests/types.ts

step "Monaco package and the native answers"
cargo build --locked -p wayfarer-cli
wayfarer="$target/debug/wayfarer"
"$wayfarer" compile fixtures/monaco.osm.pbf -o "$work/monaco.mrt" --country MC --graph-id monaco \
  >"$work/build.json" 2>"$work/build.log"
mkdir "$work/native"
for call in route matrix nearest trip isochrone snap match; do
  "$wayfarer" "$call" "$work/monaco.mrt" --request "wayfarer-wasm/tests/requests/$call.json" \
    >"$work/native/$call.json"
done

step "tests under Node"
WAYFARER_MONACO_MRT="$work/monaco.mrt" WAYFARER_NATIVE_RESULTS="$work/native" \
  CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test --locked -p wayfarer-wasm --target wasm32-unknown-unknown

step "wasm checks passed"
