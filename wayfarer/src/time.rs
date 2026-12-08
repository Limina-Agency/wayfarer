//! The one time a request is evaluated at: its overlay windows and its
//! `*:conditional` tags both follow it, and the tags are read in the
//! package's local time. The engine never reads the clock: a request
//! without a time evaluates no conditional tag, and one with a windowed
//! overlay is refused (the host passes "now" when it means now).

use wayfarer_package::time_zone::PosixTimeZone;

use crate::{RouteOptions, RoutingEngine};

impl RoutingEngine {
    /// The package's time zone, the local time its conditional restrictions
    /// (`no @ (Mo-Fr 07:00-09:00)`) are read in; `None`: UTC (a package
    /// compiled without one).
    pub fn time_zone(&self) -> Option<PosixTimeZone> {
        self.package().file().time_zone()
    }

    /// The UTC time (ms since the epoch) of a wall-clock time in the
    /// package's time zone, written as milliseconds since the epoch read on
    /// the local clock (see `PosixTimeZone::utc_ms_from_local_ms`): what a
    /// host passes as `departure_at_ms` for "Tuesday 08:00 local".
    pub fn utc_ms_from_local_ms(&self, local_ms: i64) -> i64 {
        self.time_zone()
            .unwrap_or(PosixTimeZone::UTC)
            .utc_ms_from_local_ms(local_ms)
    }

    /// The package's offset from UTC at `utc_ms`, in seconds.
    pub(crate) fn utc_offset_s(&self, utc_ms: i64) -> i32 {
        self.time_zone()
            .map_or(0, |time_zone| time_zone.utc_offset_s(utc_ms))
    }
}

/// The request's evaluation time: the costing options'
/// `conditional_restriction_eval_at_ms`, else `departure_at_ms`. Written
/// back into the options with the package's offset at that time, so the
/// conditional tags follow it.
pub(crate) fn resolve_evaluation_time(
    engine: &RoutingEngine,
    departure_at_ms: Option<i64>,
    options: &mut RouteOptions,
) -> Option<i64> {
    let costing = &mut options.costing;
    costing.conditional_restriction_eval_at_ms = costing
        .conditional_restriction_eval_at_ms
        .or(departure_at_ms);
    set_utc_offset(engine, options);
    options.costing.conditional_restriction_eval_at_ms
}

/// Sets the options' UTC offset for the evaluation time they already hold.
pub(crate) fn set_utc_offset(engine: &RoutingEngine, options: &mut RouteOptions) {
    let costing = &mut options.costing;
    costing.conditional_restriction_utc_offset_s = costing
        .conditional_restriction_eval_at_ms
        .map_or(0, |at| engine.utc_offset_s(at));
}
