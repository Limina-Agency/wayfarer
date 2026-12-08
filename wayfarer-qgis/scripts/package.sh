#!/usr/bin/env bash
# Builds the QGIS plugin zip: the wayfarer_routing folder, the licenses, and
# the Wayfarer C library for each platform given.
#
#   wayfarer-qgis/scripts/package.sh OUT.zip [TAG=LIBRARY ...] [--notices FILE] [--version X.Y.Z]
#
# TAG is the folder the plugin looks in for that platform (native.platform_tag:
# linux-x86_64, linux-aarch64, windows-x86_64, macos-arm64) and LIBRARY the
# library built with `cargo build --release -p wayfarer-ffi --features
# compiler,sar`. Without any, the zip has no library and users point the
# plugin settings (or WAYFARER_LIBRARY) at one. --notices adds a
# THIRD_PARTY_LICENSES.txt (cargo about) for the bundled libraries, and
# --version sets the plugin version in metadata.txt (releases use the
# library's).
#
#   cargo build --release -p wayfarer-ffi --features compiler,sar
#   wayfarer-qgis/scripts/package.sh dist/wayfarer-qgis.zip \
#       linux-x86_64=target/release/libwayfarer_ffi.so
set -euo pipefail

if [ $# -lt 1 ]; then
  sed -n '2,19p' "$0" >&2
  exit 2
fi
out="$1"
shift
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo="$(dirname "$here")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
plugin="$work/wayfarer_routing"

mkdir -p "$plugin"
(cd "$here/wayfarer_routing" && tar cf - --exclude='__pycache__' --exclude='*.pyc' --exclude='lib/*' .) |
  (cd "$plugin" && tar xf -)
mkdir -p "$plugin/lib"
cp "$repo/LICENSE" "$repo/NOTICE" "$plugin/"
cp "$here/README.md" "$plugin/README.md"

notices=""
version=""
while [ $# -gt 0 ]; do
  case "$1" in
    --notices)
      notices="$2"
      shift 2
      ;;
    --version)
      version="$2"
      shift 2
      ;;
    *=*)
      tag="${1%%=*}"
      lib="${1#*=}"
      if [ ! -f "$lib" ]; then
        echo "error: no library at $lib" >&2
        exit 1
      fi
      mkdir -p "$plugin/lib/$tag"
      cp "$lib" "$plugin/lib/$tag/"
      shift
      ;;
    *)
      echo "error: unknown argument $1" >&2
      exit 2
      ;;
  esac
done
if [ -n "$version" ]; then
  sed -i.bak "s/^version=.*/version=$version/" "$plugin/metadata.txt"
  rm -f "$plugin/metadata.txt.bak"
fi
if [ -n "$notices" ]; then
  cp "$notices" "$plugin/THIRD_PARTY_LICENSES.txt"
fi

mkdir -p "$(dirname "$out")"
out="$(cd "$(dirname "$out")" && pwd)/$(basename "$out")"
rm -f "$out"
(cd "$work" && python3 - "$out" <<'EOF'
import os, sys, zipfile
out = sys.argv[1]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as archive:
    for root, dirs, files in os.walk("wayfarer_routing"):
        dirs.sort()
        for name in sorted(files):
            path = os.path.join(root, name)
            archive.write(path, path)
EOF
)
echo "$out"
