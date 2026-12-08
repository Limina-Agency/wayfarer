//! The routing engine as WebAssembly, for offline web maps and Node.
//!
//! A page fetches a routing package (`.mrt`) once, keeps it where it likes
//! (IndexedDB, the origin private file system, the HTTP cache), and opens it
//! from its bytes with `Engine.fromBytes`. Every request then runs in the
//! page or a worker with no server: routes, matrices, nearest targets, trips,
//! isochrones, snapping and map matching.
//!
//! ```js
//! import init, { Engine } from "./pkg/wayfarer_wasm.js";
//!
//! await init();
//! const bytes = new Uint8Array(await (await fetch("monaco.mrt")).arrayBuffer());
//! const engine = Engine.fromBytes(bytes);
//! const route = engine.route({
//!   locations: [{ point: { lat: 43.7397, lng: 7.4275 } }, { point: { lat: 43.729, lng: 7.416 } }],
//!   profile: "wheeled",
//!   geometryFormat: "geojson",
//! });
//! ```
//!
//! Requests and results are the JSON the C ABI and the CLI's `--request`
//! files take (`schema/`), as plain JavaScript objects; a JSON string is
//! accepted in place of a request object. They cross the boundary as JSON
//! text, serialized by the same `serde_json` code as every other binding,
//! so the shapes are the schemas' to the byte. A failure throws an `Error`
//! named `WayfarerError` whose `code` is the engine's error code
//! (`no_path`, `invalid_request`, `invalid_package`, ...), with the fields
//! the C ABI adds to its error object.
//!
//! The crate is empty on every target but `wasm32`. Build it with
//! `wasm-pack build --target web wayfarer-wasm` or `scripts/wasm.sh`; see
//! the README.

#[cfg(target_arch = "wasm32")]
mod engine;
#[cfg(target_arch = "wasm32")]
mod error;
#[cfg(target_arch = "wasm32")]
mod host;
#[cfg(target_arch = "wasm32")]
mod wire;

#[cfg(target_arch = "wasm32")]
pub use engine::Engine;
