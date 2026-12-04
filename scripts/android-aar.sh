#!/usr/bin/env bash
# Builds the C library for Android with the NDK and cargo-ndk, and packages
# it as an AAR:
#
#   <out>/wayfarer-ffi[-compiler]-<version>.aar
#       jni/<abi>/libwayfarer_ffi.so for arm64-v8a, armeabi-v7a and x86_64,
#       which Gradle packages into the app, and the same libraries with the
#       header as a Prefab package (module wayfarer_ffi), so the app's
#       CMake or ndk-build code can link them:
#         find_package(wayfarer_ffi REQUIRED CONFIG)
#         target_link_libraries(app wayfarer_ffi::wayfarer_ffi)
#       (with `buildFeatures { prefab = true }` in the app's Gradle file).
#       There is no Kotlin API yet: the library is the C ABI of
#       wayfarer-ffi/include/wayfarer.h, called from JNI or JNA.
#
# The AAR carries the JSON Schemas, LICENSE, NOTICE, README.md and
# THIRD_PARTY_LICENSES.txt (from `cargo about`; WAYFARER_SKIP_NOTICES=1
# leaves it out, for checks that don't publish).
#
#   ANDROID_NDK_HOME=<ndk> scripts/android-aar.sh <version> <out-dir> [routing|compiler]
#
# The variant is the library's build: routing only (the default), or with
# the compiler (the wayfarer_compile_* calls). The release workflow runs it
# for both. Needs cargo-ndk and the Rust targets aarch64-linux-android,
# armv7-linux-androideabi and x86_64-linux-android.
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
: "${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME to the NDK}"

cd "$(dirname "$0")/.."

# The oldest Android the library runs on: the minimum of Rust's Android
# targets.
api="${ANDROID_API:-21}"
abis=(arm64-v8a armeabi-v7a x86_64)
ndk_major="$(sed -n 's/^Pkg.Revision *= *\([0-9]*\).*/\1/p' "$ANDROID_NDK_HOME/source.properties")"
host_tag="$(uname -s | tr '[:upper:]' '[:lower:]')-x86_64"
strip="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$host_tag/bin/llvm-strip"
readelf="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$host_tag/bin/llvm-readelf"

# 16 KB pages: Google Play requires 64-bit libraries whose segments are
# aligned for them (Android 15 devices may use 16 KB pages). NDK r28 and
# later link that way by default; this makes older NDKs do the same.
page=(-C link-arg=-Wl,-z,max-page-size=16384)
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="${page[*]}"
export CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS="${page[*]}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo ndk --platform "$api" $(printf -- '-t %s ' "${abis[@]}") -o "$work/jni" \
  rustc --release --locked -p wayfarer-ffi --crate-type cdylib ${features[@]+"${features[@]}"}

name="wayfarer-ffi$suffix-$version"
aar="$work/$name"
mkdir -p "$aar"
mv "$work/jni" "$aar/jni"
for abi in "${abis[@]}"; do
  so="$aar/jni/$abi/libwayfarer_ffi.so"
  # Release builds carry no debug information; this drops the symbols the
  # dynamic linker doesn't need. The exported wayfarer_* calls stay.
  "$strip" --strip-unneeded "$so"
  if [[ "$abi" != armeabi-v7a ]] &&
    "$readelf" -lW "$so" | awk '$1 == "LOAD" && $NF != "0x4000" { bad = 1 } END { exit !bad }'; then
    echo "error: $abi/libwayfarer_ffi.so has LOAD segments not aligned to 16 KB" >&2
    exit 1
  fi
done

# Prefab (https://google.github.io/prefab/): the header and one library per
# ABI, for native code in the app.
prefab="$aar/prefab"
module="$prefab/modules/wayfarer_ffi"
mkdir -p "$module/include"
cp wayfarer-ffi/include/wayfarer.h "$module/include/"
cat >"$prefab/prefab.json" <<EOF
{"schema_version": 2, "name": "wayfarer_ffi", "version": "${version%%-*}", "dependencies": []}
EOF
echo '{"export_libraries": [], "library_name": "libwayfarer_ffi"}' >"$module/module.json"
for abi in "${abis[@]}"; do
  mkdir -p "$module/libs/android.$abi"
  cp "$aar/jni/$abi/libwayfarer_ffi.so" "$module/libs/android.$abi/"
  cat >"$module/libs/android.$abi/abi.json" <<EOF
{"abi": "$abi", "api": $api, "ndk": $ndk_major, "stl": "none", "static": false}
EOF
done

cat >"$aar/AndroidManifest.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="agency.limina.wayfarer.ffi">
    <uses-sdk android:minSdkVersion="$api" />
</manifest>
EOF
: >"$aar/R.txt"

cp -r schema "$aar/schema"
cp LICENSE NOTICE README.md "$aar/"
if [[ -z "${WAYFARER_SKIP_NOTICES:-}" ]]; then
  cargo about generate --fail -m wayfarer-ffi/Cargo.toml ${features[@]+"${features[@]}"} \
    about.hbs -o "$aar/THIRD_PARTY_LICENSES.txt"
fi

# An AAR is a zip; Gradle wants a classes.jar in it even when there are no
# classes. Entries are stored in a fixed order with a fixed time, so the
# same libraries give the same file.
python3 - "$aar" "$out/$name.aar" <<'EOF'
import io, os, sys, zipfile

src, dst = sys.argv[1], sys.argv[2]
stamp = (1980, 1, 1, 0, 0, 0)

def add(z, name, data):
    info = zipfile.ZipInfo(name, stamp)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    z.writestr(info, data)

jar = io.BytesIO()
with zipfile.ZipFile(jar, "w") as z:
    add(z, "META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\r\n\r\n")

with zipfile.ZipFile(dst, "w") as z:
    add(z, "classes.jar", jar.getvalue())
    files = []
    for root, _, names in os.walk(src):
        for n in names:
            path = os.path.join(root, n)
            files.append(os.path.relpath(path, src).replace(os.sep, "/"))
    for rel in sorted(files):
        with open(os.path.join(src, rel), "rb") as f:
            add(z, rel, f.read())
EOF

ls -l "$out" >&2
