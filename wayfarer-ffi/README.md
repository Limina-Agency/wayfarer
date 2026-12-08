# wayfarer-ffi

A C ABI for the offline routing engine, so any language with a C FFI can use it.
Open a routing package to get an opaque handle, then send route, matrix,
isochrone, waypoint workflow and map matching requests as JSON and get JSON
back; navigation progress runs on a prepared-route handle. The request and
result shapes are the engine's serde types; results start with the wire's
`apiVersion` and the request's `warnings`, errors come back as
`{"code": ..., "message": ...}` with a status code, and no panic crosses the
boundary. Handles may be used from several threads at once, and a cancel token
stops a request from any thread.

The crate builds as a static library, a dynamic library and a Rust `rlib`. The
interface is declared in [`include/wayfarer.h`](include/wayfarer.h)
(with thread safety, ownership and JSON casing);
[`examples/route.c`](examples/route.c) is a complete C client and
[`examples/cancel.c`](examples/cancel.c) cancels routes from another thread.

## Using it from C

From a checkout of the repository:

```sh
cargo build --release -p wayfarer-ffi
cc wayfarer-ffi/examples/route.c -Iwayfarer-ffi/include \
   target/release/libwayfarer_ffi.a \
   -framework CoreFoundation -o route          # macOS; on Linux: -lpthread -ldl -lm
./route routing.mrt 43.7397 7.4275 43.7290 7.4160
```

The core of the client:

```c
WayfarerPackage *package = NULL;
char *text = NULL;
if (wayfarer_open("routing.mrt", NULL, &package, &text) != WAYFARER_OK) {
    fprintf(stderr, "open failed: %s\n", text);   /* JSON error object */
    wayfarer_string_free(text);
    return 1;
}
wayfarer_string_free(text);               /* the package info */

const char *request =
    "{\"locations\": [{\"point\": {\"lat\": 43.7397, \"lng\": 7.4275}},"
    " {\"point\": {\"lat\": 43.7290, \"lng\": 7.4160}}],"
    " \"profile\": \"wheeled\"}";
int32_t status = wayfarer_route(package, request, &text);
printf("%s\n", text);                              /* route, or error, as JSON */
wayfarer_string_free(text);
wayfarer_close(package);
```

On Windows, with MSVC (from a Developer Command Prompt), link the DLL's
import library, or the static library with `/MD`:

```bat
cargo build --release -p wayfarer-ffi
rem Against the DLL (wayfarer_ffi.dll next to route.exe at run time):
cl wayfarer-ffi\examples\route.c /Iwayfarer-ffi\include target\release\wayfarer_ffi.dll.lib
rem Static:
cl /MD wayfarer-ffi\examples\route.c /Iwayfarer-ffi\include target\release\wayfarer_ffi.lib ^
   ws2_32.lib userenv.lib ntdll.lib bcrypt.lib advapi32.lib
route.exe routing.mrt 43.7397 7.4275 43.7290 7.4160
```

Link the static library with `/MD` (or `/MDd`), not `cl`'s default `/MT`:
Rust's MSVC targets build against the DLL C runtime, so `/MT` puts two C
runtimes in one program, and the library's C code (mimalloc, and zstd
through `wayfarer-road-graph`'s `snapshot` feature) is built against the DLL
runtime: zstd fails with unresolved `__imp_clock`, `__imp__wassert` and
`__imp_qsort_s`. A host that has to use `/MT` builds the library with
`RUSTFLAGS="-C target-feature=+crt-static"`. The system libraries a static
link needs are printed by
`cargo rustc --release -p wayfarer-ffi --crate-type staticlib -- --print native-static-libs`.

**Allocator.** The library allocates with mimalloc (the default `mimalloc`
feature), which serves the engine's many small allocations faster than the
platform allocators; building it needs a C compiler for the target. Its
allocations stay inside the library: strings it returns are freed with
`wayfarer_string_free`, never with the host's `free`. A build with
`--no-default-features` uses the system allocator. With the `compiler`
feature, `wayfarer_compile_start` makes mimalloc return freed pages to the
system at once, as the `wayfarer` binary does, so a compile's phases don't
stack their peaks.

**Search and rescue planning.** A build with the `sar` feature adds
`wayfarer_sar_reach`, `wayfarer_sar_plan_teams` and `wayfarer_sar_coverage`
(the `wayfarer-sar` crate: reach prediction, team plans, track coverage), JSON
in and out like the other requests (`schema/sar-*.json`); `wayfarer_versions`
reports `"sar": true` there.

**Paths are UTF-8, also on Windows.** A Windows C program gets `argv` and
the Win32 "A" functions' strings in the ANSI code page, which can't spell
every path, and `wayfarer_open` then fails with "path is not UTF-8". Take
the arguments from `wmain` and convert them with
`WideCharToMultiByte(CP_UTF8, ...)`, as the examples do (with MinGW, link
with `-municode`), or pass a `wchar_t` path to `wayfarer_open_w` or
`wayfarer_verify_w` (Windows only).

