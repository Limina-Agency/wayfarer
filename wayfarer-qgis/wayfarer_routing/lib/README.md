Bundled Wayfarer C libraries, one folder per platform (`linux-x86_64`,
`linux-aarch64`, `windows-x86_64`, `macos-arm64`), filled by
`scripts/package.sh`. Empty in the source tree: point the plugin settings or
`WAYFARER_LIBRARY` at a library built with
`cargo build --release -p wayfarer-ffi --features compiler,sar`.
