//! What the engine needs from its JavaScript host: a clock and somewhere to
//! report a panic.

use std::sync::Once;

use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    /// `performance.now()`: browsers, workers and Node 16 and later.
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;

    #[wasm_bindgen(js_namespace = Date, js_name = now)]
    fn date_now() -> f64;

    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(message: &str);
}

/// Installs the engine's clock (`wayfarer::clock`: durations in diagnostics
/// and request timeouts) and a panic hook that logs the panic to the console
/// before the module traps. Runs once.
pub(crate) fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        wayfarer::clock::install_host_clock(wayfarer::clock::HostClock {
            monotonic_ms: performance_now,
            unix_ms: date_now,
        });
        std::panic::set_hook(Box::new(|info| {
            console_error(&format!("wayfarer: {info}"));
        }));
    });
}