**Replacing a package that is open.** A compile, or any other package write
through Wayfarer, writes a temp file of its own beside it
(`<path>.<process>-<n>.tmp`) and moves it over the old file: an
open handle keeps reading the old package and the next `wayfarer_open` gets
the new one. Where Windows can't rename with POSIX semantics (FAT32,
exFAT, some network shares), a rename over an open, memory-mapped package
fails, so there the open package is renamed aside to
`<path>.replaced-<unique>` and deleted once no handle has it open (at the
latest by the next replacement). A host that downloads packages itself
should do the same, or write each version to a new path and open that.

Every string the library returns is freed with `wayfarer_string_free`,
and a handle is closed only after every call on it has returned.
`wayfarer_versions` returns the library, ABI, readable package formats,
costing model and guidance languages (`guidanceLanguages`) as JSON. A
route request's `options.language` (`"pl"`, `"de-AT"`) sets the language
of its maneuvers' text; see `docs/guidance-languages.md`.

## On iOS and Android

Each release (tag `v<version>`; `wayfarer-v<version>` up to 0.7) attaches the library packaged for apps, in two
builds like the other archives (routing only, and `-compiler` with the
`wayfarer_compile_*` calls):

- **Apple: `WayfarerFFI-<version>.xcframework.zip`.** A static
  XCFramework with iOS (arm64), iOS simulator (arm64, x86_64) and macOS
  (arm64, x86_64) slices, from iOS 13 and macOS 11. The header comes with a
  module map, so Swift can `import WayfarerFFI`; C and Objective-C include
  `<WayfarerFFI/wayfarer.h>`. In SwiftPM:

  ```swift
  .binaryTarget(
      name: "WayfarerFFI",
      url: "https://github.com/Limina-Agency/wayfarer/releases/download/v<version>/WayfarerFFI-<version>.xcframework.zip",
      checksum: "<the zip's SHA-256, from the release's SHA256SUMS.txt>"
  )
  ```

  In Xcode, add the unzipped `WayfarerFFI.xcframework` to the target's
  frameworks. The library links CoreFoundation, which the module map names.
  A universal macOS archive (`-universal-apple-darwin.tar.gz`, static and
  dynamic) is attached too.
- **Android: `wayfarer-ffi-<version>.aar`.** The shared library for
  arm64-v8a, armeabi-v7a and x86_64, from API level 21, with 64-bit
  libraries aligned for 16 KB pages. Gradle packages it into the app
  (`implementation(files("libs/wayfarer-ffi-<version>.aar"))`); native code
  in the app links it through Prefab:

  ```cmake
  find_package(wayfarer_ffi REQUIRED CONFIG)
  target_link_libraries(app wayfarer_ffi::wayfarer_ffi)
  ```

  with `buildFeatures { prefab = true }` in the app's Gradle file. There is
  no Kotlin API yet: call the C ABI from the app's JNI code, or with JNA
  (`Native.load("wayfarer_ffi", ...)`).

`scripts/apple-xcframework.sh` and `scripts/android-aar.sh` build the same
files from a checkout (on macOS with Xcode, and with the Android NDK and
`cargo-ndk`). CI builds the library for iOS and Android on every pull
request; each night a Monaco route runs in an iOS simulator, from Swift
through the XCFramework, and in an Android emulator.

## Status

Version 0.x for the crate; the C interface is versioned on its own.

- **ABI version.** `WAYFARER_ABI_VERSION` (1 today) changes when
  `wayfarer.h` changes incompatibly. Check `wayfarer_abi_version()` against
  the header you built with.
- **Package format and costing model.** The library opens the formats reported
  by `wayfarer_versions` (`readableFormats`), and packages of its own
  `costingModel` or an older one (an older model's package is re-costed with
  the library's model, slower until it is recompiled). Other packages fail to
  open with a package error.
- **Wire version.** The JSON request and result shapes are the engine's
  types, versioned by `apiVersion` (1 today), apart from the ABI. A request
  may send `"apiVersion": 1`; another version fails with
  `unsupported_api_version`, whose error names the version the library
  speaks. Every result object starts with `"apiVersion"` and `"warnings"`:
  keys the request type does not know (`unknown_key`), snake_case spellings
  of camelCase keys (`alias`) and deprecated keys or values (`deprecated`,
  such as the profile `"default"`), each with its `path` in the request and
  a `message`. They are accepted today and refused in a later release, so
  log them. `wayfarer_versions` reports `apiVersion` too.

## Data

Routes are computed on packages compiled from OpenStreetMap data, which is under
the Open Database License 1.0. When you display or distribute results or
packages, credit "© OpenStreetMap contributors"
(<https://www.openstreetmap.org/copyright>).

## License

Licensed under the Apache License, Version 2.0 (`LICENSE`).
