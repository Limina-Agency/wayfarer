//! The engine's clock: the one place it reads the time.
//!
//! The engine reads a clock for three things: how long its steps took (the
//! durations in route diagnostics and in CCH, column and isochrone stats),
//! cancellation deadlines ([`crate::RouteCancellation::with_timeout`]), and
//! the age of a navigation sample (the only wall-clock read). Routes, costs
//! and every other result never depend on it.
//!
//! On every target whose standard library has a clock these are
//! [`std::time::Instant`] and [`std::time::SystemTime`], exactly as before
//! this module existed. `wasm32-unknown-unknown` has neither (`Instant::now`
//! panics there), so on that target the engine reads the clock a host
//! installs with [`install_host_clock`]: a browser or Node binding passes
//! `performance.now()` and `Date.now()`. Without one, durations read zero, a
//! timeout never passes and a navigation sample has no age; nothing panics.

use std::time::Duration;

/// Milliseconds from a host's clocks, for targets whose standard library
/// has none (`wasm32-unknown-unknown`).
#[derive(Debug, Clone, Copy)]
pub struct HostClock {
    /// A monotonic clock in milliseconds from any fixed origin (a browser's
    /// `performance.now()`): durations and deadlines.
    pub monotonic_ms: fn() -> f64,
    /// Milliseconds since the Unix epoch (`Date.now()`): only the age of a
    /// navigation sample.
    pub unix_ms: fn() -> f64,
}

/// Installs the clock the engine reads on `wasm32-unknown-unknown`. The
/// first call wins; it returns whether this one was installed. On every
/// other target the engine reads the standard library's clock and this does
/// nothing but report `false`.
pub fn install_host_clock(clock: HostClock) -> bool {
    imp::install(clock)
}

/// Whether the engine has a clock: always on targets with a standard clock;
/// on `wasm32-unknown-unknown` once [`install_host_clock`] ran.
pub fn has_clock() -> bool {
    imp::has_clock()
}

/// A point on the monotonic clock: [`std::time::Instant`] where the standard
/// library has a clock.
pub(crate) use imp::Mark;

/// The monotonic clock now; `None` without a clock.
#[inline]
pub(crate) fn now() -> Option<Mark> {
    imp::now()
}

/// Milliseconds since the Unix epoch now; `None` without a wall clock.
pub(crate) fn unix_ms() -> Option<i64> {
    imp::unix_ms()
}

/// Times a step: [`Self::elapsed`] is zero without a clock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stopwatch(Option<Mark>);

impl Stopwatch {
    #[inline]
    pub(crate) fn start() -> Self {
        Self(now())
    }

    /// The time since [`Self::start`].
    pub(crate) fn elapsed(&self) -> Duration {
        match (self.0, now()) {
            (Some(started), Some(now)) => now.saturating_duration_since(started),
            _ => Duration::ZERO,
        }
    }

    /// [`Self::elapsed`] in milliseconds.
    pub(crate) fn elapsed_ms(&self) -> f64 {
        self.elapsed().as_secs_f64() * 1e3
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod imp {
    use super::HostClock;

    pub(crate) type Mark = std::time::Instant;

    pub(super) fn install(_clock: HostClock) -> bool {
        false
    }

    pub(super) fn has_clock() -> bool {
        true
    }

    #[inline]
    pub(super) fn now() -> Option<Mark> {
        Some(std::time::Instant::now())
    }

    pub(super) fn unix_ms() -> Option<i64> {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(since.as_millis().min(i64::MAX as u128) as i64)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod imp {
    use std::sync::OnceLock;
    use std::time::Duration;

    use super::HostClock;

    static CLOCK: OnceLock<HostClock> = OnceLock::new();

    /// Milliseconds on the host's monotonic clock.
    #[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
    pub(crate) struct Mark(f64);

    impl Mark {
        pub(crate) fn checked_add(self, duration: Duration) -> Option<Self> {
            let ms = self.0 + duration.as_secs_f64() * 1e3;
            ms.is_finite().then_some(Self(ms))
        }

        pub(crate) fn saturating_duration_since(self, earlier: Self) -> Duration {
            let ms = self.0 - earlier.0;
            if ms > 0.0 && ms.is_finite() {
                Duration::from_secs_f64(ms / 1e3)
            } else {
                Duration::ZERO
            }
        }
    }

    pub(super) fn install(clock: HostClock) -> bool {
        CLOCK.set(clock).is_ok()
    }

    pub(super) fn has_clock() -> bool {
        CLOCK.get().is_some()
    }

    #[inline]
    pub(super) fn now() -> Option<Mark> {
        let ms = (CLOCK.get()?.monotonic_ms)();
        ms.is_finite().then_some(Mark(ms))
    }

    pub(super) fn unix_ms() -> Option<i64> {
        let ms = (CLOCK.get()?.unix_ms)();
        ms.is_finite().then_some(ms as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standard_clock_runs_and_a_host_clock_is_not_used() {
        assert!(has_clock());
        let watch = Stopwatch::start();
        assert!(watch.elapsed() >= Duration::ZERO);
        assert!(unix_ms().is_some_and(|ms| ms > 1_700_000_000_000));
        assert!(!install_host_clock(HostClock {
            monotonic_ms: || 0.0,
            unix_ms: || 0.0,
        }));
        assert!(unix_ms().is_some_and(|ms| ms > 1_700_000_000_000));
    }
}
