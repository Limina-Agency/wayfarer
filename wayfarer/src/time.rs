//! The time a request is evaluated at: its overlay windows and its
//! `*:conditional` tags both follow it, and the tags are read in the
//! package's local time, or in the request's own (`utc_offset_s`). One time
//! holds for a whole request, except a route's with a departure per leg
//! ([`LegClock`]). The engine never reads the clock: a request without a
//! time evaluates no conditional tag, and one with a windowed overlay is
//! refused (the host passes "now" when it means now).

use wayfarer_package::time_zone::PosixTimeZone;

use crate::{RouteLegTime, RouteOptions, RoutingEngine};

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

/// Sets the options' UTC offset for the evaluation time they already hold:
/// the request's own, else the package's at that time.
pub(crate) fn set_utc_offset(engine: &RoutingEngine, options: &mut RouteOptions) {
    let requested = options.utc_offset_s;
    let costing = &mut options.costing;
    costing.conditional_restriction_utc_offset_s = costing
        .conditional_restriction_eval_at_ms
        .map_or(0, |at| requested.unwrap_or_else(|| engine.utc_offset_s(at)));
}

/// When each leg of a route leaves, for a request with a departure per leg:
/// at the leg's own time, or when the previous leg arrives if that is later
/// or the leg has none.
pub(crate) struct LegClock<'a> {
    departures: &'a [Option<i64>],
    leg: usize,
    /// The arrival of the leg before `leg`; the trip's departure at first.
    ready_at_ms: i64,
}

impl<'a> LegClock<'a> {
    /// The clock of a request leaving at `departure_at_ms`, with each leg's
    /// own departure; `None` when the first leg has no time to leave at.
    pub(crate) fn new(departure_at_ms: Option<i64>, departures: &'a [Option<i64>]) -> Option<Self> {
        let first = departures.first().copied().flatten().or(departure_at_ms)?;
        Some(Self {
            departures,
            leg: 0,
            ready_at_ms: first,
        })
    }

    /// When the current leg leaves.
    pub(crate) fn departure_at_ms(&self) -> i64 {
        self.departures
            .get(self.leg)
            .copied()
            .flatten()
            .map_or(self.ready_at_ms, |at| at.max(self.ready_at_ms))
    }

    /// Ends the current leg after `duration_s` and returns its times.
    pub(crate) fn arrive(&mut self, duration_s: f64) -> RouteLegTime {
        let departure_at_ms = self.departure_at_ms();
        let arrival_at_ms = departure_at_ms.saturating_add((duration_s * 1000.0).ceil() as i64);
        self.leg += 1;
        self.ready_at_ms = arrival_at_ms;
        RouteLegTime {
            departure_at_ms,
            arrival_at_ms,
        }
    }
}
