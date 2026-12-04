#!/usr/bin/env bash
# Builds the C library for Apple platforms, on macOS with Xcode:
#
#   <out>/WayfarerFFI[-compiler]-<version>.xcframework.zip
#       A static XCFramework: ios-arm64, ios-arm64_x86_64-simulator and
#       macos-arm64_x86_64 slices, each with the header and a module map
#       (module WayfarerFFI) under Headers/WayfarerFFI/. A SwiftPM
#       `.binaryTarget` takes it as it is; C and Objective-C include
#       <WayfarerFFI/wayfarer.h>.
#   <out>/wayfarer-ffi[-compiler]-<version>-universal-apple-darwin.tar.gz
#       The macOS static and dynamic libraries for arm64 and x86_64 in one
#       file each (lipo), with the header, like the other C library archives.
#
# Both carry the JSON Schemas, LICENSE, NOTICE, README.md and
# THIRD_PARTY_LICENSES.txt (from `cargo about`; WAYFARER_SKIP_NOTICES=1
# leaves it out, for checks that don't publish).
#
#   scripts/apple-xcframework.sh <version> <out-dir> [routing|compiler]
#
# The variant is the library's build: routing only (the default), or with
# the compiler (the wayfarer_compile_* calls). The release workflow runs it
# for both.
set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 ]]; then
  echo "usage: $0 <version> <out-dir> [routing|compiler]" >&2
  exit 2
fi
version="$1"
mkdir -p "$2"
out="$(cd "$2" && pwd)"
variant="${3:-routing}"
case "$variant" in
  routing) features=() suffix="" ;;
  compiler) features=(--features compiler) suffix="-compiler" ;;
  *) echo "error: unknown variant '$variant' (routing or compiler)" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/.."
target_dir="$(cargo metadata --format-version 1 --no-deps |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"

# The oldest systems the library runs on. Rust's own minimums are lower;
# these match what Xcode 16 still deploys to, and the C code (mimalloc,
# zstd) is built for the same versions through the cc crate.
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-13.0}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

targets=(aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios
  aarch64-apple-darwin x86_64-apple-darwin)
for target in "${targets[@]}"; do
  # iOS takes the static library only; building just that saves a whole-
  # program optimized link per target.
  case "$target" in
    *-darwin) build=(build) ;;
    *) build=(rustc --crate-type staticlib) ;;
  esac
  echo "--- cargo ${build[*]} --release --target $target -p wayfarer-ffi ${features[*]-}" >&2
  cargo "${build[@]}" --release --locked --target "$target" -p wayfarer-ffi ${features[@]+"${features[@]}"}
done
lib() { echo "$target_dir/$1/release/$2"; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# One static library per platform: the device slice as it is, the simulator
# and macOS slices with both architectures. `strip -S` drops the debug
# information the standard library's objects bring (most of the archive);
# the symbols stay, so crash reports still name functions.
mkdir -p "$work/ios" "$work/ios-sim" "$work/macos"
cp "$(lib aarch64-apple-ios libwayfarer_ffi.a)" "$work/ios/libwayfarer_ffi.a"
lipo -create "$(lib aarch64-apple-ios-sim libwayfarer_ffi.a)" \
  "$(lib x86_64-apple-ios libwayfarer_ffi.a)" -output "$work/ios-sim/libwayfarer_ffi.a"
lipo -create "$(lib aarch64-apple-darwin libwayfarer_ffi.a)" \
  "$(lib x86_64-apple-darwin libwayfarer_ffi.a)" -output "$work/macos/libwayfarer_ffi.a"
lipo -create "$(lib aarch64-apple-darwin libwayfarer_ffi.dylib)" \
  "$(lib x86_64-apple-darwin libwayfarer_ffi.dylib)" -output "$work/macos/libwayfarer_ffi.dylib"
for platform in ios ios-sim macos; do
  strip -S "$work/$platform/libwayfarer_ffi.a"
done
strip -x "$work/macos/libwayfarer_ffi.dylib"

# Headers in a directory named after the module: an app that embeds several
# XCFrameworks gets each one's module map in its own folder instead of
# several module.modulemap files on one include path.
mkdir -p "$work/headers/WayfarerFFI"
cp wayfarer-ffi/include/wayfarer.h "$work/headers/WayfarerFFI/"
cat >"$work/headers/WayfarerFFI/module.modulemap" <<'EOF'
module WayfarerFFI {
    header "wayfarer.h"
    link framework "CoreFoundation"
    export *
}
EOF

notices() { # <dir>
  cp -r schema "$1/schema"
  cp LICENSE NOTICE README.md "$1/"
  if [[ -z "${WAYFARER_SKIP_NOTICES:-}" ]]; then
    cargo about generate --fail -m wayfarer-ffi/Cargo.toml ${features[@]+"${features[@]}"} \
      about.hbs -o "$1/THIRD_PARTY_LICENSES.txt"
  fi
}

# The XCFramework, zipped with ditto as Xcode and SwiftPM expect (the
# .xcframework at the top of the archive).
name="WayfarerFFI$suffix-$version"
mkdir -p "$work/$name"
xcodebuild -create-xcframework \
  -library "$work/ios/libwayfarer_ffi.a" -headers "$work/headers" \
  -library "$work/ios-sim/libwayfarer_ffi.a" -headers "$work/headers" \
  -library "$work/macos/libwayfarer_ffi.a" -headers "$work/headers" \
  -output "$work/$name/WayfarerFFI.xcframework" >&2
notices "$work/$name"
rm -f "$out/$name.xcframework.zip"
(cd "$work/$name" && ditto -c -k --sequesterRsrc . "$out/$name.xcframework.zip")

# The macOS archive, laid out like the release's other C library archives.
name="wayfarer-ffi$suffix-$version-universal-apple-darwin"
mkdir -p "$work/$name/lib" "$work/$name/include"
cp "$work/macos/libwayfarer_ffi.a" "$work/macos/libwayfarer_ffi.dylib" "$work/$name/lib/"
cp wayfarer-ffi/include/wayfarer.h "$work/$name/include/"
cp wayfarer-ffi/examples/route.c "$work/$name/"
notices "$work/$name"
tar czf "$out/$name.tar.gz" -C "$work" "$name"

ls -l "$out" >&2
